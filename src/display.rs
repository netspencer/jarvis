use crate::clock::Clock;
use crate::groceries::GroceryItem;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc, oneshot, Mutex};
use tokio::time::Instant;
use uuid::Uuid;

pub const DEFAULT_SESSION_DURATION_SECONDS: u64 = 900;
pub const DEFAULT_IDLE_TIMEOUT_SECONDS: u64 = 120;
pub const DEFAULT_ACK_DEADLINE_MS: u64 = 3000;

/// Strictly approved household grocery fields permitted on the shared presentation channel.
/// Never includes transcripts, private context, device metadata, credentials, or raw HTML.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApprovedDisplayGroceryItem {
    pub id: String,
    pub name: String,
    pub quantity: Option<String>,
    pub checked: bool,
}

impl From<&GroceryItem> for ApprovedDisplayGroceryItem {
    fn from(item: &GroceryItem) -> Self {
        Self {
            id: item.id.clone(),
            name: item.name.clone(),
            quantity: item.quantity.clone(),
            checked: item.checked,
        }
    }
}

/// Public display availability status included in controller snapshots and broadcasts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DisplayStatus {
    pub status: String,
    pub label: String,
    pub session_id: Option<String>,
    pub session_expires_at: Option<DateTime<Utc>>,
    pub active_card: String,
    pub card_revision: u64,
}

/// Messages sent from the server to the Mac presentation window over `/ws` (port 8788).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DisplayServerMessage {
    DisplayState {
        session_id: Option<String>,
        session_expires_at: Option<DateTime<Utc>>,
        idle_timeout_seconds: u64,
        card: String,
    },
    ShowGroceries {
        command_id: String,
        presentation_session_id: String,
        revision: u64,
        deadline_ms: u64,
        idle_timeout_seconds: u64,
        items: Vec<ApprovedDisplayGroceryItem>,
    },
    UpdateGroceries {
        presentation_session_id: String,
        revision: u64,
        items: Vec<ApprovedDisplayGroceryItem>,
    },
    AckConfirmed {
        command_id: String,
        presentation_session_id: String,
    },
    Blank {
        reason: String,
    },
    Revoked,
    Pong,
}

/// Messages sent from the Mac presentation window to the server over `/ws` (port 8788).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DisplayClientMessage {
    RenderAck {
        command_id: String,
        presentation_session_id: String,
        revision: u64,
    },
    ClientBlanked {
        reason: String,
    },
    Ping,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestCardResponse {
    pub test_token: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnableSessionResponse {
    pub session_id: String,
    pub expires_at: DateTime<Utc>,
    pub idle_timeout_seconds: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShowGroceriesOutcome {
    Confirmed,
    Unavailable,
    Unconfirmed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveCard {
    Blank,
    Test,
    Groceries,
}

impl ActiveCard {
    fn as_str(&self) -> &'static str {
        match self {
            ActiveCard::Blank => "blank",
            ActiveCard::Test => "test",
            ActiveCard::Groceries => "groceries",
        }
    }
}

#[derive(Debug, Clone)]
struct PresentationSession {
    session_id: String,
    expires_at: DateTime<Utc>,
    idle_timeout_seconds: u64,
}

struct DisplayConnection {
    conn_id: u64,
    device_id: String,
    tx: mpsc::UnboundedSender<DisplayServerMessage>,
}

enum AckFailure {
    Disconnected,
    Superseded,
    SessionEnded,
}

struct PendingAck {
    command_id: String,
    presentation_session_id: String,
    revision: u64,
    deadline: Instant,
    tx: oneshot::Sender<Result<(), AckFailure>>,
}

struct DisplayInner {
    next_conn_id: u64,
    connection: Option<DisplayConnection>,
    session: Option<PresentationSession>,
    active_card: ActiveCard,
    card_revision: u64,
    last_test_token: Option<String>,
    pending_ack: Option<PendingAck>,
}

/// Coordinates the single active Mac presentation window, session lifecycle,
/// render-ack handshake, and live grocery updates.
pub struct DisplayHub {
    clock: Arc<dyn Clock>,
    ack_timeout_ms: u64,
    inner: Mutex<DisplayInner>,
    status_tx: broadcast::Sender<DisplayStatus>,
}

impl std::fmt::Debug for DisplayHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DisplayHub")
            .field("ack_timeout_ms", &self.ack_timeout_ms)
            .finish()
    }
}

impl DisplayHub {
    pub fn new(clock: Arc<dyn Clock>, ack_timeout_ms: u64) -> Self {
        let (status_tx, _) = broadcast::channel(64);
        Self {
            clock,
            ack_timeout_ms,
            inner: Mutex::new(DisplayInner {
                next_conn_id: 1,
                connection: None,
                session: None,
                active_card: ActiveCard::Blank,
                card_revision: 0,
                last_test_token: None,
                pending_ack: None,
            }),
            status_tx,
        }
    }

    pub fn subscribe_status(&self) -> broadcast::Receiver<DisplayStatus> {
        self.status_tx.subscribe()
    }

    pub async fn status(&self) -> DisplayStatus {
        let mut guard = self.inner.lock().await;
        let expired = self.expire_if_needed_locked(&mut guard);
        let status = self.build_status_locked(&guard);
        drop(guard);
        if expired {
            let _ = self.status_tx.send(status.clone());
        }
        status
    }

    pub async fn check_expiration(&self) {
        let mut guard = self.inner.lock().await;
        if self.expire_if_needed_locked(&mut guard) {
            let status = self.build_status_locked(&guard);
            drop(guard);
            let _ = self.status_tx.send(status);
        }
    }

    /// Register a newly authenticated display WebSocket connection.
    pub async fn register_connection(
        &self,
        device_id: String,
    ) -> (u64, mpsc::UnboundedReceiver<DisplayServerMessage>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut guard = self.inner.lock().await;
        let _ = self.expire_if_needed_locked(&mut guard);

        if let Some(prev) = guard.connection.take() {
            let _ = prev.tx.send(DisplayServerMessage::Blank {
                reason: "session_ended".to_string(),
            });
        }
        if let Some(pending) = guard.pending_ack.take() {
            let _ = pending.tx.send(Err(AckFailure::Superseded));
        }

        let conn_id = guard.next_conn_id;
        guard.next_conn_id += 1;

        let state_msg = self.build_display_state_msg_locked(&guard);
        let _ = tx.send(state_msg);

        guard.connection = Some(DisplayConnection {
            conn_id,
            device_id,
            tx,
        });

        let status = self.build_status_locked(&guard);
        drop(guard);
        let _ = self.status_tx.send(status);
        (conn_id, rx)
    }

    /// Handle a display WebSocket closing (window closed, reload, or network drop).
    /// Immediately fails any in-flight handshake, blanks, and ends the session so
    /// reconnecting starts strictly blank until explicitly enabled again.
    pub async fn unregister_connection(&self, conn_id: u64) {
        let mut guard = self.inner.lock().await;
        let is_current = guard
            .connection
            .as_ref()
            .map(|c| c.conn_id == conn_id)
            .unwrap_or(false);
        if !is_current {
            return;
        }
        guard.connection = None;
        guard.session = None;
        guard.active_card = ActiveCard::Blank;
        if let Some(pending) = guard.pending_ack.take() {
            let _ = pending.tx.send(Err(AckFailure::Disconnected));
        }
        let status = self.build_status_locked(&guard);
        drop(guard);
        let _ = self.status_tx.send(status);
    }

    /// Terminate an active display WebSocket immediately when its device is revoked.
    pub async fn revoke_device(&self, device_id: &str) {
        let mut guard = self.inner.lock().await;
        let matches = guard
            .connection
            .as_ref()
            .map(|c| c.device_id == device_id)
            .unwrap_or(false);
        if !matches {
            return;
        }
        if let Some(conn) = guard.connection.take() {
            let _ = conn.tx.send(DisplayServerMessage::Revoked);
        }
        guard.session = None;
        guard.active_card = ActiveCard::Blank;
        if let Some(pending) = guard.pending_ack.take() {
            let _ = pending.tx.send(Err(AckFailure::Disconnected));
        }
        let status = self.build_status_locked(&guard);
        drop(guard);
        let _ = self.status_tx.send(status);
    }

    /// Mark a harmless test card requested so the user can visually confirm the intended TV.
    pub async fn request_test_card(&self, label: Option<String>) -> TestCardResponse {
        let clean_label = label
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "A".to_string());
        let test_token = Uuid::new_v4().to_string();

        let mut guard = self.inner.lock().await;
        let _ = self.expire_if_needed_locked(&mut guard);
        guard.last_test_token = Some(test_token.clone());
        guard.active_card = ActiveCard::Test;
        let state_msg = self.build_display_state_msg_locked(&guard);
        if let Some(conn) = &guard.connection {
            let _ = conn.tx.send(state_msg);
        }
        let status = self.build_status_locked(&guard);
        drop(guard);
        let _ = self.status_tx.send(status);

        TestCardResponse {
            test_token,
            label: clean_label,
        }
    }

    /// Enable a temporary presentation session (default 15m duration, 2m idle timeout).
    /// Requires explicit `test_card_confirmed == true`.
    pub async fn enable_session(
        &self,
        test_card_confirmed: bool,
        duration_seconds: Option<u64>,
        idle_timeout_seconds: Option<u64>,
    ) -> Result<EnableSessionResponse, &'static str> {
        if !test_card_confirmed {
            return Err("Test card confirmation is required before enabling presentation.");
        }

        let duration = duration_seconds
            .unwrap_or(DEFAULT_SESSION_DURATION_SECONDS)
            .clamp(10, 3600 * 4);
        let idle = idle_timeout_seconds
            .unwrap_or(DEFAULT_IDLE_TIMEOUT_SECONDS)
            .clamp(5, 3600);

        let now = self.clock.now_utc();
        let expires_at = now + Duration::seconds(duration as i64);
        let session_id = Uuid::new_v4().to_string();

        let mut guard = self.inner.lock().await;
        if let Some(pending) = guard.pending_ack.take() {
            let _ = pending.tx.send(Err(AckFailure::Superseded));
        }
        guard.session = Some(PresentationSession {
            session_id: session_id.clone(),
            expires_at,
            idle_timeout_seconds: idle,
        });
        guard.active_card = ActiveCard::Blank;

        let state_msg = self.build_display_state_msg_locked(&guard);
        if let Some(conn) = &guard.connection {
            let _ = conn.tx.send(state_msg);
        }
        let status = self.build_status_locked(&guard);
        drop(guard);
        let _ = self.status_tx.send(status);

        Ok(EnableSessionResponse {
            session_id,
            expires_at,
            idle_timeout_seconds: idle,
        })
    }

    /// End the active presentation session and blank the display immediately.
    pub async fn end_session(&self) {
        let mut guard = self.inner.lock().await;
        guard.session = None;
        guard.active_card = ActiveCard::Blank;
        if let Some(pending) = guard.pending_ack.take() {
            let _ = pending.tx.send(Err(AckFailure::SessionEnded));
        }
        let state_msg = self.build_display_state_msg_locked(&guard);
        if let Some(conn) = &guard.connection {
            let _ = conn.tx.send(DisplayServerMessage::Blank {
                reason: "session_ended".to_string(),
            });
            let _ = conn.tx.send(state_msg);
        }
        let status = self.build_status_locked(&guard);
        drop(guard);
        let _ = self.status_tx.send(status);
    }

    /// Dismiss the currently visible card without ending the presentation session.
    pub async fn dismiss(&self) {
        let mut guard = self.inner.lock().await;
        let _ = self.expire_if_needed_locked(&mut guard);
        guard.active_card = ActiveCard::Blank;
        if let Some(pending) = guard.pending_ack.take() {
            let _ = pending.tx.send(Err(AckFailure::Superseded));
        }
        let state_msg = self.build_display_state_msg_locked(&guard);
        if let Some(conn) = &guard.connection {
            let _ = conn.tx.send(DisplayServerMessage::Blank {
                reason: "dismissed".to_string(),
            });
            let _ = conn.tx.send(state_msg);
        }
        let status = self.build_status_locked(&guard);
        drop(guard);
        let _ = self.status_tx.send(status);
    }

    /// Send the approved groceries list to the active presentation window and wait
    /// up to `ack_timeout_ms` (default 3000ms) for a matching `render_ack`.
    pub async fn show_groceries(
        &self,
        revision: u64,
        items: &[GroceryItem],
    ) -> ShowGroceriesOutcome {
        let approved_items: Vec<ApprovedDisplayGroceryItem> =
            items.iter().map(ApprovedDisplayGroceryItem::from).collect();

        let (command_id, ack_rx, timeout_dur) = {
            let mut guard = self.inner.lock().await;
            let expired = self.expire_if_needed_locked(&mut guard);
            if expired {
                let status = self.build_status_locked(&guard);
                let _ = self.status_tx.send(status);
            }

            let (Some(session), Some(conn)) = (guard.session.clone(), guard.connection.as_ref())
            else {
                return ShowGroceriesOutcome::Unavailable;
            };

            let command_id = Uuid::new_v4().to_string();
            let timeout_dur = std::time::Duration::from_millis(self.ack_timeout_ms);
            let deadline = Instant::now() + timeout_dur;
            let (tx, rx) = oneshot::channel();

            let msg = DisplayServerMessage::ShowGroceries {
                command_id: command_id.clone(),
                presentation_session_id: session.session_id.clone(),
                revision,
                deadline_ms: self.ack_timeout_ms,
                idle_timeout_seconds: session.idle_timeout_seconds,
                items: approved_items,
            };

            if conn.tx.send(msg).is_err() {
                guard.connection = None;
                guard.session = None;
                guard.active_card = ActiveCard::Blank;
                let status = self.build_status_locked(&guard);
                drop(guard);
                let _ = self.status_tx.send(status);
                return ShowGroceriesOutcome::Unavailable;
            }

            if let Some(prev) = guard.pending_ack.replace(PendingAck {
                command_id: command_id.clone(),
                presentation_session_id: session.session_id,
                revision,
                deadline,
                tx,
            }) {
                let _ = prev.tx.send(Err(AckFailure::Superseded));
            }

            (command_id, rx, timeout_dur)
        };

        match tokio::time::timeout(timeout_dur, ack_rx).await {
            Ok(Ok(Ok(()))) => ShowGroceriesOutcome::Confirmed,
            Ok(Ok(Err(_))) | Ok(Err(_)) => ShowGroceriesOutcome::Unconfirmed,
            Err(_elapsed) => {
                let mut guard = self.inner.lock().await;
                let still_matching = guard
                    .pending_ack
                    .as_ref()
                    .map(|p| p.command_id == command_id)
                    .unwrap_or(false);
                if still_matching {
                    guard.pending_ack = None;
                    guard.active_card = ActiveCard::Blank;
                    if let Some(conn) = &guard.connection {
                        let _ = conn.tx.send(DisplayServerMessage::Blank {
                            reason: "unconfirmed".to_string(),
                        });
                    }
                    let status = self.build_status_locked(&guard);
                    drop(guard);
                    let _ = self.status_tx.send(status);
                }
                ShowGroceriesOutcome::Unconfirmed
            }
        }
    }

    /// Process a message received from the Mac presentation window over `/ws`.
    pub async fn handle_client_message(&self, conn_id: u64, msg: DisplayClientMessage) {
        match msg {
            DisplayClientMessage::Ping => {
                let guard = self.inner.lock().await;
                if let Some(conn) = &guard.connection {
                    if conn.conn_id == conn_id {
                        let _ = conn.tx.send(DisplayServerMessage::Pong);
                    }
                }
            }
            DisplayClientMessage::ClientBlanked { reason } => {
                let mut guard = self.inner.lock().await;
                let is_current = guard
                    .connection
                    .as_ref()
                    .map(|c| c.conn_id == conn_id)
                    .unwrap_or(false);
                if !is_current {
                    return;
                }
                guard.active_card = ActiveCard::Blank;
                if reason == "session_expired" {
                    guard.session = None;
                }
                let status = self.build_status_locked(&guard);
                drop(guard);
                let _ = self.status_tx.send(status);
            }
            DisplayClientMessage::RenderAck {
                command_id,
                presentation_session_id,
                revision: _,
            } => {
                let mut guard = self.inner.lock().await;
                let expired = self.expire_if_needed_locked(&mut guard);
                if expired {
                    let status = self.build_status_locked(&guard);
                    drop(guard);
                    let _ = self.status_tx.send(status);
                    return;
                }

                let is_current = guard
                    .connection
                    .as_ref()
                    .map(|c| c.conn_id == conn_id)
                    .unwrap_or(false);
                if !is_current {
                    return;
                }

                let active_session_matches = guard
                    .session
                    .as_ref()
                    .map(|s| s.session_id == presentation_session_id)
                    .unwrap_or(false);
                if !active_session_matches {
                    tracing::warn!("rejected render_ack with mismatched presentation_session_id");
                    return;
                }

                let now_inst = Instant::now();
                let pending_matches = guard
                    .pending_ack
                    .as_ref()
                    .map(|p| {
                        p.command_id == command_id
                            && p.presentation_session_id == presentation_session_id
                            && now_inst <= p.deadline
                    })
                    .unwrap_or(false);

                if !pending_matches {
                    tracing::warn!("rejected stale or mismatched render_ack");
                    return;
                }

                if let Some(pending) = guard.pending_ack.take() {
                    guard.active_card = ActiveCard::Groceries;
                    guard.card_revision = pending.revision;
                    if let Some(conn) = &guard.connection {
                        let _ = conn.tx.send(DisplayServerMessage::AckConfirmed {
                            command_id: pending.command_id,
                            presentation_session_id: pending.presentation_session_id,
                        });
                    }
                    let status = self.build_status_locked(&guard);
                    let _ = pending.tx.send(Ok(()));
                    drop(guard);
                    let _ = self.status_tx.send(status);
                }
            }
        }
    }

    /// Push live grocery updates to the presentation window when the groceries card is visible.
    pub async fn on_groceries_committed(&self, revision: u64, items: &[GroceryItem]) {
        let mut guard = self.inner.lock().await;
        let expired = self.expire_if_needed_locked(&mut guard);
        if expired {
            let status = self.build_status_locked(&guard);
            drop(guard);
            let _ = self.status_tx.send(status);
            return;
        }

        if guard.active_card != ActiveCard::Groceries {
            return;
        }

        let Some(session) = guard.session.clone() else {
            return;
        };
        let Some(conn_tx) = guard.connection.as_ref().map(|c| c.tx.clone()) else {
            return;
        };

        let approved_items: Vec<ApprovedDisplayGroceryItem> =
            items.iter().map(ApprovedDisplayGroceryItem::from).collect();

        guard.card_revision = revision;
        let _ = conn_tx.send(DisplayServerMessage::UpdateGroceries {
            presentation_session_id: session.session_id,
            revision,
            items: approved_items,
        });

        let status = self.build_status_locked(&guard);
        drop(guard);
        let _ = self.status_tx.send(status);
    }

    fn expire_if_needed_locked(&self, guard: &mut DisplayInner) -> bool {
        let now = self.clock.now_utc();
        let is_expired = guard
            .session
            .as_ref()
            .map(|s| s.expires_at <= now)
            .unwrap_or(false);
        if !is_expired {
            return false;
        }
        guard.session = None;
        guard.active_card = ActiveCard::Blank;
        if let Some(pending) = guard.pending_ack.take() {
            let _ = pending.tx.send(Err(AckFailure::SessionEnded));
        }
        if let Some(conn) = &guard.connection {
            let _ = conn.tx.send(DisplayServerMessage::Blank {
                reason: "session_expired".to_string(),
            });
            let _ = conn.tx.send(self.build_display_state_msg_locked(guard));
        }
        true
    }

    fn build_display_state_msg_locked(&self, guard: &DisplayInner) -> DisplayServerMessage {
        match &guard.session {
            Some(s) => DisplayServerMessage::DisplayState {
                session_id: Some(s.session_id.clone()),
                session_expires_at: Some(s.expires_at),
                idle_timeout_seconds: s.idle_timeout_seconds,
                card: guard.active_card.as_str().to_string(),
            },
            None => DisplayServerMessage::DisplayState {
                session_id: None,
                session_expires_at: None,
                idle_timeout_seconds: DEFAULT_IDLE_TIMEOUT_SECONDS,
                card: guard.active_card.as_str().to_string(),
            },
        }
    }

    fn build_status_locked(&self, guard: &DisplayInner) -> DisplayStatus {
        let ready = guard.connection.is_some() && guard.session.is_some();
        DisplayStatus {
            status: if ready {
                "ready".to_string()
            } else {
                "unavailable".to_string()
            },
            label: if ready {
                "Mac window ready".to_string()
            } else {
                "Set up AirPlay".to_string()
            },
            session_id: guard.session.as_ref().map(|s| s.session_id.clone()),
            session_expires_at: guard.session.as_ref().map(|s| s.expires_at),
            active_card: guard.active_card.as_str().to_string(),
            card_revision: guard.card_revision,
        }
    }
}

/// Detect whether a user request names a specific room or TV receiver.
/// Until physical TV routing is verifiable, requests naming a room prompt manual route selection.
pub fn detect_room_reference(text: &str) -> Option<&'static str> {
    let lower = text.to_lowercase();
    const ROOM_PATTERNS: &[(&str, &str)] = &[
        ("living room", "living room"),
        ("family room", "family room"),
        ("kitchen", "kitchen"),
        ("bedroom", "bedroom"),
        ("den", "den"),
        ("office", "office"),
        ("tv a", "TV A"),
        ("tv b", "TV B"),
        ("apple tv", "Apple TV"),
    ];
    for (needle, label) in ROOM_PATTERNS {
        if lower.contains(needle) {
            return Some(label);
        }
    }
    None
}

/// Build a clear manual AirPlay route prompt when a specific room is requested.
pub fn manual_route_prompt(room: &str) -> String {
    format!(
        "Automatic room routing isn't available yet. Please select {room} in macOS Screen Mirroring, confirm the test card on the Mac display, and enable a presentation session."
    )
}
