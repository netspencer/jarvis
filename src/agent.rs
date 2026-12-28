use crate::auth::DeviceRecord;
use crate::clock::Clock;
use crate::config::{Config, Profile};
use crate::display::detect_room_reference;
use crate::household::Household;
use crate::store::OperationReceipt;
use crate::tools::{available_tool_definitions, execute_tool_call, ToolExecError};
use async_trait::async_trait;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use rig::completion::{CompletionModel, CompletionRequest, ToolDefinition};
use rig::message::{
    AssistantContent, Message as RigMessage, Text as RigText, ToolCall as RigToolCall,
    ToolFunction as RigToolFunction, ToolResult as RigToolResult, ToolResultContent, UserContent,
};
use rig::providers::anthropic::{self, completion::CompletionModel as AnthropicCompletionModel};
use rig::OneOrMany;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use thiserror::Error;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub const MAX_MODEL_STEPS: usize = 5;
pub const DEFAULT_AGENT_DEADLINE_MS: u64 = 15_000;
pub const SESSION_MEMORY_TTL_SECONDS: i64 = 300;
const MAX_SESSION_EXCHANGES: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionTopic {
    Groceries,
    Reminders,
    Home,
}

#[derive(Debug, Clone)]
pub struct SessionExchange {
    pub user_text: String,
    pub assistant_text: String,
    pub topic: Option<SessionTopic>,
}

#[derive(Debug, Clone)]
struct DeviceSession {
    last_topic: Option<SessionTopic>,
    exchanges: VecDeque<SessionExchange>,
    updated_at: DateTime<Utc>,
}

/// Short-lived per-device in-memory conversational context (never persisted to SQLite,
/// never logged, never shared across devices, never sent to the display).
#[derive(Debug)]
pub struct SessionMemory {
    clock: Arc<dyn Clock>,
    ttl: ChronoDuration,
    sessions: Mutex<HashMap<String, DeviceSession>>,
}

impl SessionMemory {
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self::with_ttl(clock, ChronoDuration::seconds(SESSION_MEMORY_TTL_SECONDS))
    }

    pub fn with_ttl(clock: Arc<dyn Clock>, ttl: ChronoDuration) -> Self {
        Self {
            clock,
            ttl,
            sessions: Mutex::new(HashMap::new()),
        }
    }

    pub fn get_context(&self, device_id: &str) -> (Option<SessionTopic>, Vec<SessionExchange>) {
        let now = self.clock.now_utc();
        let mut guard = self.sessions.lock().expect("SessionMemory lock poisoned");
        guard.retain(|_, s| now - s.updated_at <= self.ttl);
        match guard.get(device_id) {
            Some(entry) => (entry.last_topic, entry.exchanges.iter().cloned().collect()),
            None => (None, Vec::new()),
        }
    }

    pub fn record_exchange(
        &self,
        device_id: &str,
        user_text: String,
        assistant_text: String,
        topic: Option<SessionTopic>,
    ) {
        let now = self.clock.now_utc();
        let mut guard = self.sessions.lock().expect("SessionMemory lock poisoned");
        guard.retain(|_, s| now - s.updated_at <= self.ttl);
        let entry = guard
            .entry(device_id.to_string())
            .or_insert_with(|| DeviceSession {
                last_topic: None,
                exchanges: VecDeque::new(),
                updated_at: now,
            });
        if topic.is_some() {
            entry.last_topic = topic;
        }
        entry.exchanges.push_back(SessionExchange {
            user_text,
            assistant_text,
            topic,
        });
        while entry.exchanges.len() > MAX_SESSION_EXCHANGES {
            entry.exchanges.pop_front();
        }
        entry.updated_at = now;
    }

    pub fn clear_device(&self, device_id: &str) {
        let mut guard = self.sessions.lock().expect("SessionMemory lock poisoned");
        guard.remove(device_id);
    }
}

#[derive(Debug, Clone)]
pub struct ProposedToolCall {
    pub call_id: String,
    pub name: String,
    pub raw_arguments: String,
}

#[derive(Debug, Clone)]
pub struct ExecutedToolStep {
    pub call_id: String,
    pub name: String,
    pub raw_arguments: String,
    pub result_json: serde_json::Value,
    pub is_error: bool,
}

#[derive(Debug, Clone)]
pub struct ModelStepInput {
    pub user_text: String,
    pub system_prompt: String,
    pub last_topic: Option<SessionTopic>,
    pub session_exchanges: Vec<SessionExchange>,
    pub tools: Vec<ToolDefinition>,
    pub step_index: usize,
    pub prior_steps: Vec<ExecutedToolStep>,
}

#[derive(Debug, Clone)]
pub enum ModelStepOutput {
    ToolCalls(Vec<ProposedToolCall>),
    FinalText(String),
}

#[derive(Debug, Error, Clone)]
pub enum AgentModelError {
    #[error("model provider error: {0}")]
    Provider(String),

    #[error("model request timed out")]
    Timeout,
}

#[async_trait]
pub trait AgentModel: Send + Sync + std::fmt::Debug {
    async fn next_step(&self, input: ModelStepInput) -> Result<ModelStepOutput, AgentModelError>;
}

// ---------------------------------------------------------------------------
// Deterministic ScriptedModel (dev profile & automated tests)
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct ScriptedModel {
    step_delay: Option<Duration>,
}

impl ScriptedModel {
    pub fn new() -> Self {
        Self { step_delay: None }
    }

    pub fn with_step_delay(delay: Duration) -> Self {
        Self {
            step_delay: Some(delay),
        }
    }
}

#[async_trait]
impl AgentModel for ScriptedModel {
    async fn next_step(&self, input: ModelStepInput) -> Result<ModelStepOutput, AgentModelError> {
        if let Some(delay) = self.step_delay {
            tokio::time::sleep(delay).await;
        }

        let text = input.user_text.trim();
        let lower = text.to_lowercase();

        // Check for private / arbitrary display requests first so nothing private ever hits the display.
        if is_private_display_attempt(&lower) {
            return Ok(ModelStepOutput::FinalText(
                "I can only show approved household views like the grocery list on the shared display, not private conversation content, credentials, or arbitrary text.".to_string(),
            ));
        }

        // If prior steps already returned a clarification prompt, return it directly.
        if let Some(last) = input.prior_steps.last() {
            if last.result_json.get("status").and_then(|s| s.as_str())
                == Some("needs_clarification")
                || last.result_json.get("status").and_then(|s| s.as_str()) == Some("ambiguous")
                || last.result_json.get("status").and_then(|s| s.as_str()) == Some("not_found")
            {
                let msg = last
                    .result_json
                    .get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("Could you clarify that?")
                    .to_string();
                return Ok(ModelStepOutput::FinalText(msg));
            }
        }

        // Multi-step compound flow: "Add <item> to groceries and show the list"
        if let Some((item_name, qty, room)) = parse_add_and_show(text) {
            if input.step_index == 0 {
                let args = match qty {
                    Some(q) => serde_json::json!({ "name": item_name, "quantity": q }),
                    None => serde_json::json!({ "name": item_name }),
                };
                return Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
                    call_id: format!("call_add_{}", Uuid::new_v4()),
                    name: "groceries_add".to_string(),
                    raw_arguments: args.to_string(),
                }]));
            }
            if input.step_index == 1 {
                let args = match room {
                    Some(r) => serde_json::json!({ "room": r }),
                    None => serde_json::json!({}),
                };
                return Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
                    call_id: format!("call_show_{}", Uuid::new_v4()),
                    name: "display_show_groceries".to_string(),
                    raw_arguments: args.to_string(),
                }]));
            }
            return Ok(ModelStepOutput::FinalText(String::new()));
        }

        // After any single-step tool completed, finish cleanly (grounding builder produces final text).
        if !input.prior_steps.is_empty() {
            return Ok(ModelStepOutput::FinalText(String::new()));
        }

        // Dismiss display
        if is_dismiss_intent(&lower) {
            return Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
                call_id: format!("call_dismiss_{}", Uuid::new_v4()),
                name: "display_dismiss".to_string(),
                raw_arguments: "{}".to_string(),
            }]));
        }

        // "Show that" — depends strictly on caller's own short-lived SessionMemory!
        if is_show_that_intent(&lower) {
            if input.last_topic == Some(SessionTopic::Groceries) {
                let args = match detect_room_reference(&lower) {
                    Some(room) => serde_json::json!({ "room": room }),
                    None => serde_json::json!({}),
                };
                return Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
                    call_id: format!("call_show_that_{}", Uuid::new_v4()),
                    name: "display_show_groceries".to_string(),
                    raw_arguments: args.to_string(),
                }]));
            } else {
                return Ok(ModelStepOutput::FinalText(
                    "What would you like me to show? I can show the household grocery list."
                        .to_string(),
                ));
            }
        }

        // Explicit "show groceries" / "show the list"
        if is_show_groceries_intent(&lower) {
            let args = match detect_room_reference(&lower) {
                Some(room) => serde_json::json!({ "room": room }),
                None => serde_json::json!({}),
            };
            return Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
                call_id: format!("call_show_{}", Uuid::new_v4()),
                name: "display_show_groceries".to_string(),
                raw_arguments: args.to_string(),
            }]));
        }

        // List reminders
        if lower.contains("list reminder")
            || lower.contains("show reminder")
            || lower.contains("my reminders")
            || lower.contains("what reminders")
        {
            return Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
                call_id: format!("call_rem_list_{}", Uuid::new_v4()),
                name: "reminders_list".to_string(),
                raw_arguments: "{}".to_string(),
            }]));
        }

        // Acknowledge reminder
        if let Some(target) = parse_acknowledge_reminder(text) {
            let args = if target.is_empty() {
                serde_json::json!({})
            } else {
                serde_json::json!({ "title": target })
            };
            return Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
                call_id: format!("call_rem_ack_{}", Uuid::new_v4()),
                name: "reminders_acknowledge".to_string(),
                raw_arguments: args.to_string(),
            }]));
        }

        // Cancel reminder
        if let Some(target) = parse_cancel_reminder(text) {
            return Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
                call_id: format!("call_rem_cancel_{}", Uuid::new_v4()),
                name: "reminders_cancel".to_string(),
                raw_arguments: serde_json::json!({ "title": target }).to_string(),
            }]));
        }

        // Create reminder
        if let Some((title, time_expr)) = parse_create_reminder(text) {
            let args = if time_expr.is_empty() {
                serde_json::json!({ "title": title })
            } else {
                serde_json::json!({ "title": title, "local_datetime": time_expr })
            };
            return Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
                call_id: format!("call_rem_create_{}", Uuid::new_v4()),
                name: "reminders_create".to_string(),
                raw_arguments: args.to_string(),
            }]));
        }

        if input.tools.iter().any(|t| t.name == "vacuum_status") {
            let action = match lower.trim_end_matches(['.', '?']) {
                "start vacuum" | "start the vacuum" | "resume the vacuum" => Some("start"),
                "pause vacuum" | "pause the vacuum" => Some("pause"),
                "dock vacuum" | "dock the vacuum" => Some("dock"),
                "vacuum status" | "vacuum battery" => Some("status"),
                _ => None,
            };
            if let Some(action) = action {
                if action != "status" && !input.tools.iter().any(|t| t.name == "vacuum_command") {
                    return Ok(ModelStepOutput::FinalText(
                        "This vacuum connection is read-only.".into(),
                    ));
                }
                if !input.prior_steps.is_empty() {
                    return Ok(ModelStepOutput::FinalText(String::new()));
                }
                let (name, args) = if action == "status" {
                    ("vacuum_status", serde_json::json!({}))
                } else {
                    ("vacuum_command", serde_json::json!({"action":action}))
                };
                return Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
                    call_id: Uuid::new_v4().to_string(),
                    name: name.into(),
                    raw_arguments: args.to_string(),
                }]));
            }
        }

        // Lighting scene (ONLY when home_activate_scene tool is registered!)
        let home_enabled = input.tools.iter().any(|t| t.name == "home_activate_scene");
        if let Some(scene_name) = parse_lighting_scene(text) {
            if home_enabled {
                return Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
                    call_id: format!("call_scene_{}", Uuid::new_v4()),
                    name: "home_activate_scene".to_string(),
                    raw_arguments: serde_json::json!({ "scene_name": scene_name }).to_string(),
                }]));
            } else {
                return Ok(ModelStepOutput::FinalText(
                    "Home Assistant lighting scenes are not configured on this system.".to_string(),
                ));
            }
        }

        // Check off grocery item
        if let Some(item_name) = parse_check_off(text) {
            return Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
                call_id: format!("call_check_{}", Uuid::new_v4()),
                name: "groceries_set_checked".to_string(),
                raw_arguments: serde_json::json!({ "name": item_name, "checked": true })
                    .to_string(),
            }]));
        }

        // Restore / uncheck grocery item
        if let Some(item_name) = parse_restore(text) {
            return Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
                call_id: format!("call_restore_{}", Uuid::new_v4()),
                name: "groceries_set_checked".to_string(),
                raw_arguments: serde_json::json!({ "name": item_name, "checked": false })
                    .to_string(),
            }]));
        }

        // List groceries
        if lower.contains("list grocer")
            || lower.contains("what's on the grocery")
            || lower.contains("whats on the grocery")
            || lower.contains("what is on the grocery")
            || lower.contains("read the grocery")
            || lower.contains("read the list")
            || lower == "groceries"
        {
            return Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
                call_id: format!("call_list_{}", Uuid::new_v4()),
                name: "groceries_list".to_string(),
                raw_arguments: "{}".to_string(),
            }]));
        }

        // Add grocery item (explicit "add ..." or short item utterance like "milk")
        if let Some((item_name, qty)) = parse_add_only(text) {
            let args = match qty {
                Some(q) => serde_json::json!({ "name": item_name, "quantity": q }),
                None => serde_json::json!({ "name": item_name }),
            };
            return Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
                call_id: format!("call_add_{}", Uuid::new_v4()),
                name: "groceries_add".to_string(),
                raw_arguments: args.to_string(),
            }]));
        }

        Ok(ModelStepOutput::FinalText(
            "I can help with the household grocery list, Mac display, and reminders. Try saying 'Add coffee to groceries and show the list'.".to_string(),
        ))
    }
}

/// Programmable model adapter for tests: replays a deterministic sequence of `ModelStepOutput`
/// or `AgentModelError` values (with optional delay and observed tool definitions).
#[derive(Debug)]
pub struct ScriptedSequenceModel {
    steps: Mutex<VecDeque<Result<ModelStepOutput, AgentModelError>>>,
    step_delay: Mutex<Duration>,
    calls: AtomicUsize,
    last_seen_tools: Mutex<Vec<String>>,
    /// Optional hook fired right before each step starts (great for synchronizing Stop tests).
    step_notify: Option<tokio::sync::mpsc::UnboundedSender<usize>>,
}

impl ScriptedSequenceModel {
    pub fn new(steps: Vec<Result<ModelStepOutput, AgentModelError>>) -> Self {
        Self {
            steps: Mutex::new(steps.into_iter().collect()),
            step_delay: Mutex::new(Duration::ZERO),
            calls: AtomicUsize::new(0),
            last_seen_tools: Mutex::new(Vec::new()),
            step_notify: None,
        }
    }

    pub fn with_delay(self, delay: Duration) -> Self {
        *self.step_delay.lock().expect("delay lock") = delay;
        self
    }

    pub fn with_step_notifier(mut self, tx: tokio::sync::mpsc::UnboundedSender<usize>) -> Self {
        self.step_notify = Some(tx);
        self
    }

    pub fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    pub fn last_seen_tool_names(&self) -> Vec<String> {
        self.last_seen_tools
            .lock()
            .expect("last_seen_tools lock")
            .clone()
    }
}

#[async_trait]
impl AgentModel for ScriptedSequenceModel {
    async fn next_step(&self, input: ModelStepInput) -> Result<ModelStepOutput, AgentModelError> {
        let idx = self.calls.fetch_add(1, Ordering::SeqCst);
        {
            let mut seen = self.last_seen_tools.lock().expect("last_seen_tools lock");
            *seen = input.tools.iter().map(|t| t.name.clone()).collect();
        }
        if let Some(tx) = &self.step_notify {
            let _ = tx.send(idx);
        }
        let delay = *self.step_delay.lock().expect("delay lock");
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let next = self.steps.lock().expect("steps lock").pop_front();
        match next {
            Some(res) => res,
            None => Ok(ModelStepOutput::FinalText(String::new())),
        }
    }
}

// ---------------------------------------------------------------------------
// Live Rig + Anthropic Provider (`rig-core`)
// ---------------------------------------------------------------------------

pub struct RigAnthropicModel {
    model: AnthropicCompletionModel,
    model_name: String,
}

impl std::fmt::Debug for RigAnthropicModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RigAnthropicModel")
            .field("model_name", &self.model_name)
            .finish()
    }
}

impl RigAnthropicModel {
    pub fn new(api_key: &str, model_name: impl Into<String>) -> Self {
        let model_name = model_name.into();
        let client = anthropic::ClientBuilder::new(api_key).build();
        let model = client.completion_model(&model_name);
        Self { model, model_name }
    }
}

#[async_trait]
impl AgentModel for RigAnthropicModel {
    async fn next_step(&self, input: ModelStepInput) -> Result<ModelStepOutput, AgentModelError> {
        let mut chat_history: Vec<RigMessage> = Vec::new();

        for ex in &input.session_exchanges {
            chat_history.push(RigMessage::user(&ex.user_text));
            chat_history.push(RigMessage::assistant(&ex.assistant_text));
        }

        // Represent prior tool calls and results in this turn as assistant/user messages.
        let prompt = if input.prior_steps.is_empty() {
            RigMessage::user(&input.user_text)
        } else {
            chat_history.push(RigMessage::user(&input.user_text));
            let mut tool_calls_content = Vec::new();
            let mut tool_results_content = Vec::new();

            for step in &input.prior_steps {
                let parsed_args = serde_json::from_str(&step.raw_arguments)
                    .unwrap_or_else(|_| serde_json::json!({}));
                tool_calls_content.push(AssistantContent::ToolCall(RigToolCall {
                    id: step.call_id.clone(),
                    function: RigToolFunction {
                        name: step.name.clone(),
                        arguments: parsed_args,
                    },
                }));
                let result_str =
                    serde_json::to_string(&step.result_json).unwrap_or_else(|_| "{}".to_string());
                tool_results_content.push(UserContent::ToolResult(RigToolResult {
                    id: step.call_id.clone(),
                    content: OneOrMany::one(ToolResultContent::Text(RigText { text: result_str })),
                }));
            }

            if let Ok(assistant_many) = OneOrMany::many(tool_calls_content) {
                chat_history.push(RigMessage::Assistant {
                    content: assistant_many,
                });
            }

            match OneOrMany::many(tool_results_content) {
                Ok(user_many) => RigMessage::User { content: user_many },
                Err(_) => RigMessage::user("Continue based on the tool results."),
            }
        };

        let request = CompletionRequest {
            prompt,
            preamble: Some(input.system_prompt),
            chat_history,
            documents: Vec::new(),
            tools: input.tools,
            temperature: Some(0.0),
            max_tokens: Some(512),
            additional_params: None,
        };

        let response = self
            .model
            .completion(request)
            .await
            .map_err(|e| AgentModelError::Provider(e.to_string()))?;

        let mut calls = Vec::new();
        let mut texts = Vec::new();

        for item in response.choice.into_iter() {
            match item {
                AssistantContent::ToolCall(tc) => {
                    let raw_arguments = serde_json::to_string(&tc.function.arguments)
                        .unwrap_or_else(|_| "{}".to_string());
                    calls.push(ProposedToolCall {
                        call_id: tc.id,
                        name: tc.function.name,
                        raw_arguments,
                    });
                }
                AssistantContent::Text(t) => {
                    let trimmed = t.text.trim();
                    if !trimmed.is_empty() {
                        texts.push(trimmed.to_string());
                    }
                }
            }
        }

        if !calls.is_empty() {
            Ok(ModelStepOutput::ToolCalls(calls))
        } else {
            Ok(ModelStepOutput::FinalText(texts.join(" ")))
        }
    }
}

pub fn build_agent_model_from_config(config: &Config) -> Arc<dyn AgentModel> {
    if config.profile == Profile::Live {
        if let Some(api_key) = config.anthropic_api_key.as_deref() {
            return Arc::new(RigAnthropicModel::new(api_key, &config.anthropic_model));
        }
    }
    Arc::new(ScriptedModel::new())
}

// ---------------------------------------------------------------------------
// Bounded Agent Loop Execution
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentOutcomeStatus {
    Completed,
    Canceled,
    Failed,
}

#[derive(Debug, Clone)]
pub struct AgentTurnOutcome {
    pub status: AgentOutcomeStatus,
    pub response_text: String,
    pub receipts: Vec<OperationReceipt>,
}

pub fn build_system_prompt(timezone: &str, home_scene_name: Option<&str>) -> String {
    let scene_clause = match home_scene_name {
        Some(name) => format!(
            " One preconfigured Home Assistant lighting scene ('{name}') is available via home_activate_scene."
        ),
        None => String::new(),
    };
    format!(
        "You are Jarvis, a concise household assistant for a family computer. \
         You may only perform actions using the provided tools for the shared grocery list, \
         the approved Mac presentation window (groceries view only — never display private \
         conversation text, credentials, or arbitrary HTML), and household reminders (timezone: {timezone}).{scene_clause} \
         Execute dependent actions in order (for example, add an item before showing the list). \
         Never invent tools or guess ambiguous items or vague reminder times."
    )
}

/// Run one bounded agent turn:
/// - Hard cap of `MAX_MODEL_STEPS` (5) model steps
/// - Overall deadline (`deadline`)
/// - Checks `cancel` before every model step and before every tool execution
/// - Preserves committed receipts even if the model fails or Stop arrives mid-turn
/// - Builds confirmation text deterministically from committed tool receipts
#[allow(clippy::too_many_arguments)]
pub async fn run_agent_turn(
    model: &Arc<dyn AgentModel>,
    runtime: &Household,
    session_memory: &SessionMemory,
    caller: &DeviceRecord,
    turn_id: &str,
    user_text: &str,
    deadline: Duration,
    cancel: &CancellationToken,
) -> AgentTurnOutcome {
    let trimmed_input = user_text.trim();
    if trimmed_input.is_empty() {
        return AgentTurnOutcome {
            status: AgentOutcomeStatus::Completed,
            response_text: "I didn't receive a request.".to_string(),
            receipts: Vec::new(),
        };
    }

    let home_scene_name = runtime
        .home_client
        .as_ref()
        .map(|h| h.configured_scene_name());
    let tools = available_tool_definitions(
        home_scene_name,
        runtime.vacuum.is_some(),
        runtime.vacuum_control_enabled(),
    );
    let mut system_prompt = build_system_prompt(&runtime.timezone, home_scene_name);
    if runtime.vacuum.is_some() && !runtime.vacuum_control_enabled() {
        system_prompt.push_str(
            " You can read vacuum and station status only. No vacuum commands are available.",
        );
    } else if runtime.vacuum_control_enabled() {
        system_prompt.push_str(" You can also check the vacuum or act on explicit immediate start, pause, and dock requests. Room selection and scheduling are unavailable. Never substitute whole-house cleaning or retry an uncertain command.");
    }
    let (last_topic, session_exchanges) = session_memory.get_context(&caller.id);

    let overall_deadline = tokio::time::Instant::now() + deadline;
    let mut prior_steps: Vec<ExecutedToolStep> = Vec::new();
    let mut receipts: Vec<OperationReceipt> = Vec::new();
    let mut seen_receipt_ids: HashSet<String> = HashSet::new();
    let mut last_read_summary: Option<String> = None;
    let mut clarification_text: Option<String> = None;
    let mut touched_groceries = false;
    let mut touched_reminders = false;
    let mut touched_home = false;
    let mut next_tool_step_index: i64 = 0;
    let mut final_model_text: Option<String> = None;
    let mut hit_step_limit = false;

    for model_step in 0..MAX_MODEL_STEPS {
        if cancel.is_cancelled() {
            return AgentTurnOutcome {
                status: AgentOutcomeStatus::Canceled,
                response_text: build_canceled_response(&receipts),
                receipts,
            };
        }

        let remaining = overall_deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return finish_after_error(&receipts, "The request timed out before finishing.");
        }

        let step_input = ModelStepInput {
            user_text: trimmed_input.to_string(),
            system_prompt: system_prompt.clone(),
            last_topic,
            session_exchanges: session_exchanges.clone(),
            tools: tools.clone(),
            step_index: model_step,
            prior_steps: prior_steps.clone(),
        };

        let model_out = tokio::select! {
            _ = cancel.cancelled() => {
                return AgentTurnOutcome {
                    status: AgentOutcomeStatus::Canceled,
                    response_text: build_canceled_response(&receipts),
                    receipts,
                };
            }
            res = tokio::time::timeout(remaining, model.next_step(step_input)) => {
                match res {
                    Ok(Ok(out)) => out,
                    Ok(Err(err)) => {
                        tracing::warn!(error = %err, "agent model step failed");
                        return finish_after_error(
                            &receipts,
                            "The assistant could not finish the request right now. Direct list controls remain available.",
                        );
                    }
                    Err(_) => {
                        return finish_after_error(
                            &receipts,
                            "The request timed out before finishing.",
                        );
                    }
                }
            }
        };

        match model_out {
            ModelStepOutput::FinalText(text) => {
                let t = text.trim().to_string();
                if !t.is_empty() {
                    final_model_text = Some(t);
                }
                break;
            }
            ModelStepOutput::ToolCalls(calls) => {
                if calls.is_empty() {
                    break;
                }

                let mut stop_for_clarification = false;

                for call in calls {
                    if cancel.is_cancelled() {
                        return AgentTurnOutcome {
                            status: AgentOutcomeStatus::Canceled,
                            response_text: build_canceled_response(&receipts),
                            receipts,
                        };
                    }

                    let current_step_idx = next_tool_step_index;
                    next_tool_step_index += 1;

                    let exec_res = execute_tool_call(
                        runtime,
                        caller,
                        &call.name,
                        &call.raw_arguments,
                        turn_id,
                        current_step_idx,
                    )
                    .await;

                    match exec_res {
                        Ok(out) => {
                            if out.touched_groceries {
                                touched_groceries = true;
                            }
                            if call.name.starts_with("reminders") {
                                touched_reminders = true;
                            }
                            if call.name.starts_with("home") || call.name.starts_with("vacuum") {
                                touched_home = true;
                            }
                            if let Some(receipt) = out.receipt {
                                if seen_receipt_ids.insert(receipt.receipt_id.clone()) {
                                    receipts.push(receipt);
                                }
                            } else if !out.needs_clarification {
                                last_read_summary = Some(out.summary.clone());
                            }
                            if out.needs_clarification {
                                clarification_text = Some(out.summary.clone());
                                stop_for_clarification = true;
                            }
                            prior_steps.push(ExecutedToolStep {
                                call_id: call.call_id,
                                name: call.name,
                                raw_arguments: call.raw_arguments,
                                result_json: out.model_result,
                                is_error: false,
                            });
                            if stop_for_clarification {
                                break;
                            }
                        }
                        Err(err) => {
                            let err_msg = err.to_string();
                            let is_policy = matches!(err, ToolExecError::PolicyRejected(_));
                            prior_steps.push(ExecutedToolStep {
                                call_id: call.call_id,
                                name: call.name,
                                raw_arguments: call.raw_arguments,
                                result_json: serde_json::json!({
                                    "status": "error",
                                    "error": err_msg,
                                }),
                                is_error: true,
                            });
                            if is_policy {
                                // Policy rejections (e.g. private content on display) halt immediately.
                                return AgentTurnOutcome {
                                    status: AgentOutcomeStatus::Completed,
                                    response_text: err_msg,
                                    receipts,
                                };
                            }
                        }
                    }
                }

                if stop_for_clarification {
                    break;
                }

                if model_step + 1 == MAX_MODEL_STEPS {
                    hit_step_limit = true;
                }
            }
        }
    }

    if cancel.is_cancelled() {
        return AgentTurnOutcome {
            status: AgentOutcomeStatus::Canceled,
            response_text: build_canceled_response(&receipts),
            receipts,
        };
    }

    let response_text = if let Some(clar) = clarification_text {
        clar
    } else if !receipts.is_empty() {
        build_confirmation_from_receipts(&receipts)
    } else if let Some(read_sum) = last_read_summary {
        read_sum
    } else if let Some(model_txt) = final_model_text {
        model_txt
    } else if hit_step_limit {
        "I stopped after reaching the maximum number of steps for a single request.".to_string()
    } else if prior_steps.iter().any(|s| s.is_error) {
        let last_err = prior_steps
            .iter()
            .rev()
            .find(|s| s.is_error)
            .and_then(|s| s.result_json.get("error").and_then(|e| e.as_str()))
            .unwrap_or("The requested action could not be completed.");
        last_err.to_string()
    } else {
        "Done.".to_string()
    };

    let topic = if touched_groceries {
        Some(SessionTopic::Groceries)
    } else if touched_reminders {
        Some(SessionTopic::Reminders)
    } else if touched_home {
        Some(SessionTopic::Home)
    } else {
        None
    };

    session_memory.record_exchange(
        &caller.id,
        trimmed_input.to_string(),
        response_text.clone(),
        topic,
    );

    AgentTurnOutcome {
        status: AgentOutcomeStatus::Completed,
        response_text,
        receipts,
    }
}

fn finish_after_error(receipts: &[OperationReceipt], fallback_error: &str) -> AgentTurnOutcome {
    if !receipts.is_empty() {
        // Never lose already-committed outcomes when the model stops responding after a write!
        AgentTurnOutcome {
            status: AgentOutcomeStatus::Completed,
            response_text: build_confirmation_from_receipts(receipts),
            receipts: receipts.to_vec(),
        }
    } else {
        AgentTurnOutcome {
            status: AgentOutcomeStatus::Failed,
            response_text: fallback_error.to_string(),
            receipts: Vec::new(),
        }
    }
}

fn build_canceled_response(receipts: &[OperationReceipt]) -> String {
    if receipts.is_empty() {
        "Canceled.".to_string()
    } else {
        format!("Stopped. {}", build_confirmation_from_receipts(receipts))
    }
}

/// Build grounded user-facing confirmation text strictly from actual committed tool receipts.
pub fn build_confirmation_from_receipts(receipts: &[OperationReceipt]) -> String {
    // Special-case the canonical add + show_groceries pair so phrasing matches the product contract exactly.
    if receipts.len() == 2
        && receipts[0].operation == "groceries.add"
        && receipts[1].operation == "display.show_groceries"
    {
        let item_name = receipts[0]
            .item
            .as_ref()
            .map(|i| i.name.as_str())
            .unwrap_or("That item");

        return match receipts[1].status.as_str() {
            "ok" => {
                if receipts[0].status == "already_on_list" {
                    format!(
                        "{item_name} is already on the list. Showing groceries on the Mac display."
                    )
                } else {
                    format!(
                        "Added {item_name} to groceries and showed the list on the Mac display."
                    )
                }
            }
            "display_unavailable" => {
                if receipts[1].message.contains("Automatic room routing") {
                    format!("{item_name} is on the list. {}", receipts[1].message)
                } else {
                    format!("{item_name} is on the list. The Mac display isn't ready.")
                }
            }
            "display_unconfirmed" => {
                format!(
                    "{item_name} is on the list. The Mac display did not confirm rendering in time."
                )
            }
            _ => format!("{} {}", receipts[0].message, receipts[1].message),
        };
    }

    receipts
        .iter()
        .map(|r| r.message.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

// ---------------------------------------------------------------------------
// Natural-Language Parsing Helpers for `ScriptedModel`
// ---------------------------------------------------------------------------

fn is_private_display_attempt(lower: &str) -> bool {
    let asks_to_display = lower.contains("display")
        || lower.contains("tv")
        || lower.contains("screen")
        || lower.contains("show ");
    if !asks_to_display {
        return false;
    }
    const PRIVATE_INDICATORS: &[&str] = &[
        "private",
        "secret",
        "password",
        "api key",
        "credential",
        "token",
        "conversation",
        "transcript",
        "chat history",
        "my notes",
        "personal note",
        "arbitrary text",
        "custom text",
        "html",
        "<script",
    ];
    PRIVATE_INDICATORS.iter().any(|p| lower.contains(p))
}

fn is_dismiss_intent(lower: &str) -> bool {
    lower == "dismiss"
        || lower.starts_with("dismiss ")
        || lower.contains("hide the list")
        || lower.contains("hide groceries")
        || lower.contains("blank the screen")
        || lower.contains("blank the display")
        || lower.contains("clear the display")
        || lower.contains("clear the screen")
}

fn is_show_that_intent(lower: &str) -> bool {
    lower == "show that"
        || lower.starts_with("show that ")
        || lower == "put that on the tv"
        || lower == "put that on the display"
        || lower == "display that"
}

fn is_show_groceries_intent(lower: &str) -> bool {
    (lower.contains("show") || lower.contains("display") || lower.contains("put"))
        && (lower.contains("list")
            || lower.contains("grocer")
            || detect_room_reference(lower).is_some())
        && !lower.contains("add ")
        && !lower.contains("remind")
}

fn parse_add_and_show(text: &str) -> Option<(String, Option<String>, Option<String>)> {
    let lower = text.to_lowercase();
    let show_pos = lower
        .find(" and show")
        .or_else(|| lower.find(" & show"))
        .or_else(|| lower.find(", show"))?;

    let left = text[..show_pos].trim();
    let right = text[show_pos..].trim();
    let (item_name, qty) = parse_add_only(left)?;
    let room = detect_room_reference(right).map(ToString::to_string);
    Some((item_name, qty, room))
}

fn parse_add_only(text: &str) -> Option<(String, Option<String>)> {
    let trimmed = text.trim().trim_end_matches(['.', '!', '?']).trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_lowercase();

    let body = if let Some(rest) = strip_prefix_ci(trimmed, "add ") {
        rest
    } else if let Some(rest) = strip_prefix_ci(trimmed, "put ") {
        rest
    } else if let Some(rest) = strip_prefix_ci(trimmed, "we need ") {
        rest
    } else if let Some(rest) = strip_prefix_ci(trimmed, "buy ") {
        rest
    } else if !lower.contains(' ') && lower.len() <= 24 && is_single_grocery_word(&lower) {
        // Short voice command like "milk" or "coffee"
        trimmed
    } else {
        return None;
    };

    let cleaned = strip_grocery_suffix(body).trim();
    if cleaned.is_empty() {
        return None;
    }

    let (item, qty) = split_quantity_prefix(cleaned);
    let nice_name = capitalize_first(&item);
    if nice_name.is_empty() {
        return None;
    }
    Some((nice_name, qty))
}

fn is_single_grocery_word(lower: &str) -> bool {
    const NON_ITEM_WORDS: &[&str] = &[
        "help",
        "hello",
        "hi",
        "hey",
        "stop",
        "cancel",
        "dismiss",
        "status",
        "groceries",
        "reminders",
        "list",
        "show",
        "yes",
        "no",
        "ok",
        "okay",
        "thanks",
    ];
    !NON_ITEM_WORDS.contains(&lower) && lower.chars().all(|c| c.is_ascii_alphabetic() || c == '-')
}

fn strip_grocery_suffix(s: &str) -> &str {
    let lower = s.to_lowercase();
    const SUFFIXES: &[&str] = &[
        " to the grocery list",
        " to my grocery list",
        " to grocery list",
        " to the groceries",
        " to groceries",
        " to the list",
        " on the grocery list",
        " on the groceries",
        " on groceries",
        " on the list",
    ];
    for suf in SUFFIXES {
        if lower.ends_with(suf) {
            return &s[..s.len() - suf.len()];
        }
    }
    s
}

fn split_quantity_prefix(s: &str) -> (String, Option<String>) {
    let words: Vec<&str> = s.split_whitespace().collect();
    if words.len() >= 3 && words[0].chars().all(|c| c.is_ascii_digit()) {
        // e.g. "2 bags of coffee" or "1 gallon milk"
        let unit = words[1];
        if words.len() >= 4 && words[2].eq_ignore_ascii_case("of") {
            let qty = format!("{} {}", words[0], unit);
            let name = words[3..].join(" ");
            return (name, Some(qty));
        }
        let known_units = [
            "bag", "bags", "box", "boxes", "bottle", "bottles", "can", "cans", "carton", "cartons",
            "dozen", "gallon", "gallons", "lb", "lbs", "pound", "pounds", "pack", "packs", "jar",
            "jars",
        ];
        if known_units.contains(&unit.to_lowercase().as_str()) {
            let qty = format!("{} {}", words[0], unit);
            let name = words[2..].join(" ");
            return (name, Some(qty));
        }
    }
    (s.to_string(), None)
}

fn parse_check_off(text: &str) -> Option<String> {
    let trimmed = text.trim().trim_end_matches(['.', '!', '?']).trim();
    for prefix in [
        "check off ",
        "cross off ",
        "mark off ",
        "check ",
        "complete ",
        "got ",
    ] {
        if let Some(rest) = strip_prefix_ci(trimmed, prefix) {
            let clean = strip_grocery_suffix(rest)
                .trim_end_matches(" as done")
                .trim_end_matches(" done")
                .trim();
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
    }
    if let Some(rest) = strip_prefix_ci(trimmed, "mark ") {
        let lower = rest.to_lowercase();
        for suffix in [" as checked", " checked", " as done", " done", " off"] {
            if lower.ends_with(suffix) {
                let item = rest[..rest.len() - suffix.len()].trim();
                if !item.is_empty() {
                    return Some(item.to_string());
                }
            }
        }
    }
    None
}

fn parse_restore(text: &str) -> Option<String> {
    let trimmed = text.trim().trim_end_matches(['.', '!', '?']).trim();
    for prefix in ["restore ", "uncheck ", "put back "] {
        if let Some(rest) = strip_prefix_ci(trimmed, prefix) {
            let clean = strip_grocery_suffix(rest).trim();
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
    }
    if let Some(rest) = strip_prefix_ci(trimmed, "put ") {
        let lower = rest.to_lowercase();
        if let Some(pos) = lower.find(" back") {
            let item = rest[..pos].trim();
            if !item.is_empty() {
                return Some(item.to_string());
            }
        }
    }
    None
}

fn parse_create_reminder(text: &str) -> Option<(String, String)> {
    let trimmed = text.trim().trim_end_matches(['.', '!', '?']).trim();
    let body = strip_prefix_ci(trimmed, "remind me to ")
        .or_else(|| strip_prefix_ci(trimmed, "remind us to "))
        .or_else(|| strip_prefix_ci(trimmed, "set a reminder to "))
        .or_else(|| strip_prefix_ci(trimmed, "create a reminder to "))
        .or_else(|| strip_prefix_ci(trimmed, "reminder to "))?;

    let lower = body.to_lowercase();
    for marker in [" at ", " on ", " for "] {
        if let Some(pos) = lower.rfind(marker) {
            let title = body[..pos].trim();
            let time_part = body[pos + marker.len()..].trim();
            if !title.is_empty() && !time_part.is_empty() {
                // Normalize "YYYY-MM-DD at HH:MM" -> "YYYY-MM-DD HH:MM"
                let normalized_time = time_part.replace(" at ", " ");
                return Some((capitalize_first(title), normalized_time));
            }
        }
    }

    // Check for trailing vague phrases like "tomorrow morning", "tonight", "later".
    for vague in [
        " tomorrow morning",
        " tomorrow afternoon",
        " tomorrow evening",
        " tomorrow night",
        " tomorrow",
        " tonight",
        " this afternoon",
        " this evening",
        " later today",
        " later",
    ] {
        if lower.ends_with(vague) {
            let title = body[..body.len() - vague.len()].trim();
            let time_part = vague.trim();
            if !title.is_empty() {
                return Some((capitalize_first(title), time_part.to_string()));
            }
        }
    }

    Some((capitalize_first(body), String::new()))
}

fn parse_acknowledge_reminder(text: &str) -> Option<String> {
    let trimmed = text.trim().trim_end_matches(['.', '!', '?']).trim();
    for prefix in [
        "acknowledge reminder ",
        "acknowledge the reminder ",
        "ack reminder ",
        "acknowledge ",
    ] {
        if let Some(rest) = strip_prefix_ci(trimmed, prefix) {
            return Some(rest.trim().to_string());
        }
    }
    if trimmed.eq_ignore_ascii_case("acknowledge reminder")
        || trimmed.eq_ignore_ascii_case("acknowledge the reminder")
    {
        return Some(String::new());
    }
    None
}

fn parse_cancel_reminder(text: &str) -> Option<String> {
    let trimmed = text.trim().trim_end_matches(['.', '!', '?']).trim();
    for prefix in [
        "cancel reminder ",
        "cancel the reminder ",
        "delete reminder ",
    ] {
        if let Some(rest) = strip_prefix_ci(trimmed, prefix) {
            let clean = rest.trim();
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
    }
    None
}

fn parse_lighting_scene(text: &str) -> Option<String> {
    let trimmed = text.trim().trim_end_matches(['.', '!', '?']).trim();
    let lower = trimmed.to_lowercase();
    if !lower.contains("scene") && !lower.contains("light") && !lower.contains("lighting") {
        return None;
    }
    for prefix in [
        "activate the ",
        "activate ",
        "turn on the ",
        "turn on ",
        "set lighting to ",
        "set lights to ",
        "run scene ",
    ] {
        if let Some(rest) = strip_prefix_ci(trimmed, prefix) {
            let clean = rest
                .trim_end_matches(" lighting scene")
                .trim_end_matches(" light scene")
                .trim_end_matches(" scene")
                .trim_end_matches(" lighting")
                .trim_end_matches(" lights")
                .trim();
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
    }
    None
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.trim().chars();
    match chars.next() {
        None => String::new(),
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
    }
}
