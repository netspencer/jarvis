use crate::store::{
    bump_revision_tx, check_existing_direct_receipt_tx, check_existing_turn_receipt_tx, format_utc,
    insert_receipt_tx, map_tokio_rusqlite_store_error, parse_utc, read_revision_tx,
    OperationReceipt, ReceiptContext, Store, StoreError, UndoAction, UndoToken,
};
use chrono::{DateTime, Utc};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GroceryItem {
    pub id: String,
    pub name: String,
    pub quantity: Option<String>,
    pub checked: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct GroceryListState {
    pub revision: u64,
    pub items: Vec<GroceryItem>,
}

#[derive(Debug, Clone)]
pub struct GroceryMutationOutcome {
    pub receipt: OperationReceipt,
    pub mutated: bool,
    pub revision: u64,
    pub items: Vec<GroceryItem>,
}

pub fn normalize_item_name(name: &str) -> String {
    name.trim().to_lowercase()
}

pub async fn list_groceries(store: &Store) -> Result<GroceryListState, StoreError> {
    store
        .conn()
        .call(|c| {
            let tx = c.transaction()?;
            let revision =
                read_revision_tx(&tx).map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
            let items =
                read_groceries_tx(&tx).map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
            Ok(GroceryListState { revision, items })
        })
        .await
        .map_err(map_tokio_rusqlite_store_error)
}

pub async fn add_grocery(
    store: &Store,
    caller_device_id: &str,
    ctx: ReceiptContext,
    payload_hash: &str,
    name: &str,
    quantity: Option<String>,
) -> Result<GroceryMutationOutcome, StoreError> {
    let trimmed_name = name.trim().to_string();
    if trimmed_name.is_empty() {
        return Err(StoreError::Validation(
            "grocery item name must not be empty".to_string(),
        ));
    }
    let normalized = normalize_item_name(&trimmed_name);
    let clean_qty = quantity.and_then(|q| {
        let t = q.trim();
        if t.is_empty() {
            None
        } else {
            Some(t.to_string())
        }
    });

    let caller = caller_device_id.to_string();
    let hash = payload_hash.to_string();
    let now = store.clock().now_utc();
    let now_str = format_utc(now);

    store
        .conn()
        .call(move |c| {
            let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

            if let Some(existing_receipt) =
                check_existing_receipt_for_ctx_tx(&tx, &caller, &ctx, &hash)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?
            {
                let revision = read_revision_tx(&tx)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                let items = read_groceries_tx(&tx)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                tx.commit()?;
                return Ok(GroceryMutationOutcome {
                    receipt: existing_receipt,
                    mutated: false,
                    revision,
                    items,
                });
            }

            let request_id = request_id_for_ctx(&ctx);
            let receipt_id = Uuid::new_v4().to_string();

            // Check for an already-open item with the same trimmed, case-insensitive name.
            let existing_open: Option<GroceryItem> = tx
                .query_row(
                    "SELECT id, name, quantity, checked, created_at, updated_at
                     FROM groceries
                     WHERE deleted = 0 AND checked = 0 AND normalized_name = ?1
                     ORDER BY created_at ASC
                     LIMIT 1",
                    [&normalized],
                    row_to_grocery_item,
                )
                .optional()?
                .transpose()
                .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;

            if let Some(existing_item) = existing_open {
                let revision = read_revision_tx(&tx)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                let receipt = OperationReceipt {
                    receipt_id,
                    request_id,
                    operation: "groceries.add".to_string(),
                    status: "already_on_list".to_string(),
                    message: format!("{} is already on the list.", existing_item.name),
                    revision,
                    item: Some(existing_item),
                    reminder: None,
                    undo_token: None,
                };
                insert_receipt_tx(&tx, &caller, &ctx, &hash, &receipt, &now_str)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                let items = read_groceries_tx(&tx)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                tx.commit()?;
                return Ok(GroceryMutationOutcome {
                    receipt,
                    mutated: false,
                    revision,
                    items,
                });
            }

            let item_id = Uuid::new_v4().to_string();
            tx.execute(
                "INSERT INTO groceries (
                    id, name, normalized_name, quantity, checked, deleted, last_receipt_id, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, 0, 0, ?5, ?6, ?7)",
                rusqlite::params![
                    &item_id,
                    &trimmed_name,
                    &normalized,
                    &clean_qty,
                    &receipt_id,
                    &now_str,
                    &now_str,
                ],
            )?;

            let new_revision =
                bump_revision_tx(&tx).map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;

            let created_item = GroceryItem {
                id: item_id.clone(),
                name: trimmed_name.clone(),
                quantity: clean_qty.clone(),
                checked: false,
                created_at: now,
                updated_at: now,
            };

            let message = match &clean_qty {
                Some(q) => format!("Added {trimmed_name} ({q}) to groceries."),
                None => format!("Added {trimmed_name} to groceries."),
            };

            let receipt = OperationReceipt {
                receipt_id: receipt_id.clone(),
                request_id,
                operation: "groceries.add".to_string(),
                status: "ok".to_string(),
                message,
                revision: new_revision,
                item: Some(created_item),
                reminder: None,
                undo_token: Some(UndoToken {
                    receipt_id,
                    item_id,
                    expected_updated_at: now,
                    action: UndoAction::RemoveAdded,
                    previous_checked: None,
                }),
            };

            insert_receipt_tx(&tx, &caller, &ctx, &hash, &receipt, &now_str)
                .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;

            let items =
                read_groceries_tx(&tx).map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
            tx.commit()?;

            Ok(GroceryMutationOutcome {
                receipt,
                mutated: true,
                revision: new_revision,
                items,
            })
        })
        .await
        .map_err(map_tokio_rusqlite_store_error)
}

pub async fn set_grocery_checked(
    store: &Store,
    caller_device_id: &str,
    ctx: ReceiptContext,
    payload_hash: &str,
    item_id: &str,
    checked: bool,
) -> Result<GroceryMutationOutcome, StoreError> {
    let target_id = item_id.trim().to_string();
    if target_id.is_empty() {
        return Err(StoreError::Validation(
            "grocery item id must not be empty".to_string(),
        ));
    }

    let caller = caller_device_id.to_string();
    let hash = payload_hash.to_string();
    let now = store.clock().now_utc();
    let now_str = format_utc(now);

    store
        .conn()
        .call(move |c| {
            let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

            if let Some(existing_receipt) =
                check_existing_receipt_for_ctx_tx(&tx, &caller, &ctx, &hash)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?
            {
                let revision =
                    read_revision_tx(&tx).map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                let items = read_groceries_tx(&tx)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                tx.commit()?;
                return Ok(GroceryMutationOutcome {
                    receipt: existing_receipt,
                    mutated: false,
                    revision,
                    items,
                });
            }

            let existing: Option<GroceryItem> = tx
                .query_row(
                    "SELECT id, name, quantity, checked, created_at, updated_at
                     FROM groceries
                     WHERE id = ?1 AND deleted = 0",
                    [&target_id],
                    row_to_grocery_item,
                )
                .optional()?
                .transpose()
                .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;

            let Some(item) = existing else {
                return Err(tokio_rusqlite::Error::Other(Box::new(
                    StoreError::NotFound(format!("grocery item not found: {target_id}")),
                )));
            };

            let request_id = request_id_for_ctx(&ctx);
            let receipt_id = Uuid::new_v4().to_string();

            if item.checked == checked {
                let revision =
                    read_revision_tx(&tx).map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                let message = if checked {
                    format!("{} is already checked off.", item.name)
                } else {
                    format!("{} is already on the list.", item.name)
                };
                let receipt = OperationReceipt {
                    receipt_id,
                    request_id,
                    operation: "groceries.set_checked".to_string(),
                    status: "ok".to_string(),
                    message,
                    revision,
                    item: Some(item),
                    reminder: None,
                    undo_token: None,
                };
                insert_receipt_tx(&tx, &caller, &ctx, &hash, &receipt, &now_str)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                let items = read_groceries_tx(&tx)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                tx.commit()?;
                return Ok(GroceryMutationOutcome {
                    receipt,
                    mutated: false,
                    revision,
                    items,
                });
            }

            let previous_checked = item.checked;
            let checked_int: i64 = if checked { 1 } else { 0 };
            tx.execute(
                "UPDATE groceries
                 SET checked = ?1, updated_at = ?2, last_receipt_id = ?3
                 WHERE id = ?4 AND deleted = 0",
                rusqlite::params![checked_int, &now_str, &receipt_id, &target_id],
            )?;

            let new_revision =
                bump_revision_tx(&tx).map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;

            let updated_item = GroceryItem {
                id: item.id.clone(),
                name: item.name.clone(),
                quantity: item.quantity.clone(),
                checked,
                created_at: item.created_at,
                updated_at: now,
            };

            let message = if checked {
                format!("Checked off {}.", updated_item.name)
            } else {
                format!("Restored {} to groceries.", updated_item.name)
            };

            let receipt = OperationReceipt {
                receipt_id: receipt_id.clone(),
                request_id,
                operation: "groceries.set_checked".to_string(),
                status: "ok".to_string(),
                message,
                revision: new_revision,
                item: Some(updated_item),
                reminder: None,
                undo_token: Some(UndoToken {
                    receipt_id,
                    item_id: target_id,
                    expected_updated_at: now,
                    action: UndoAction::RestoreChecked,
                    previous_checked: Some(previous_checked),
                }),
            };

            insert_receipt_tx(&tx, &caller, &ctx, &hash, &receipt, &now_str)
                .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;

            let items =
                read_groceries_tx(&tx).map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
            tx.commit()?;

            Ok(GroceryMutationOutcome {
                receipt,
                mutated: true,
                revision: new_revision,
                items,
            })
        })
        .await
        .map_err(map_tokio_rusqlite_store_error)
}

pub async fn undo_grocery(
    store: &Store,
    caller_device_id: &str,
    ctx: ReceiptContext,
    payload_hash: &str,
    target_receipt_id: &str,
    item_id: &str,
    expected_updated_at: DateTime<Utc>,
) -> Result<GroceryMutationOutcome, StoreError> {
    let target_receipt = target_receipt_id.trim().to_string();
    let target_item = item_id.trim().to_string();
    if target_receipt.is_empty() || target_item.is_empty() {
        return Err(StoreError::Validation(
            "receipt_id and item_id are required for undo".to_string(),
        ));
    }

    let caller = caller_device_id.to_string();
    let hash = payload_hash.to_string();
    let now = store.clock().now_utc();
    let now_str = format_utc(now);

    store
        .conn()
        .call(move |c| {
            let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

            if let Some(existing_receipt) =
                check_existing_receipt_for_ctx_tx(&tx, &caller, &ctx, &hash)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?
            {
                let revision = read_revision_tx(&tx)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                let items = read_groceries_tx(&tx)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                tx.commit()?;
                return Ok(GroceryMutationOutcome {
                    receipt: existing_receipt,
                    mutated: false,
                    revision,
                    items,
                });
            }

            let request_id = request_id_for_ctx(&ctx);
            let new_receipt_id = Uuid::new_v4().to_string();

            // Load original receipt and verify its undo token matches the requested item.
            let orig_json: Option<String> = tx
                .query_row(
                    "SELECT receipt_json FROM operation_receipts WHERE receipt_id = ?1",
                    [&target_receipt],
                    |r| r.get(0),
                )
                .optional()?;

            let orig_undo: Option<UndoToken> = orig_json
                .and_then(|raw| serde_json::from_str::<OperationReceipt>(&raw).ok())
                .and_then(|rec| rec.undo_token);

            // Load current state of item (including deleted flag and last_receipt_id).
            #[allow(clippy::type_complexity)]
            let row: Option<(
                String,
                String,
                Option<String>,
                i64,
                i64,
                Option<String>,
                String,
                String,
            )> = tx
                .query_row(
                    "SELECT id, name, quantity, checked, deleted, last_receipt_id, created_at, updated_at
                     FROM groceries
                     WHERE id = ?1",
                    [&target_item],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                        ))
                    },
                )
                .optional()?;

            let conflict = |tx: &rusqlite::Transaction<'_>,
                            current_item: Option<GroceryItem>,
                            reason: &str|
             -> Result<GroceryMutationOutcome, tokio_rusqlite::Error> {
                let revision = read_revision_tx(tx)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                let receipt = OperationReceipt {
                    receipt_id: new_receipt_id.clone(),
                    request_id: request_id.clone(),
                    operation: "groceries.undo".to_string(),
                    status: "conflict".to_string(),
                    message: reason.to_string(),
                    revision,
                    item: current_item,
                    reminder: None,
                    undo_token: None,
                };
                insert_receipt_tx(tx, &caller, &ctx, &hash, &receipt, &now_str)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                let items = read_groceries_tx(tx)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                Ok(GroceryMutationOutcome {
                    receipt,
                    mutated: false,
                    revision,
                    items,
                })
            };

            let Some(undo_token) = orig_undo else {
                let outcome = conflict(&tx, None, "Nothing to undo for that receipt.")?;
                tx.commit()?;
                return Ok(outcome);
            };

            if undo_token.item_id != target_item {
                let outcome = conflict(
                    &tx,
                    None,
                    "Undo token does not match the specified grocery item.",
                )?;
                tx.commit()?;
                return Ok(outcome);
            }

            let Some((id, name, quantity, checked_i, deleted_i, last_receipt_id, created_s, updated_s)) =
                row
            else {
                let outcome = conflict(
                    &tx,
                    None,
                    "Cannot undo because the item no longer exists.",
                )?;
                tx.commit()?;
                return Ok(outcome);
            };

            let created_at =
                parse_utc(&created_s).map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
            let updated_at =
                parse_utc(&updated_s).map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
            let current_item = if deleted_i == 0 {
                Some(GroceryItem {
                    id: id.clone(),
                    name: name.clone(),
                    quantity: quantity.clone(),
                    checked: checked_i != 0,
                    created_at,
                    updated_at,
                })
            } else {
                None
            };

            // Reject if deleted, updated_at changed, or an intervening receipt modified this item.
            if deleted_i != 0
                || updated_at != expected_updated_at
                || updated_at != undo_token.expected_updated_at
                || last_receipt_id.as_deref() != Some(target_receipt.as_str())
            {
                let outcome = conflict(
                    &tx,
                    current_item,
                    "Cannot undo because the item was modified by another edit.",
                )?;
                tx.commit()?;
                return Ok(outcome);
            }

            let (message, result_item) = match undo_token.action {
                UndoAction::RemoveAdded => {
                    tx.execute(
                        "UPDATE groceries
                         SET deleted = 1, updated_at = ?1, last_receipt_id = ?2
                         WHERE id = ?3",
                        rusqlite::params![&now_str, &new_receipt_id, &id],
                    )?;
                    (format!("Undid adding {name}."), None)
                }
                UndoAction::RestoreChecked => {
                    let prev_checked = undo_token.previous_checked.unwrap_or(false);
                    let checked_val: i64 = if prev_checked { 1 } else { 0 };
                    tx.execute(
                        "UPDATE groceries
                         SET checked = ?1, updated_at = ?2, last_receipt_id = ?3
                         WHERE id = ?4",
                        rusqlite::params![checked_val, &now_str, &new_receipt_id, &id],
                    )?;
                    let restored = GroceryItem {
                        id: id.clone(),
                        name: name.clone(),
                        quantity: quantity.clone(),
                        checked: prev_checked,
                        created_at,
                        updated_at: now,
                    };
                    let msg = if prev_checked {
                        format!("Undid restoring {name}; marked checked again.")
                    } else {
                        format!("Undid checking off {name}.")
                    };
                    (msg, Some(restored))
                }
            };

            let new_revision =
                bump_revision_tx(&tx).map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;

            let receipt = OperationReceipt {
                receipt_id: new_receipt_id,
                request_id,
                operation: "groceries.undo".to_string(),
                status: "ok".to_string(),
                message,
                revision: new_revision,
                item: result_item,
                reminder: None,
                undo_token: None,
            };

            insert_receipt_tx(&tx, &caller, &ctx, &hash, &receipt, &now_str)
                .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;

            let items =
                read_groceries_tx(&tx).map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
            tx.commit()?;

            Ok(GroceryMutationOutcome {
                receipt,
                mutated: true,
                revision: new_revision,
                items,
            })
        })
        .await
        .map_err(map_tokio_rusqlite_store_error)
}

/// Seed sample grocery items in dev profile if the table is completely empty.
pub async fn seed_sample_if_empty(store: &Store) -> Result<(), StoreError> {
    let now_str = format_utc(store.clock().now_utc());
    store
        .conn()
        .call(move |c| {
            let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let count: i64 = tx.query_row("SELECT COUNT(*) FROM groceries", [], |r| r.get(0))?;
            if count == 0 {
                let samples = [
                    ("Milk", Some("1 gallon")),
                    ("Eggs", Some("1 dozen")),
                    ("Sourdough bread", None),
                ];
                for (name, qty) in samples {
                    let id = Uuid::new_v4().to_string();
                    let norm = normalize_item_name(name);
                    tx.execute(
                        "INSERT INTO groceries (
                            id, name, normalized_name, quantity, checked, deleted, last_receipt_id, created_at, updated_at
                         ) VALUES (?1, ?2, ?3, ?4, 0, 0, NULL, ?5, ?6)",
                        rusqlite::params![&id, name, &norm, qty, &now_str, &now_str],
                    )?;
                }
                bump_revision_tx(&tx).map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
        .map_err(map_tokio_rusqlite_store_error)
}

fn read_groceries_tx(tx: &rusqlite::Transaction<'_>) -> Result<Vec<GroceryItem>, StoreError> {
    let mut stmt = tx.prepare(
        "SELECT id, name, quantity, checked, created_at, updated_at
         FROM groceries
         WHERE deleted = 0
         ORDER BY checked ASC, created_at ASC, rowid ASC",
    )?;
    let rows = stmt.query_map([], row_to_grocery_item)?;
    let mut items = Vec::new();
    for r in rows {
        let item = r??;
        items.push(item);
    }
    Ok(items)
}

fn row_to_grocery_item(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<GroceryItem, StoreError>> {
    let id: String = row.get(0)?;
    let name: String = row.get(1)?;
    let quantity: Option<String> = row.get(2)?;
    let checked_i: i64 = row.get(3)?;
    let created_s: String = row.get(4)?;
    let updated_s: String = row.get(5)?;

    let parsed = (|| -> Result<GroceryItem, StoreError> {
        Ok(GroceryItem {
            id,
            name,
            quantity,
            checked: checked_i != 0,
            created_at: parse_utc(&created_s)?,
            updated_at: parse_utc(&updated_s)?,
        })
    })();
    Ok(parsed)
}

fn check_existing_receipt_for_ctx_tx(
    tx: &rusqlite::Transaction<'_>,
    caller_device_id: &str,
    ctx: &ReceiptContext,
    payload_hash: &str,
) -> Result<Option<OperationReceipt>, StoreError> {
    match ctx {
        ReceiptContext::Direct { request_id } => {
            check_existing_direct_receipt_tx(tx, caller_device_id, request_id, payload_hash)
        }
        ReceiptContext::TurnStep {
            turn_id,
            step_index,
            normalized_action_key,
        } => check_existing_turn_receipt_tx(
            tx,
            caller_device_id,
            turn_id,
            *step_index,
            normalized_action_key.as_deref(),
            payload_hash,
        ),
    }
}

fn request_id_for_ctx(ctx: &ReceiptContext) -> String {
    match ctx {
        ReceiptContext::Direct { request_id } => request_id.clone(),
        ReceiptContext::TurnStep {
            turn_id,
            step_index,
            ..
        } => format!("{turn_id}:{step_index}"),
    }
}
