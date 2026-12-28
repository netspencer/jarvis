use crate::auth::{DeviceRecord, DeviceRole};
use crate::display::{manual_route_prompt, DisplayHub, ShowGroceriesOutcome};
use crate::groceries::{self, normalize_item_name, GroceryItem};
use crate::home::{HomeClient, HomeError};
use crate::reminders::{self, normalize_reminder_title, ReminderTimeError};
use crate::server::ControllerHub;
use crate::store::{
    canonical_payload_hash, format_utc, OperationReceipt, ReceiptContext, ReminderItem, Store,
    StoreError,
};
use rig::completion::ToolDefinition;
use rig::tool::Tool;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogicalTool {
    GroceriesList,
    GroceriesAdd,
    GroceriesSetChecked,
    DisplayShowGroceries,
    DisplayDismiss,
    RemindersCreate,
    RemindersList,
    RemindersCancel,
    RemindersAcknowledge,
    HomeActivateScene,
}

impl LogicalTool {
    pub fn logical_name(&self) -> &'static str {
        match self {
            LogicalTool::GroceriesList => "groceries.list",
            LogicalTool::GroceriesAdd => "groceries.add",
            LogicalTool::GroceriesSetChecked => "groceries.set_checked",
            LogicalTool::DisplayShowGroceries => "display.show_groceries",
            LogicalTool::DisplayDismiss => "display.dismiss",
            LogicalTool::RemindersCreate => "reminders.create",
            LogicalTool::RemindersList => "reminders.list",
            LogicalTool::RemindersCancel => "reminders.cancel",
            LogicalTool::RemindersAcknowledge => "reminders.acknowledge",
            LogicalTool::HomeActivateScene => "home.activate_scene",
        }
    }

    pub fn provider_name(&self) -> &'static str {
        match self {
            LogicalTool::GroceriesList => "groceries_list",
            LogicalTool::GroceriesAdd => "groceries_add",
            LogicalTool::GroceriesSetChecked => "groceries_set_checked",
            LogicalTool::DisplayShowGroceries => "display_show_groceries",
            LogicalTool::DisplayDismiss => "display_dismiss",
            LogicalTool::RemindersCreate => "reminders_create",
            LogicalTool::RemindersList => "reminders_list",
            LogicalTool::RemindersCancel => "reminders_cancel",
            LogicalTool::RemindersAcknowledge => "reminders_acknowledge",
            LogicalTool::HomeActivateScene => "home_activate_scene",
        }
    }

    /// Resolve a provider tool name (or logical name) against the allowed registry.
    /// Rejects `home_activate_scene` whenever Home Assistant is unconfigured.
    pub fn from_provider_name(name: &str, home_enabled: bool) -> Option<Self> {
        let tool = match name.trim() {
            "groceries_list" | "groceries.list" => LogicalTool::GroceriesList,
            "groceries_add" | "groceries.add" => LogicalTool::GroceriesAdd,
            "groceries_set_checked" | "groceries.set_checked" => LogicalTool::GroceriesSetChecked,
            "display_show_groceries" | "display.show_groceries" => {
                LogicalTool::DisplayShowGroceries
            }
            "display_dismiss" | "display.dismiss" => LogicalTool::DisplayDismiss,
            "reminders_create" | "reminders.create" => LogicalTool::RemindersCreate,
            "reminders_list" | "reminders.list" => LogicalTool::RemindersList,
            "reminders_cancel" | "reminders.cancel" => LogicalTool::RemindersCancel,
            "reminders_acknowledge" | "reminders.acknowledge" => LogicalTool::RemindersAcknowledge,
            "home_activate_scene" | "home.activate_scene" if home_enabled => {
                LogicalTool::HomeActivateScene
            }
            _ => return None,
        };
        Some(tool)
    }
}

/// Shared runtime dependencies supplied exclusively by Rust (never from model arguments).
#[derive(Clone)]
pub struct ToolRuntime {
    pub store: Store,
    pub display: Arc<DisplayHub>,
    pub controller_hub: Arc<ControllerHub>,
    pub home_client: Option<Arc<dyn HomeClient>>,
    pub timezone: String,
}

impl std::fmt::Debug for ToolRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolRuntime")
            .field("home_enabled", &self.home_client.is_some())
            .field("timezone", &self.timezone)
            .finish()
    }
}

#[derive(Debug, Error)]
pub enum ToolExecError {
    #[error("unknown or disabled tool: '{0}'")]
    UnknownTool(String),

    #[error("unauthorized caller role")]
    Unauthorized,

    #[error("invalid tool arguments: {0}")]
    InvalidArguments(String),

    #[error("policy rejected: {0}")]
    PolicyRejected(String),

    #[error("storage error: {0}")]
    Store(#[from] StoreError),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolExecutionOutput {
    /// Committed operation receipt (for mutating / action tools).
    pub receipt: Option<OperationReceipt>,
    /// Human-readable summary grounded in the actual tool result.
    pub summary: String,
    /// Structured JSON payload fed back to the LLM on multi-step turns.
    pub model_result: serde_json::Value,
    /// True if the tool needs user clarification before mutating (e.g. ambiguous item or vague time).
    pub needs_clarification: bool,
    /// Whether this tool interacted with groceries (used to update caller's in-memory session topic).
    pub touched_groceries: bool,
}

/// Return the provider-compatible Rig `ToolDefinition` list for all currently enabled tools.
/// `home_activate_scene` is strictly omitted when Home Assistant is unconfigured.
pub fn available_tool_definitions(home_scene_name: Option<&str>) -> Vec<ToolDefinition> {
    let mut defs = vec![
        ToolDefinition {
            name: LogicalTool::GroceriesList.provider_name().to_string(),
            description: "List all current items on the shared household grocery list.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: LogicalTool::GroceriesAdd.provider_name().to_string(),
            description: "Add an item to the shared household grocery list.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string",
                        "description": "Name of the grocery item to add (e.g. 'Coffee', 'Milk')."
                    },
                    "quantity": {
                        "type": "string",
                        "description": "Optional explicit quantity (e.g. '1 bag', '2 cartons')."
                    }
                },
                "required": ["name"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: LogicalTool::GroceriesSetChecked.provider_name().to_string(),
            description: "Mark a grocery item checked off (checked=true) or restore it (checked=false).".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "Stable grocery item UUID if known."
                    },
                    "name": {
                        "type": "string",
                        "description": "Grocery item name if id is not known."
                    },
                    "checked": {
                        "type": "boolean",
                        "description": "Desired checked state: true to check off, false to restore."
                    }
                },
                "required": ["checked"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: LogicalTool::DisplayShowGroceries
                .provider_name()
                .to_string(),
            description: "Show the approved household grocery list on the active Mac presentation window. Cannot show arbitrary text or private content.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "room": {
                        "type": "string",
                        "description": "Optional room/TV name if the user explicitly requested a specific room."
                    }
                },
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: LogicalTool::DisplayDismiss.provider_name().to_string(),
            description: "Dismiss the active card and blank the Mac presentation window.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: LogicalTool::RemindersCreate.provider_name().to_string(),
            description: "Create a household reminder for a specific date and time in the household timezone.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "title": {
                        "type": "string",
                        "description": "Short reminder description."
                    },
                    "local_datetime": {
                        "type": "string",
                        "description": "Local date and time as 'YYYY-MM-DD HH:MM' in household timezone."
                    },
                    "due_at_utc": {
                        "type": "string",
                        "description": "Optional explicit RFC3339 UTC timestamp."
                    }
                },
                "required": ["title"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: LogicalTool::RemindersList.provider_name().to_string(),
            description: "List scheduled, due, acknowledged, and canceled household reminders.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: LogicalTool::RemindersAcknowledge
                .provider_name()
                .to_string(),
            description: "Acknowledge a due household reminder.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Reminder UUID." },
                    "title": { "type": "string", "description": "Reminder title if UUID is unknown." }
                },
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: LogicalTool::RemindersCancel.provider_name().to_string(),
            description: "Cancel a scheduled or due household reminder.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Reminder UUID." },
                    "title": { "type": "string", "description": "Reminder title if UUID is unknown." }
                },
                "additionalProperties": false
            }),
        },
    ];

    if let Some(scene_name) = home_scene_name {
        defs.push(ToolDefinition {
            name: LogicalTool::HomeActivateScene.provider_name().to_string(),
            description: format!(
                "Activate the single preconfigured Home Assistant lighting scene ('{scene_name}')."
            ),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "scene_name": {
                        "type": "string",
                        "description": format!("Friendly scene name (only '{scene_name}' is allowed).")
                    }
                },
                "required": ["scene_name"],
                "additionalProperties": false
            }),
        });
    }

    defs
}

#[derive(Deserialize)]
struct GroceriesAddArgs {
    name: String,
    #[serde(default)]
    quantity: Option<String>,
}

#[derive(Deserialize)]
struct GroceriesSetCheckedArgs {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    checked: bool,
}

#[derive(Deserialize)]
struct RemindersCreateArgs {
    title: String,
    #[serde(default)]
    due_at_utc: Option<String>,
    #[serde(default)]
    local_datetime: Option<String>,
}

#[derive(Deserialize)]
struct ReminderTargetArgs {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    title: Option<String>,
}

#[derive(Deserialize)]
struct HomeActivateSceneArgs {
    scene_name: String,
}

/// Execute a validated tool call using the exact same Rust handlers as `/api/commands` (KTD3).
/// Caller identity, role, turn/request IDs, and authorization are always supplied by Rust.
pub async fn execute_tool_call(
    runtime: &ToolRuntime,
    caller: &DeviceRecord,
    provider_tool_name: &str,
    raw_arguments: &str,
    turn_id: &str,
    step_index: i64,
) -> Result<ToolExecutionOutput, ToolExecError> {
    if caller.role != DeviceRole::Controller {
        return Err(ToolExecError::Unauthorized);
    }

    let home_enabled = runtime.home_client.is_some();
    let logical = LogicalTool::from_provider_name(provider_tool_name, home_enabled)
        .ok_or_else(|| ToolExecError::UnknownTool(provider_tool_name.to_string()))?;

    let args_value: serde_json::Value = if raw_arguments.trim().is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_str(raw_arguments)
            .map_err(|e| ToolExecError::InvalidArguments(format!("malformed JSON: {e}")))?
    };

    if !args_value.is_object() {
        return Err(ToolExecError::InvalidArguments(
            "tool arguments must be a JSON object".to_string(),
        ));
    }

    // Reject any attempt by a model to inject identity/auth override parameters.
    if let Some(obj) = args_value.as_object() {
        for forbidden in [
            "device_id",
            "caller",
            "role",
            "auth",
            "token",
            "session_token",
        ] {
            if obj.contains_key(forbidden) {
                return Err(ToolExecError::PolicyRejected(format!(
                    "argument '{forbidden}' cannot be controlled by the model"
                )));
            }
        }
    }

    match logical {
        LogicalTool::GroceriesList => {
            let list = groceries::list_groceries(&runtime.store).await?;
            let open_items: Vec<&GroceryItem> = list.items.iter().filter(|i| !i.checked).collect();
            let summary = if open_items.is_empty() {
                "The grocery list is empty.".to_string()
            } else {
                let names: Vec<String> = open_items
                    .iter()
                    .map(|i| match &i.quantity {
                        Some(q) => format!("{} ({})", i.name, q),
                        None => i.name.clone(),
                    })
                    .collect();
                format!("On the grocery list: {}.", names.join(", "))
            };
            Ok(ToolExecutionOutput {
                receipt: None,
                summary,
                model_result: serde_json::json!({
                    "revision": list.revision,
                    "items": list.items,
                }),
                needs_clarification: false,
                touched_groceries: true,
            })
        }

        LogicalTool::GroceriesAdd => {
            let parsed: GroceriesAddArgs = serde_json::from_value(args_value.clone())
                .map_err(|e| ToolExecError::InvalidArguments(e.to_string()))?;
            let trimmed_name = parsed.name.trim();
            if trimmed_name.is_empty() {
                return Err(ToolExecError::InvalidArguments(
                    "item name must not be empty".to_string(),
                ));
            }
            let norm_name = normalize_item_name(trimmed_name);
            let norm_qty = parsed
                .quantity
                .as_deref()
                .map(|q| q.trim().to_lowercase())
                .unwrap_or_default();
            let normalized_key = format!("groceries.add:{norm_name}:{norm_qty}");
            let payload_hash = canonical_payload_hash("groceries.add", &args_value);
            let ctx = ReceiptContext::TurnStep {
                turn_id: turn_id.to_string(),
                step_index,
                normalized_action_key: Some(normalized_key),
            };

            let outcome = groceries::add_grocery(
                &runtime.store,
                &caller.id,
                ctx,
                &payload_hash,
                trimmed_name,
                parsed.quantity,
            )
            .await?;

            if outcome.mutated {
                runtime
                    .controller_hub
                    .broadcast_groceries(outcome.revision, outcome.items.clone());
                runtime
                    .display
                    .on_groceries_committed(outcome.revision, &outcome.items)
                    .await;
            }

            let summary = outcome.receipt.message.clone();
            let model_result = serde_json::to_value(&outcome.receipt).unwrap_or_default();
            Ok(ToolExecutionOutput {
                receipt: Some(outcome.receipt),
                summary,
                model_result,
                needs_clarification: false,
                touched_groceries: true,
            })
        }

        LogicalTool::GroceriesSetChecked => {
            let parsed: GroceriesSetCheckedArgs = serde_json::from_value(args_value.clone())
                .map_err(|e| ToolExecError::InvalidArguments(e.to_string()))?;

            let resolved_id = if let Some(id) = parsed
                .id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                id.to_string()
            } else if let Some(name) = parsed
                .name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let list = groceries::list_groceries(&runtime.store).await?;
                match resolve_grocery_by_name(&list.items, name, parsed.checked) {
                    ItemResolution::Found(item) => item.id,
                    ItemResolution::NotFound => {
                        let msg = format!("I couldn't find '{name}' on the grocery list.");
                        return Ok(ToolExecutionOutput {
                            receipt: None,
                            summary: msg.clone(),
                            model_result: serde_json::json!({
                                "status": "not_found",
                                "message": msg
                            }),
                            needs_clarification: true,
                            touched_groceries: true,
                        });
                    }
                    ItemResolution::Ambiguous(candidates) => {
                        let names: Vec<String> =
                            candidates.iter().map(|i| i.name.clone()).collect();
                        let msg = format!("Which item did you mean: {}?", names.join(" or "));
                        return Ok(ToolExecutionOutput {
                            receipt: None,
                            summary: msg.clone(),
                            model_result: serde_json::json!({
                                "status": "ambiguous",
                                "message": msg,
                                "candidates": names,
                            }),
                            needs_clarification: true,
                            touched_groceries: true,
                        });
                    }
                }
            } else {
                return Err(ToolExecError::InvalidArguments(
                    "either 'id' or 'name' is required for groceries_set_checked".to_string(),
                ));
            };

            let normalized_key =
                format!("groceries.set_checked:{}:{}", resolved_id, parsed.checked);
            let canonical_args = serde_json::json!({
                "id": resolved_id,
                "checked": parsed.checked,
            });
            let payload_hash = canonical_payload_hash("groceries.set_checked", &canonical_args);
            let ctx = ReceiptContext::TurnStep {
                turn_id: turn_id.to_string(),
                step_index,
                normalized_action_key: Some(normalized_key),
            };

            let outcome = groceries::set_grocery_checked(
                &runtime.store,
                &caller.id,
                ctx,
                &payload_hash,
                &resolved_id,
                parsed.checked,
            )
            .await?;

            if outcome.mutated {
                runtime
                    .controller_hub
                    .broadcast_groceries(outcome.revision, outcome.items.clone());
                runtime
                    .display
                    .on_groceries_committed(outcome.revision, &outcome.items)
                    .await;
            }

            let summary = outcome.receipt.message.clone();
            let model_result = serde_json::to_value(&outcome.receipt).unwrap_or_default();
            Ok(ToolExecutionOutput {
                receipt: Some(outcome.receipt),
                summary,
                model_result,
                needs_clarification: false,
                touched_groceries: true,
            })
        }

        LogicalTool::DisplayShowGroceries => {
            // Strictly reject any arbitrary text, HTML, transcripts, or private fields!
            if let Some(obj) = args_value.as_object() {
                for key in obj.keys() {
                    if key != "room" {
                        return Err(ToolExecError::PolicyRejected(
                            "The shared display only supports approved household views (groceries) and cannot display arbitrary text or private conversation content.".to_string(),
                        ));
                    }
                }
            }

            let room = args_value
                .get("room")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);

            let norm_key = format!(
                "display.show_groceries:{}",
                room.as_deref().unwrap_or("").to_lowercase()
            );
            let payload_hash = canonical_payload_hash("display.show_groceries", &args_value);
            let ctx = ReceiptContext::TurnStep {
                turn_id: turn_id.to_string(),
                step_index,
                normalized_action_key: Some(norm_key),
            };

            let receipt = execute_display_show_groceries(
                runtime,
                &caller.id,
                ctx,
                &payload_hash,
                room.as_deref(),
            )
            .await?;

            let summary = receipt.message.clone();
            let model_result = serde_json::to_value(&receipt).unwrap_or_default();
            Ok(ToolExecutionOutput {
                receipt: Some(receipt),
                summary,
                model_result,
                needs_clarification: false,
                touched_groceries: true,
            })
        }

        LogicalTool::DisplayDismiss => {
            if let Some(obj) = args_value.as_object() {
                if !obj.is_empty() {
                    return Err(ToolExecError::InvalidArguments(
                        "display_dismiss takes no arguments".to_string(),
                    ));
                }
            }
            let payload_hash = canonical_payload_hash("display.dismiss", &serde_json::json!({}));
            let ctx = ReceiptContext::TurnStep {
                turn_id: turn_id.to_string(),
                step_index,
                normalized_action_key: Some("display.dismiss".to_string()),
            };
            let receipt = execute_display_dismiss(runtime, &caller.id, ctx, &payload_hash).await?;
            let summary = receipt.message.clone();
            let model_result = serde_json::to_value(&receipt).unwrap_or_default();
            Ok(ToolExecutionOutput {
                receipt: Some(receipt),
                summary,
                model_result,
                needs_clarification: false,
                touched_groceries: false,
            })
        }

        LogicalTool::RemindersList => {
            let items = reminders::list_reminders(&runtime.store).await?;
            let active: Vec<&ReminderItem> = items
                .iter()
                .filter(|r| r.state == "due" || r.state == "scheduled")
                .collect();
            let summary = if active.is_empty() {
                "There are no active reminders.".to_string()
            } else {
                let parts: Vec<String> = active
                    .iter()
                    .map(|r| format!("{} ({}, {})", r.title, r.due_local_display, r.state))
                    .collect();
                format!("Active reminders: {}.", parts.join("; "))
            };
            Ok(ToolExecutionOutput {
                receipt: None,
                summary,
                model_result: serde_json::json!({ "reminders": items }),
                needs_clarification: false,
                touched_groceries: false,
            })
        }

        LogicalTool::RemindersCreate => {
            let parsed: RemindersCreateArgs = serde_json::from_value(args_value.clone())
                .map_err(|e| ToolExecError::InvalidArguments(e.to_string()))?;

            let trimmed_title = parsed.title.trim();
            if trimmed_title.is_empty() {
                return Err(ToolExecError::InvalidArguments(
                    "reminder title must not be empty".to_string(),
                ));
            }

            let due_at_utc = match reminders::parse_due_time(
                parsed.due_at_utc.as_deref(),
                parsed.local_datetime.as_deref(),
                &runtime.timezone,
            ) {
                Ok(dt) => dt,
                Err(
                    err @ (ReminderTimeError::NeedsClarification(_)
                    | ReminderTimeError::AmbiguousLocalTime { .. }
                    | ReminderTimeError::NonexistentLocalTime { .. }),
                ) => {
                    let msg = err.to_string();
                    return Ok(ToolExecutionOutput {
                        receipt: None,
                        summary: msg.clone(),
                        model_result: serde_json::json!({
                            "status": "needs_clarification",
                            "message": msg,
                        }),
                        needs_clarification: true,
                        touched_groceries: false,
                    });
                }
                Err(err) => return Err(ToolExecError::InvalidArguments(err.to_string())),
            };

            let norm_title = normalize_reminder_title(trimmed_title);
            let norm_key = format!("reminders.create:{}:{}", norm_title, format_utc(due_at_utc));
            let canonical_args = serde_json::json!({
                "title": trimmed_title,
                "due_at_utc": format_utc(due_at_utc),
            });
            let payload_hash = canonical_payload_hash("reminders.create", &canonical_args);
            let ctx = ReceiptContext::TurnStep {
                turn_id: turn_id.to_string(),
                step_index,
                normalized_action_key: Some(norm_key),
            };

            let outcome = reminders::create_reminder(
                &runtime.store,
                &caller.id,
                ctx,
                &payload_hash,
                trimmed_title,
                due_at_utc,
                &runtime.timezone,
            )
            .await?;

            if outcome.mutated {
                runtime
                    .controller_hub
                    .broadcast_reminders(outcome.reminders.clone());
            }

            let summary = outcome.receipt.message.clone();
            let model_result = serde_json::to_value(&outcome.receipt).unwrap_or_default();
            Ok(ToolExecutionOutput {
                receipt: Some(outcome.receipt),
                summary,
                model_result,
                needs_clarification: false,
                touched_groceries: false,
            })
        }

        LogicalTool::RemindersAcknowledge => {
            let parsed: ReminderTargetArgs = serde_json::from_value(args_value.clone())
                .map_err(|e| ToolExecError::InvalidArguments(e.to_string()))?;
            let resolved_id = match resolve_reminder_target(
                &runtime.store,
                parsed.id.as_deref(),
                parsed.title.as_deref(),
                true,
            )
            .await?
            {
                ReminderResolution::Found(id) => id,
                ReminderResolution::NotFound(msg) | ReminderResolution::Ambiguous(msg) => {
                    return Ok(ToolExecutionOutput {
                        receipt: None,
                        summary: msg.clone(),
                        model_result: serde_json::json!({
                            "status": "needs_clarification",
                            "message": msg,
                        }),
                        needs_clarification: true,
                        touched_groceries: false,
                    });
                }
            };

            let canonical_args = serde_json::json!({ "id": resolved_id });
            let payload_hash = canonical_payload_hash("reminders.acknowledge", &canonical_args);
            let ctx = ReceiptContext::TurnStep {
                turn_id: turn_id.to_string(),
                step_index,
                normalized_action_key: Some(format!("reminders.acknowledge:{resolved_id}")),
            };

            let outcome = reminders::acknowledge_reminder(
                &runtime.store,
                &caller.id,
                ctx,
                &payload_hash,
                &resolved_id,
            )
            .await?;

            if outcome.mutated {
                runtime
                    .controller_hub
                    .broadcast_reminders(outcome.reminders.clone());
            }

            let summary = outcome.receipt.message.clone();
            let model_result = serde_json::to_value(&outcome.receipt).unwrap_or_default();
            Ok(ToolExecutionOutput {
                receipt: Some(outcome.receipt),
                summary,
                model_result,
                needs_clarification: false,
                touched_groceries: false,
            })
        }

        LogicalTool::RemindersCancel => {
            let parsed: ReminderTargetArgs = serde_json::from_value(args_value.clone())
                .map_err(|e| ToolExecError::InvalidArguments(e.to_string()))?;
            let resolved_id = match resolve_reminder_target(
                &runtime.store,
                parsed.id.as_deref(),
                parsed.title.as_deref(),
                false,
            )
            .await?
            {
                ReminderResolution::Found(id) => id,
                ReminderResolution::NotFound(msg) | ReminderResolution::Ambiguous(msg) => {
                    return Ok(ToolExecutionOutput {
                        receipt: None,
                        summary: msg.clone(),
                        model_result: serde_json::json!({
                            "status": "needs_clarification",
                            "message": msg,
                        }),
                        needs_clarification: true,
                        touched_groceries: false,
                    });
                }
            };

            let canonical_args = serde_json::json!({ "id": resolved_id });
            let payload_hash = canonical_payload_hash("reminders.cancel", &canonical_args);
            let ctx = ReceiptContext::TurnStep {
                turn_id: turn_id.to_string(),
                step_index,
                normalized_action_key: Some(format!("reminders.cancel:{resolved_id}")),
            };

            let outcome = reminders::cancel_reminder(
                &runtime.store,
                &caller.id,
                ctx,
                &payload_hash,
                &resolved_id,
            )
            .await?;

            if outcome.mutated {
                runtime
                    .controller_hub
                    .broadcast_reminders(outcome.reminders.clone());
            }

            let summary = outcome.receipt.message.clone();
            let model_result = serde_json::to_value(&outcome.receipt).unwrap_or_default();
            Ok(ToolExecutionOutput {
                receipt: Some(outcome.receipt),
                summary,
                model_result,
                needs_clarification: false,
                touched_groceries: false,
            })
        }

        LogicalTool::HomeActivateScene => {
            let parsed: HomeActivateSceneArgs = serde_json::from_value(args_value.clone())
                .map_err(|e| ToolExecError::InvalidArguments(e.to_string()))?;
            let norm_key = format!(
                "home.activate_scene:{}",
                parsed.scene_name.trim().to_lowercase()
            );
            let payload_hash = canonical_payload_hash("home.activate_scene", &args_value);
            let ctx = ReceiptContext::TurnStep {
                turn_id: turn_id.to_string(),
                step_index,
                normalized_action_key: Some(norm_key),
            };

            let receipt = execute_home_activate_scene(
                runtime,
                &caller.id,
                ctx,
                &payload_hash,
                &parsed.scene_name,
            )
            .await?;

            let summary = receipt.message.clone();
            let model_result = serde_json::to_value(&receipt).unwrap_or_default();
            Ok(ToolExecutionOutput {
                receipt: Some(receipt),
                summary,
                model_result,
                needs_clarification: false,
                touched_groceries: false,
            })
        }
    }
}

/// Shared Rust handler for `display.show_groceries` (used by both `/api/commands` and agent tools).
pub async fn execute_display_show_groceries(
    runtime: &ToolRuntime,
    caller_device_id: &str,
    ctx: ReceiptContext,
    payload_hash: &str,
    room: Option<&str>,
) -> Result<OperationReceipt, StoreError> {
    if let Some(existing) = runtime
        .store
        .check_context_idempotency(caller_device_id, &ctx, payload_hash)
        .await?
    {
        return Ok(existing);
    }

    let list = groceries::list_groceries(&runtime.store).await?;

    let (status, message) = if let Some(room_name) = room.map(str::trim).filter(|s| !s.is_empty()) {
        (
            "display_unavailable".to_string(),
            manual_route_prompt(room_name),
        )
    } else {
        match runtime
            .display
            .show_groceries(list.revision, &list.items)
            .await
        {
            ShowGroceriesOutcome::Confirmed => (
                "ok".to_string(),
                "Showing groceries on the Mac display.".to_string(),
            ),
            ShowGroceriesOutcome::Unavailable => (
                "display_unavailable".to_string(),
                "The Mac display isn't ready.".to_string(),
            ),
            ShowGroceriesOutcome::Unconfirmed => (
                "display_unconfirmed".to_string(),
                "The Mac display did not confirm rendering in time.".to_string(),
            ),
        }
    };

    let request_id = match &ctx {
        ReceiptContext::Direct { request_id } => request_id.clone(),
        ReceiptContext::TurnStep {
            turn_id,
            step_index,
            ..
        } => format!("{turn_id}:{step_index}"),
    };

    let receipt = OperationReceipt {
        receipt_id: Uuid::new_v4().to_string(),
        request_id,
        operation: "display.show_groceries".to_string(),
        status,
        message,
        revision: list.revision,
        item: None,
        reminder: None,
        undo_token: None,
    };

    runtime
        .store
        .record_context_receipt(caller_device_id, ctx, payload_hash, receipt)
        .await
}

/// Shared Rust handler for `display.dismiss` (used by both `/api/commands` and agent tools).
pub async fn execute_display_dismiss(
    runtime: &ToolRuntime,
    caller_device_id: &str,
    ctx: ReceiptContext,
    payload_hash: &str,
) -> Result<OperationReceipt, StoreError> {
    if let Some(existing) = runtime
        .store
        .check_context_idempotency(caller_device_id, &ctx, payload_hash)
        .await?
    {
        return Ok(existing);
    }

    runtime.display.dismiss().await;
    let revision = runtime.store.current_revision().await?;
    let request_id = match &ctx {
        ReceiptContext::Direct { request_id } => request_id.clone(),
        ReceiptContext::TurnStep {
            turn_id,
            step_index,
            ..
        } => format!("{turn_id}:{step_index}"),
    };

    let receipt = OperationReceipt {
        receipt_id: Uuid::new_v4().to_string(),
        request_id,
        operation: "display.dismiss".to_string(),
        status: "ok".to_string(),
        message: "Dismissed the Mac display.".to_string(),
        revision,
        item: None,
        reminder: None,
        undo_token: None,
    };

    runtime
        .store
        .record_context_receipt(caller_device_id, ctx, payload_hash, receipt)
        .await
}

/// Shared Rust handler for `home.activate_scene` (used by both `/api/commands` and agent tools).
pub async fn execute_home_activate_scene(
    runtime: &ToolRuntime,
    caller_device_id: &str,
    ctx: ReceiptContext,
    payload_hash: &str,
    scene_name: &str,
) -> Result<OperationReceipt, StoreError> {
    let revision = runtime.store.current_revision().await?;
    let request_id = match &ctx {
        ReceiptContext::Direct { request_id } => request_id.clone(),
        ReceiptContext::TurnStep {
            turn_id,
            step_index,
            ..
        } => format!("{turn_id}:{step_index}"),
    };

    // Commit before network I/O. If interrupted, replay must never send again.
    let claim_id = Uuid::new_v4().to_string();
    let mut receipt = runtime.store.record_context_receipt(
        caller_device_id, ctx, payload_hash,
        OperationReceipt {
            receipt_id: claim_id.clone(),
            request_id,
            operation: "home.activate_scene".to_string(),
            status: "uncertain".to_string(),
            message: "Scene request in progress or interrupted. Check the lights before trying again.".to_string(),
            revision,
            item: None,
            reminder: None,
            undo_token: None,
        },
    ).await?;
    if receipt.receipt_id != claim_id {
        return Ok(receipt);
    }

    let (status, message) = match &runtime.home_client {
        None => (
            "disabled".to_string(),
            "Home Assistant lighting scene is not configured.".to_string(),
        ),
        Some(client) => match client.activate_scene(scene_name).await {
            Ok(result) => (
                result.receipt_status().to_string(),
                result.receipt_message(),
            ),
            Err(HomeError::UnknownEntity(msg)) => ("error".to_string(), msg),
            Err(HomeError::NotConfigured) => (
                "disabled".to_string(),
                "Home Assistant lighting scene is not configured.".to_string(),
            ),
            Err(HomeError::InvalidConfig(msg)) => ("error".to_string(), msg),
        },
    };

    receipt.status = status;
    receipt.message = message;
    runtime.store.finish_external_command(receipt).await
}

enum ItemResolution {
    Found(GroceryItem),
    NotFound,
    Ambiguous(Vec<GroceryItem>),
}

/// Resolve a grocery item by name with explicit ambiguity detection so we never mutate
/// the wrong item when multiple items match a partial query.
fn resolve_grocery_by_name(
    items: &[GroceryItem],
    query: &str,
    desired_checked: bool,
) -> ItemResolution {
    let norm_query = normalize_item_name(query);
    if norm_query.is_empty() {
        return ItemResolution::NotFound;
    }

    // Prefer items whose current checked state differs from the desired state
    // (open items when checking off; checked items when restoring).
    let target_pool: Vec<&GroceryItem> = items
        .iter()
        .filter(|i| i.checked != desired_checked)
        .collect();
    let search_pool: Vec<&GroceryItem> = if target_pool.is_empty() {
        items.iter().collect()
    } else {
        target_pool
    };

    // 1. Exact case-insensitive match.
    let exact: Vec<GroceryItem> = search_pool
        .iter()
        .filter(|i| normalize_item_name(&i.name) == norm_query)
        .map(|i| (*i).clone())
        .collect();
    if exact.len() == 1 {
        return ItemResolution::Found(exact.into_iter().next().unwrap());
    }
    if exact.len() > 1 {
        return ItemResolution::Ambiguous(exact);
    }

    // 2. Partial / substring match (e.g. "milk" matching "Whole milk" and "Almond milk").
    let partial: Vec<GroceryItem> = search_pool
        .iter()
        .filter(|i| normalize_item_name(&i.name).contains(&norm_query))
        .map(|i| (*i).clone())
        .collect();
    match partial.len() {
        0 => {
            // Fall back across all items in case it is already in the desired state.
            let any_exact: Vec<GroceryItem> = items
                .iter()
                .filter(|i| normalize_item_name(&i.name) == norm_query)
                .cloned()
                .collect();
            if any_exact.len() == 1 {
                ItemResolution::Found(any_exact.into_iter().next().unwrap())
            } else if any_exact.len() > 1 {
                ItemResolution::Ambiguous(any_exact)
            } else {
                ItemResolution::NotFound
            }
        }
        1 => ItemResolution::Found(partial.into_iter().next().unwrap()),
        _ => ItemResolution::Ambiguous(partial),
    }
}

enum ReminderResolution {
    Found(String),
    NotFound(String),
    Ambiguous(String),
}

async fn resolve_reminder_target(
    store: &Store,
    id: Option<&str>,
    title: Option<&str>,
    prefer_due: bool,
) -> Result<ReminderResolution, StoreError> {
    if let Some(id_val) = id.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(ReminderResolution::Found(id_val.to_string()));
    }

    let reminders = reminders::list_reminders(store).await?;
    let active: Vec<&ReminderItem> = reminders
        .iter()
        .filter(|r| {
            if prefer_due {
                r.state == "due" || r.state == "scheduled"
            } else {
                r.state == "scheduled" || r.state == "due"
            }
        })
        .collect();

    if let Some(title_q) = title.map(str::trim).filter(|s| !s.is_empty()) {
        let norm_q = normalize_reminder_title(title_q);
        let matches: Vec<&ReminderItem> = active
            .iter()
            .copied()
            .filter(|r| normalize_reminder_title(&r.title).contains(&norm_q))
            .collect();
        return match matches.len() {
            0 => Ok(ReminderResolution::NotFound(format!(
                "I couldn't find an active reminder matching '{title_q}'."
            ))),
            1 => Ok(ReminderResolution::Found(matches[0].id.clone())),
            _ => {
                let titles: Vec<String> = matches.iter().map(|r| r.title.clone()).collect();
                Ok(ReminderResolution::Ambiguous(format!(
                    "Which reminder did you mean: {}?",
                    titles.join(" or ")
                )))
            }
        };
    }

    if prefer_due {
        let due_only: Vec<&ReminderItem> = active
            .iter()
            .copied()
            .filter(|r| r.state == "due")
            .collect();
        if due_only.len() == 1 {
            return Ok(ReminderResolution::Found(due_only[0].id.clone()));
        }
    }

    Ok(ReminderResolution::NotFound(
        "Please specify which reminder you mean.".to_string(),
    ))
}

// ---------------------------------------------------------------------------
// Rig `Tool` Trait Implementations (KTD3)
// ---------------------------------------------------------------------------

#[derive(Debug, Error)]
#[error("{0}")]
pub struct RigJarvisToolError(String);

impl From<ToolExecError> for RigJarvisToolError {
    fn from(err: ToolExecError) -> Self {
        Self(err.to_string())
    }
}

/// Rig `Tool` wrapper delegating directly to `execute_tool_call` so Rig agents
/// and our bounded execution loop share one authoritative Rust tool layer.
pub struct RigGroceriesAddTool {
    pub runtime: ToolRuntime,
    pub caller: DeviceRecord,
    pub turn_id: String,
    pub step_index: i64,
}

#[derive(Deserialize, Serialize)]
pub struct RigGroceriesAddArgs {
    pub name: String,
    #[serde(default)]
    pub quantity: Option<String>,
}

impl Tool for RigGroceriesAddTool {
    const NAME: &'static str = "groceries_add";
    type Error = RigJarvisToolError;
    type Args = RigGroceriesAddArgs;
    type Output = ToolExecutionOutput;

    async fn definition(&self, _prompt: String) -> ToolDefinition {
        available_tool_definitions(None)
            .into_iter()
            .find(|d| d.name == Self::NAME)
            .expect("groceries_add definition exists")
    }

    async fn call(&self, args: Self::Args) -> Result<Self::Output, Self::Error> {
        let trimmed = args.name.trim();
        if trimmed.is_empty() {
            return Err(RigJarvisToolError(
                "item name must not be empty".to_string(),
            ));
        }
        let args_val =
            serde_json::to_value(&args).map_err(|e| RigJarvisToolError(e.to_string()))?;
        let norm_name = normalize_item_name(trimmed);
        let norm_qty = args
            .quantity
            .as_deref()
            .map(|q| q.trim().to_lowercase())
            .unwrap_or_default();
        let payload_hash = canonical_payload_hash("groceries.add", &args_val);
        let ctx = ReceiptContext::TurnStep {
            turn_id: self.turn_id.clone(),
            step_index: self.step_index,
            normalized_action_key: Some(format!("groceries.add:{norm_name}:{norm_qty}")),
        };
        let outcome = groceries::add_grocery(
            &self.runtime.store,
            &self.caller.id,
            ctx,
            &payload_hash,
            trimmed,
            args.quantity,
        )
        .await
        .map_err(|e| RigJarvisToolError(e.to_string()))?;
        if outcome.mutated {
            self.runtime
                .controller_hub
                .broadcast_groceries(outcome.revision, outcome.items.clone());
            self.runtime
                .display
                .on_groceries_committed(outcome.revision, &outcome.items)
                .await;
        }
        let summary = outcome.receipt.message.clone();
        let model_result = serde_json::to_value(&outcome.receipt).unwrap_or_default();
        Ok(ToolExecutionOutput {
            receipt: Some(outcome.receipt),
            summary,
            model_result,
            needs_clarification: false,
            touched_groceries: true,
        })
    }
}

pub struct RigDisplayShowGroceriesTool {
    pub runtime: ToolRuntime,
    pub caller: DeviceRecord,
    pub turn_id: String,
    pub step_index: i64,
}

#[derive(Deserialize, Serialize, Default)]
pub struct RigDisplayShowGroceriesArgs {
    #[serde(default)]
    pub room: Option<String>,
}

impl Tool for RigDisplayShowGroceriesTool {
    const NAME: &'static str = "display_show_groceries";
    type Error = RigJarvisToolError;
    type Args = RigDisplayShowGroceriesArgs;
    type Output = ToolExecutionOutput;

    async fn definition(&self, _prompt: String) -> ToolDefinition {
        available_tool_definitions(None)
            .into_iter()
            .find(|d| d.name == Self::NAME)
            .expect("display_show_groceries definition exists")
    }

    async fn call(&self, args: Self::Args) -> Result<Self::Output, Self::Error> {
        let args_val =
            serde_json::to_value(&args).map_err(|e| RigJarvisToolError(e.to_string()))?;
        let room = args
            .room
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let payload_hash = canonical_payload_hash("display.show_groceries", &args_val);
        let ctx = ReceiptContext::TurnStep {
            turn_id: self.turn_id.clone(),
            step_index: self.step_index,
            normalized_action_key: Some(format!(
                "display.show_groceries:{}",
                room.unwrap_or("").to_lowercase()
            )),
        };
        let receipt = execute_display_show_groceries(
            &self.runtime,
            &self.caller.id,
            ctx,
            &payload_hash,
            room,
        )
        .await
        .map_err(|e| RigJarvisToolError(e.to_string()))?;
        let summary = receipt.message.clone();
        let model_result = serde_json::to_value(&receipt).unwrap_or_default();
        Ok(ToolExecutionOutput {
            receipt: Some(receipt),
            summary,
            model_result,
            needs_clarification: false,
            touched_groceries: true,
        })
    }
}
