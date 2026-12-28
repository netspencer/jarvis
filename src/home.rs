use crate::config::Config;
use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;
use tokio_tungstenite::tungstenite::Message;

pub const DEFAULT_HA_CONNECT_TIMEOUT_MS: u64 = 5_000;
pub const DEFAULT_HA_COMMAND_TIMEOUT_MS: u64 = 5_000;

/// Strict single-scene Home Assistant configuration.
/// `token` is kept private and redacted in `Debug` so it never leaks to logs or clients.
#[derive(Clone)]
pub struct HomeSceneConfig {
    pub url: String,
    token: String,
    pub scene_entity: String,
    pub scene_name: String,
    pub connect_timeout: Duration,
    pub command_timeout: Duration,
}

impl std::fmt::Debug for HomeSceneConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HomeSceneConfig")
            .field("url", &self.url)
            .field("token", &"[REDACTED]")
            .field("scene_entity", &self.scene_entity)
            .field("scene_name", &self.scene_name)
            .finish()
    }
}

impl HomeSceneConfig {
    pub fn new(
        url: impl Into<String>,
        token: impl Into<String>,
        scene_entity: impl Into<String>,
        scene_name: impl Into<String>,
    ) -> Result<Self, HomeError> {
        let url = url.into().trim().to_string();
        let token = token.into().trim().to_string();
        let scene_entity = scene_entity.into().trim().to_string();
        let scene_name = scene_name.into().trim().to_string();

        if url.is_empty() || token.is_empty() || scene_entity.is_empty() {
            return Err(HomeError::NotConfigured);
        }
        if !scene_entity.starts_with("scene.") {
            return Err(HomeError::InvalidConfig(
                "allowlisted Home Assistant entity must be in the 'scene.' domain".to_string(),
            ));
        }

        let final_name = if scene_name.is_empty() {
            scene_entity.clone()
        } else {
            scene_name
        };

        Ok(Self {
            url,
            token,
            scene_entity,
            scene_name: final_name,
            connect_timeout: Duration::from_millis(DEFAULT_HA_CONNECT_TIMEOUT_MS),
            command_timeout: Duration::from_millis(DEFAULT_HA_COMMAND_TIMEOUT_MS),
        })
    }

    pub fn from_app_config(config: &Config) -> Option<Self> {
        let (Some(url), Some(token), Some(entity)) = (
            config.ha_url.as_deref(),
            config.ha_token.as_deref(),
            config.ha_scene_entity.as_deref(),
        ) else {
            return None;
        };
        let scene_name = config.home_scene_name.as_deref().unwrap_or(entity);
        Self::new(url, token, entity, scene_name).ok()
    }

    pub fn with_timeouts(mut self, connect_timeout: Duration, command_timeout: Duration) -> Self {
        self.connect_timeout = connect_timeout;
        self.command_timeout = command_timeout;
        self
    }

    /// Resolve a user/model-supplied scene name against the strict single-entry allowlist.
    /// Rejects any unknown entity ID or unlisted friendly name before opening a connection.
    pub fn resolve_allowlisted_entity(&self, requested: &str) -> Result<&str, HomeError> {
        let trimmed = requested.trim();
        if trimmed.is_empty() {
            return Err(HomeError::UnknownEntity(
                "No lighting scene name was specified.".to_string(),
            ));
        }
        let norm_req = trimmed.to_lowercase();
        let norm_name = self.scene_name.trim().to_lowercase();
        let norm_entity = self.scene_entity.trim().to_lowercase();

        if norm_req == norm_name || norm_req == norm_entity {
            Ok(&self.scene_entity)
        } else {
            Err(HomeError::UnknownEntity(format!(
                "Scene '{}' is not on the approved Home Assistant allowlist (only '{}' is permitted).",
                trimmed, self.scene_name
            )))
        }
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum HomeError {
    #[error("Home Assistant lighting scene is not configured")]
    NotConfigured,

    #[error("invalid Home Assistant configuration: {0}")]
    InvalidConfig(String),

    #[error("{0}")]
    UnknownEntity(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SceneActivationResult {
    /// Home Assistant accepted `scene.turn_on`.
    /// IMPORTANT: Service acceptance does NOT confirm physical light state.
    AcceptedUnconfirmedState {
        entity_id: String,
        scene_name: String,
    },
    /// Hub could not be reached before any service call was dispatched.
    HubDisconnected(String),
    /// The `call_service` frame was dispatched, then the connection dropped or timed out
    /// before receiving the result. Callers MUST NOT automatically retry.
    UncertainOutcome(String),
    /// Home Assistant rejected authentication or returned `success: false`.
    Rejected(String),
}

impl SceneActivationResult {
    pub fn receipt_status(&self) -> &'static str {
        match self {
            SceneActivationResult::AcceptedUnconfirmedState { .. } => "accepted_unconfirmed_state",
            SceneActivationResult::HubDisconnected(_) => "error",
            SceneActivationResult::UncertainOutcome(_) => "uncertain",
            SceneActivationResult::Rejected(_) => "error",
        }
    }

    pub fn receipt_message(&self) -> String {
        match self {
            SceneActivationResult::AcceptedUnconfirmedState { scene_name, .. } => format!(
                "Home Assistant accepted the '{scene_name}' lighting scene request (physical light state is not confirmed)."
            ),
            SceneActivationResult::HubDisconnected(reason) => format!(
                "Could not reach Home Assistant to activate the lighting scene: {reason}"
            ),
            SceneActivationResult::UncertainOutcome(reason) => format!(
                "The lighting scene command was sent to Home Assistant, but the outcome is uncertain ({reason}). Did not retry automatically; please check the lights."
            ),
            SceneActivationResult::Rejected(reason) => {
                format!("Home Assistant rejected the lighting scene request: {reason}")
            }
        }
    }
}

#[async_trait]
pub trait HomeClient: Send + Sync + std::fmt::Debug {
    fn configured_scene_name(&self) -> &str;
    fn configured_scene_entity(&self) -> &str;

    /// Validate `requested` against the server-side allowlist and attempt to activate the scene once.
    /// NEVER automatically retries an uncertain or timed-out command.
    async fn activate_scene(&self, requested: &str) -> Result<SceneActivationResult, HomeError>;
}

/// Real Home Assistant WebSocket API client implementing:
/// `auth_required` -> `auth` -> `auth_ok` -> `call_service(scene.turn_on)` -> `result`.
#[derive(Debug, Clone)]
pub struct HomeAssistantWsClient {
    config: HomeSceneConfig,
}

impl HomeAssistantWsClient {
    pub fn new(config: HomeSceneConfig) -> Self {
        Self { config }
    }
}

#[derive(Deserialize)]
struct HaIncoming {
    #[serde(rename = "type")]
    msg_type: String,
    #[serde(default)]
    id: Option<u64>,
    #[serde(default)]
    success: Option<bool>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    error: Option<HaErrorBody>,
}

#[derive(Deserialize)]
struct HaErrorBody {
    #[serde(default)]
    message: Option<String>,
}

#[async_trait]
impl HomeClient for HomeAssistantWsClient {
    fn configured_scene_name(&self) -> &str {
        &self.config.scene_name
    }

    fn configured_scene_entity(&self) -> &str {
        &self.config.scene_entity
    }

    async fn activate_scene(&self, requested: &str) -> Result<SceneActivationResult, HomeError> {
        let entity_id = self.config.resolve_allowlisted_entity(requested)?;

        // 1. Connect to Home Assistant WebSocket (no command sent yet).
        let connect_res = tokio::time::timeout(
            self.config.connect_timeout,
            tokio_tungstenite::connect_async(&self.config.url),
        )
        .await;

        let (mut ws_stream, _) = match connect_res {
            Ok(Ok(pair)) => pair,
            Ok(Err(err)) => {
                return Ok(SceneActivationResult::HubDisconnected(format!(
                    "connection failed ({err})"
                )));
            }
            Err(_) => {
                return Ok(SceneActivationResult::HubDisconnected(
                    "connection timed out".to_string(),
                ));
            }
        };

        // 2. Expect `auth_required`.
        match read_ha_json(&mut ws_stream, self.config.command_timeout).await {
            Ok(msg) if msg.msg_type == "auth_required" => {}
            Ok(msg) if msg.msg_type == "auth_ok" => {}
            Ok(msg) => {
                return Ok(SceneActivationResult::HubDisconnected(format!(
                    "unexpected initial handshake message '{}'",
                    msg.msg_type
                )));
            }
            Err(reason) => {
                return Ok(SceneActivationResult::HubDisconnected(reason));
            }
        }

        // 3. Send `auth` with token (never logged).
        let auth_payload = serde_json::json!({
            "type": "auth",
            "access_token": &self.config.token,
        });
        if let Err(err) = ws_stream
            .send(Message::Text(auth_payload.to_string().into()))
            .await
        {
            return Ok(SceneActivationResult::HubDisconnected(format!(
                "failed sending auth frame ({err})"
            )));
        }

        // 4. Expect `auth_ok`.
        match read_ha_json(&mut ws_stream, self.config.command_timeout).await {
            Ok(msg) if msg.msg_type == "auth_ok" => {}
            Ok(msg) if msg.msg_type == "auth_invalid" => {
                let detail = msg
                    .message
                    .unwrap_or_else(|| "authentication failed".to_string());
                return Ok(SceneActivationResult::Rejected(detail));
            }
            Ok(msg) => {
                return Ok(SceneActivationResult::Rejected(format!(
                    "unexpected auth response '{}'",
                    msg.msg_type
                )));
            }
            Err(reason) => {
                return Ok(SceneActivationResult::HubDisconnected(reason));
            }
        }

        // 5. Send `call_service` for `scene.turn_on` on the single allowlisted entity.
        let call_id: u64 = 1;
        let call_payload = serde_json::json!({
            "id": call_id,
            "type": "call_service",
            "domain": "scene",
            "service": "turn_on",
            "service_data": {
                "entity_id": entity_id,
            }
        });

        if let Err(err) = ws_stream
            .send(Message::Text(call_payload.to_string().into()))
            .await
        {
            return Ok(SceneActivationResult::UncertainOutcome(format!(
                "transport error while sending scene command ({err})"
            )));
        }

        // 6. Wait for matching `result` frame. From this point onward, any disconnect or timeout
        // is an UncertainOutcome and MUST NOT be retried automatically.
        let deadline = tokio::time::Instant::now() + self.config.command_timeout;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Ok(SceneActivationResult::UncertainOutcome(
                    "timed out waiting for Home Assistant acknowledgement".to_string(),
                ));
            }

            match read_ha_json(&mut ws_stream, remaining).await {
                Ok(msg) if msg.msg_type == "result" && msg.id == Some(call_id) => {
                    let _ = ws_stream.close(None).await;
                    if msg.success == Some(true) {
                        return Ok(SceneActivationResult::AcceptedUnconfirmedState {
                            entity_id: entity_id.to_string(),
                            scene_name: self.config.scene_name.clone(),
                        });
                    } else {
                        let detail = msg
                            .error
                            .and_then(|e| e.message)
                            .or(msg.message)
                            .unwrap_or_else(|| "service call returned success=false".to_string());
                        return Ok(SceneActivationResult::Rejected(detail));
                    }
                }
                Ok(_) => {
                    // Ignore unrelated event frames while waiting for our result ID.
                    continue;
                }
                Err(reason) => {
                    return Ok(SceneActivationResult::UncertainOutcome(reason));
                }
            }
        }
    }
}

async fn read_ha_json<S>(ws_stream: &mut S, timeout: Duration) -> Result<HaIncoming, String>
where
    S: StreamExt<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err("timed out waiting for Home Assistant response".to_string());
        }
        match tokio::time::timeout(remaining, ws_stream.next()).await {
            Ok(Some(Ok(Message::Text(txt)))) => {
                return serde_json::from_str::<HaIncoming>(txt.as_str())
                    .map_err(|e| format!("invalid Home Assistant JSON frame: {e}"));
            }
            Ok(Some(Ok(Message::Ping(_)))) | Ok(Some(Ok(Message::Pong(_)))) => continue,
            Ok(Some(Ok(Message::Close(_)))) | Ok(None) => {
                return Err("Home Assistant closed the WebSocket connection".to_string());
            }
            Ok(Some(Ok(_))) => continue,
            Ok(Some(Err(err))) => {
                return Err(format!("WebSocket error: {err}"));
            }
            Err(_) => {
                return Err("timed out waiting for Home Assistant response".to_string());
            }
        }
    }
}

pub fn build_home_client_from_config(config: &Config) -> Option<Arc<dyn HomeClient>> {
    HomeSceneConfig::from_app_config(config)
        .map(|cfg| Arc::new(HomeAssistantWsClient::new(cfg)) as Arc<dyn HomeClient>)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_resolution_and_token_redaction() {
        let cfg = HomeSceneConfig::new(
            "ws://127.0.0.1:8123/api/websocket",
            "secret-ha-token-xyz",
            "scene.kitchen_dinner",
            "Dinner",
        )
        .unwrap();

        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("secret-ha-token-xyz"));
        assert!(dbg.contains("[REDACTED]"));

        assert_eq!(
            cfg.resolve_allowlisted_entity("dinner").unwrap(),
            "scene.kitchen_dinner"
        );
        assert_eq!(
            cfg.resolve_allowlisted_entity("scene.kitchen_dinner")
                .unwrap(),
            "scene.kitchen_dinner"
        );
        assert!(matches!(
            cfg.resolve_allowlisted_entity("lock.front_door"),
            Err(HomeError::UnknownEntity(_))
        ));
        assert!(matches!(
            cfg.resolve_allowlisted_entity("scene.other"),
            Err(HomeError::UnknownEntity(_))
        ));

        let non_scene = HomeSceneConfig::new(
            "ws://127.0.0.1:8123/api/websocket",
            "tok",
            "lock.front_door",
            "Unlock",
        );
        assert!(matches!(non_scene, Err(HomeError::InvalidConfig(_))));
    }
}
