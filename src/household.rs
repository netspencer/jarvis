//! Household operations shared by controllers and agent tools.
use crate::display::{manual_route_prompt, DisplayHub, DisplayStatus, ShowGroceriesOutcome};
use crate::groceries::{self, GroceryItem, GroceryMutationOutcome};
use crate::home::{HomeClient, HomeError};
use crate::reminders::ReminderMutationOutcome;
use crate::store::{OperationReceipt, ReceiptContext, ReminderItem, Store, StoreError};
use std::sync::Arc;
use tokio::sync::broadcast;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub enum ControllerEvent {
    GroceriesUpdated {
        revision: u64,
        groceries: Vec<GroceryItem>,
    },
    RemindersUpdated {
        reminders: Vec<ReminderItem>,
    },
    DisplayStatus(DisplayStatus),
    DeviceRevoked(String),
}

#[derive(Debug)]
pub struct ControllerHub {
    tx: broadcast::Sender<ControllerEvent>,
}

impl ControllerHub {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(128);
        Self { tx }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ControllerEvent> {
        self.tx.subscribe()
    }

    pub fn broadcast_groceries(&self, revision: u64, groceries: Vec<GroceryItem>) {
        let _ = self.tx.send(ControllerEvent::GroceriesUpdated {
            revision,
            groceries,
        });
    }

    pub fn broadcast_reminders(&self, reminders: Vec<ReminderItem>) {
        let _ = self
            .tx
            .send(ControllerEvent::RemindersUpdated { reminders });
    }

    pub fn broadcast_display_status(&self, status: DisplayStatus) {
        let _ = self.tx.send(ControllerEvent::DisplayStatus(status));
    }

    pub fn notify_device_revoked(&self, device_id: String) {
        let _ = self.tx.send(ControllerEvent::DeviceRevoked(device_id));
    }
}

impl Default for ControllerHub {
    fn default() -> Self {
        Self::new()
    }
}

/// Shared runtime dependencies supplied exclusively by Rust (never from model arguments).
#[derive(Clone)]
pub struct Household {
    pub store: Store,
    pub display: Arc<DisplayHub>,
    pub controller_hub: Arc<ControllerHub>,
    pub vacuum: Option<Arc<dyn crate::vacuum::Vacuum>>,
    pub home_client: Option<Arc<dyn HomeClient>>,
    pub timezone: String,
}

impl std::fmt::Debug for Household {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Household")
            .field("home_enabled", &self.home_client.is_some())
            .field("timezone", &self.timezone)
            .finish()
    }
}

impl Household {
    pub fn vacuum_control_enabled(&self) -> bool {
        self.vacuum.as_ref().is_some_and(|v| v.can_command())
    }

    pub async fn publish_groceries(&self, outcome: &GroceryMutationOutcome) {
        if outcome.mutated {
            self.controller_hub
                .broadcast_groceries(outcome.revision, outcome.items.clone());
            self.display
                .on_groceries_committed(outcome.revision, &outcome.items)
                .await;
        }
    }

    pub fn publish_reminders(&self, outcome: &ReminderMutationOutcome) {
        if outcome.mutated {
            self.controller_hub
                .broadcast_reminders(outcome.reminders.clone());
        }
    }
}

/// Shared Rust handler for `display.show_groceries` (used by both `/api/commands` and agent tools).
pub async fn execute_display_show_groceries(
    runtime: &Household,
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
    runtime: &Household,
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
    runtime: &Household,
    caller_device_id: &str,
    ctx: ReceiptContext,
    payload_hash: &str,
    scene_name: &str,
) -> Result<OperationReceipt, StoreError> {
    dispatch_once(
        runtime,
        caller_device_id,
        ctx,
        payload_hash,
        "home.activate_scene",
        async {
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

            (status, message)
        },
    )
    .await
}

pub async fn execute_vacuum(
    runtime: &Household,
    caller: &str,
    ctx: ReceiptContext,
    hash: &str,
    action: crate::vacuum::Action,
) -> Result<OperationReceipt, StoreError> {
    use crate::vacuum::Outcome;
    dispatch_once(runtime, caller, ctx, hash, "vacuum.command", async {
        let Some(vacuum) = &runtime.vacuum else {
            return ("disabled".into(), "No vacuum configured.".into());
        };
        if !vacuum.can_command() {
            return (
                "disabled".into(),
                "This vacuum connection is read-only.".into(),
            );
        }
        let name = action.name();
        match vacuum.command(action).await {
            Outcome::Accepted => (
                "accepted_unconfirmed_state".into(),
                format!("Vacuum {name} request accepted. Robot state is unconfirmed."),
            ),
            Outcome::Rejected => ("error".into(), format!("Vacuum {name} request rejected.")),
            Outcome::Uncertain => (
                "uncertain".into(),
                format!("Vacuum {name} outcome unknown. Check the robot before trying again."),
            ),
        }
    })
    .await
}

pub async fn execute_room_clean(
    runtime: &Household,
    caller: &str,
    ctx: ReceiptContext,
    hash: &str,
    selection: crate::vacuum::CleanRoom,
) -> Result<OperationReceipt, StoreError> {
    use crate::vacuum::RoomResult;
    dispatch_once(runtime, caller, ctx, hash, "vacuum.clean_room", async {
        let result = match &runtime.vacuum {
            Some(v) => v.clean_room(&selection).await,
            None => RoomResult::Disabled,
        };
        let (status, message) = match result {
            RoomResult::Accepted => (
                "accepted_unconfirmed_state",
                "Room cleaning accepted. Check the robot for progress.",
            ),
            RoomResult::Busy => (
                "error",
                "The vacuum is busy or unavailable. No new job was sent.",
            ),
            RoomResult::Stale => (
                "error",
                "The room or map changed. Refresh the map before cleaning.",
            ),
            RoomResult::Disabled => ("disabled", "Room control is unavailable."),
            RoomResult::Uncertain => (
                "uncertain",
                "No confirmation from the vacuum. Check it before trying again.",
            ),
        };
        (status.into(), message.into())
    })
    .await
}

async fn dispatch_once(
    runtime: &Household,
    caller_device_id: &str,
    ctx: ReceiptContext,
    payload_hash: &str,
    operation: &str,
    send: impl std::future::Future<Output = (String, String)>,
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
    let mut receipt = runtime
        .store
        .record_context_receipt(
            caller_device_id,
            ctx,
            payload_hash,
            OperationReceipt {
                receipt_id: claim_id.clone(),
                request_id,
                operation: operation.to_string(),
                status: "uncertain".to_string(),
                message:
                    "Request in progress or interrupted. Check the device before trying again."
                        .to_string(),
                revision,
                item: None,
                reminder: None,
                undo_token: None,
            },
        )
        .await?;
    if receipt.receipt_id != claim_id {
        return Ok(receipt);
    }

    let (status, message) = send.await;
    receipt.status = status;
    receipt.message = message;
    runtime.store.finish_external_command(receipt).await
}
