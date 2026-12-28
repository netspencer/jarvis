use crate::clock::Clock;
use crate::groceries::GroceryItem;
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;
use tokio_rusqlite::Connection;

const MIGRATION_001_CORE: &str = include_str!("../migrations/001_core.sql");
const MIGRATION_002_REMINDERS: &str = include_str!("../migrations/002_reminders.sql");

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("idempotency conflict: request_id already used with a different payload")]
    IdempotencyConflict,

    #[error("not found: {0}")]
    NotFound(String),

    #[error("validation error: {0}")]
    Validation(String),

    #[error("database error: {0}")]
    Db(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

impl From<rusqlite::Error> for StoreError {
    fn from(err: rusqlite::Error) -> Self {
        StoreError::Db(err.to_string())
    }
}

impl From<tokio_rusqlite::Error> for StoreError {
    fn from(err: tokio_rusqlite::Error) -> Self {
        match err {
            tokio_rusqlite::Error::ConnectionClosed => {
                StoreError::Db("database connection closed".to_string())
            }
            tokio_rusqlite::Error::Close((_, e)) => StoreError::Db(e.to_string()),
            tokio_rusqlite::Error::Rusqlite(e) => StoreError::Db(e.to_string()),
            tokio_rusqlite::Error::Other(e) => StoreError::Db(e.to_string()),
            other => StoreError::Db(other.to_string()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReminderItem {
    pub id: String,
    pub title: String,
    pub due_at_utc: DateTime<Utc>,
    pub timezone: String,
    pub due_local_display: String,
    pub state: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UndoAction {
    RemoveAdded,
    RestoreChecked,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UndoToken {
    pub receipt_id: String,
    pub item_id: String,
    pub expected_updated_at: DateTime<Utc>,
    pub action: UndoAction,
    pub previous_checked: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OperationReceipt {
    pub receipt_id: String,
    pub request_id: String,
    pub operation: String,
    pub status: String,
    pub message: String,
    pub revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item: Option<GroceryItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reminder: Option<ReminderItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub undo_token: Option<UndoToken>,
}

/// Identifies how a receipt was initiated so both direct `/api/commands`
/// and agent `/api/turns` steps share the same durable receipt table.
#[derive(Debug, Clone)]
pub enum ReceiptContext {
    Direct {
        request_id: String,
    },
    TurnStep {
        turn_id: String,
        step_index: i64,
        normalized_action_key: Option<String>,
    },
}

#[derive(Clone)]
pub struct Store {
    conn: Connection,
    clock: Arc<dyn Clock>,
    db_path: PathBuf,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("db_path", &self.db_path)
            .finish()
    }
}

impl Store {
    /// Open or initialize the SQLite database in WAL mode, run embedded migrations,
    /// and recover any unfinished turns from a prior crash/restart.
    pub async fn open(path: impl AsRef<Path>, clock: Arc<dyn Clock>) -> Result<Self, StoreError> {
        let db_path = path.as_ref().to_path_buf();
        if let Some(parent) = db_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }

        let conn = Connection::open(&db_path).await?;
        let now_str = format_utc(clock.now_utc());

        conn.call(move |c| {
            c.execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA foreign_keys = ON;
                 PRAGMA synchronous = NORMAL;
                 PRAGMA busy_timeout = 5000;",
            )?;

            c.execute_batch(MIGRATION_001_CORE)?;
            c.execute(
                "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (1, ?1)",
                [&now_str],
            )?;

            c.execute_batch(MIGRATION_002_REMINDERS)?;
            c.execute(
                "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (2, ?1)",
                [&now_str],
            )?;

            // Startup recovery: mark any pending/running turns as interrupted.
            c.execute(
                "UPDATE turns
                 SET status = 'interrupted', updated_at = ?1
                 WHERE status IN ('pending', 'running')",
                [&now_str],
            )?;

            Ok(())
        })
        .await?;

        Ok(Self {
            conn,
            clock,
            db_path,
        })
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Perform an online SQLite backup to `dest` using SQLite's online backup API.
    pub async fn backup_to_path(&self, dest: impl AsRef<Path>) -> Result<(), StoreError> {
        let dest_path = dest.as_ref().to_path_buf();
        if let Some(parent) = dest_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }

        self.conn
            .call(move |src_conn| {
                let mut dst_conn = rusqlite::Connection::open(&dest_path)?;
                {
                    let backup = rusqlite::backup::Backup::new(src_conn, &mut dst_conn)?;
                    backup.run_to_completion(100, Duration::from_millis(5), None)?;
                }
                Ok(())
            })
            .await?;

        Ok(())
    }

    /// Restore a SQLite backup from `src` into `dest`, then open the restored DB and
    /// mandatorily invalidate all restored sessions and unused pairing codes.
    pub async fn restore_from_path(
        src: impl AsRef<Path>,
        dest: impl AsRef<Path>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, StoreError> {
        let src_path = src.as_ref().to_path_buf();
        let dest_path = dest.as_ref().to_path_buf();
        if !src_path.exists() {
            return Err(StoreError::NotFound(format!(
                "backup source does not exist: {}",
                src_path.display()
            )));
        }
        if let Some(parent) = dest_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }

        let tmp_dest = dest_path.with_extension("sqlite.restore.tmp");
        let src_clone = src_path.clone();
        let tmp_clone = tmp_dest.clone();

        tokio::task::spawn_blocking(move || -> Result<(), StoreError> {
            let src_conn = rusqlite::Connection::open(&src_clone)?;
            let mut dst_conn = rusqlite::Connection::open(&tmp_clone)?;
            {
                let backup = rusqlite::backup::Backup::new(&src_conn, &mut dst_conn)?;
                backup.run_to_completion(100, Duration::from_millis(5), None)?;
            }
            Ok(())
        })
        .await
        .map_err(|e| StoreError::Db(format!("restore task failed: {e}")))??;

        // Remove stale WAL/SHM sidecars for destination before replacing main DB file.
        for suffix in ["-wal", "-shm"] {
            let sidecar = PathBuf::from(format!("{}{}", dest_path.display(), suffix));
            if sidecar.exists() {
                let _ = std::fs::remove_file(sidecar);
            }
        }
        std::fs::rename(&tmp_dest, &dest_path)?;

        let store = Self::open(&dest_path, clock).await?;
        store.invalidate_all_sessions().await?;
        Ok(store)
    }

    /// Revoke all active device sessions and expire/consume all unused pairing codes.
    pub async fn invalidate_all_sessions(&self) -> Result<(usize, usize), StoreError> {
        let now_str = format_utc(self.clock.now_utc());
        let (revoked_devices, invalidated_codes) = self
            .conn
            .call(move |c| {
                let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                let devices_changed = tx.execute(
                    "UPDATE devices
                     SET revoked_at = COALESCE(revoked_at, ?1),
                         session_token_hash = NULL
                     WHERE revoked_at IS NULL OR session_token_hash IS NOT NULL",
                    [&now_str],
                )?;
                let codes_changed = tx.execute(
                    "UPDATE pairing_codes
                     SET used_at = ?1
                     WHERE used_at IS NULL",
                    [&now_str],
                )?;
                tx.commit()?;
                Ok((devices_changed, codes_changed))
            })
            .await?;

        Ok((revoked_devices, invalidated_codes))
    }

    /// Match the most recent accepted room request to the current map, even across restarts.
    pub async fn latest_room_request(&self) -> Result<Option<(String, String)>, StoreError> {
        Ok(self
            .conn
            .call(|c| {
                c.query_row(
                    "SELECT payload_hash, created_at FROM operation_receipts
                 WHERE operation = 'vacuum.clean_room' AND status = 'accepted_unconfirmed_state'
                 ORDER BY rowid DESC LIMIT 1",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(tokio_rusqlite::Error::from)
            })
            .await?)
    }

    /// Read the most recent receipt created by `device_id`.
    pub async fn get_latest_receipt_for_device(
        &self,
        device_id: &str,
    ) -> Result<Option<OperationReceipt>, StoreError> {
        let device_id = device_id.to_string();
        let json_opt: Option<String> = self
            .conn
            .call(move |c| {
                c.query_row(
                    "SELECT receipt_json
                     FROM operation_receipts
                     WHERE caller_device_id = ?1
                     ORDER BY rowid DESC
                     LIMIT 1",
                    [&device_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(tokio_rusqlite::Error::from)
            })
            .await?;

        match json_opt {
            Some(raw) => {
                let receipt = serde_json::from_str(&raw)
                    .map_err(|e| StoreError::Db(format!("corrupt receipt JSON: {e}")))?;
                Ok(Some(receipt))
            }
            None => Ok(None),
        }
    }

    /// Read the current monotonic list revision.
    pub async fn current_revision(&self) -> Result<u64, StoreError> {
        let rev: i64 = self
            .conn
            .call(|c| {
                c.query_row("SELECT revision FROM list_meta WHERE id = 1", [], |r| {
                    r.get(0)
                })
                .map_err(tokio_rusqlite::Error::from)
            })
            .await?;
        Ok(rev.max(0) as u64)
    }

    /// Record a non-grocery receipt (e.g., display or home command) atomically with idempotency checks.
    pub async fn record_standalone_receipt(
        &self,
        caller_device_id: &str,
        request_id: &str,
        payload_hash: &str,
        receipt: OperationReceipt,
    ) -> Result<OperationReceipt, StoreError> {
        self.record_context_receipt(
            caller_device_id,
            ReceiptContext::Direct {
                request_id: request_id.to_string(),
            },
            payload_hash,
            receipt,
        )
        .await
    }

    /// Record a receipt for either a direct command or a turn step atomically with idempotency checks.
    pub async fn record_context_receipt(
        &self,
        caller_device_id: &str,
        ctx: ReceiptContext,
        payload_hash: &str,
        receipt: OperationReceipt,
    ) -> Result<OperationReceipt, StoreError> {
        let caller = caller_device_id.to_string();
        let hash = payload_hash.to_string();
        let now_str = format_utc(self.clock.now_utc());

        self.conn
            .call(move |c| {
                let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                let existing = match &ctx {
                    ReceiptContext::Direct { request_id } => {
                        check_existing_direct_receipt_tx(&tx, &caller, request_id, &hash)
                    }
                    ReceiptContext::TurnStep {
                        turn_id,
                        step_index,
                        normalized_action_key,
                    } => check_existing_turn_receipt_tx(
                        &tx,
                        &caller,
                        turn_id,
                        *step_index,
                        normalized_action_key.as_deref(),
                        &hash,
                    ),
                }
                .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;

                if let Some(existing_receipt) = existing {
                    tx.commit()?;
                    return Ok(existing_receipt);
                }

                insert_receipt_tx(&tx, &caller, &ctx, &hash, &receipt, &now_str)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                tx.commit()?;
                Ok(receipt)
            })
            .await
            .map_err(map_tokio_rusqlite_store_error)
    }

    pub(crate) async fn finish_external_command(
        &self,
        receipt: OperationReceipt,
    ) -> Result<OperationReceipt, StoreError> {
        let json = serde_json::to_string(&receipt)
            .map_err(|e| StoreError::Db(format!("failed to serialize receipt: {e}")))?;
        self.conn
            .call(move |c| {
                let updated = c.execute(
                    "UPDATE operation_receipts SET status = ?1, message = ?2, receipt_json = ?3
                 WHERE receipt_id = ?4 AND status = 'uncertain'",
                    rusqlite::params![receipt.status, receipt.message, json, receipt.receipt_id],
                )?;
                if updated != 1 {
                    return Err(rusqlite::Error::QueryReturnedNoRows.into());
                }
                Ok(receipt)
            })
            .await
            .map_err(map_tokio_rusqlite_store_error)
    }

    /// Check if a receipt already exists for the given `ReceiptContext`.
    pub async fn check_context_idempotency(
        &self,
        caller_device_id: &str,
        ctx: &ReceiptContext,
        payload_hash: &str,
    ) -> Result<Option<OperationReceipt>, StoreError> {
        let caller = caller_device_id.to_string();
        let ctx_clone = ctx.clone();
        let hash = payload_hash.to_string();

        self.conn
            .call(move |c| {
                let tx = c.transaction()?;
                let res = match &ctx_clone {
                    ReceiptContext::Direct { request_id } => {
                        check_existing_direct_receipt_tx(&tx, &caller, request_id, &hash)
                    }
                    ReceiptContext::TurnStep {
                        turn_id,
                        step_index,
                        normalized_action_key,
                    } => check_existing_turn_receipt_tx(
                        &tx,
                        &caller,
                        turn_id,
                        *step_index,
                        normalized_action_key.as_deref(),
                        &hash,
                    ),
                }
                .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                Ok(res)
            })
            .await
            .map_err(map_tokio_rusqlite_store_error)
    }

    /// Check if a direct `(caller_device_id, request_id)` already has a saved receipt.
    /// Returns `Ok(Some(receipt))` on exact replay, `Err(IdempotencyConflict)` on payload mismatch,
    /// or `Ok(None)` if this request_id has not been seen yet.
    pub async fn check_direct_idempotency(
        &self,
        caller_device_id: &str,
        request_id: &str,
        payload_hash: &str,
    ) -> Result<Option<OperationReceipt>, StoreError> {
        let caller = caller_device_id.to_string();
        let req_id = request_id.to_string();
        let hash = payload_hash.to_string();

        self.conn
            .call(move |c| {
                let tx = c.transaction()?;
                let res = check_existing_direct_receipt_tx(&tx, &caller, &req_id, &hash)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                Ok(res)
            })
            .await
            .map_err(map_tokio_rusqlite_store_error)
    }
}

pub fn map_tokio_rusqlite_store_error(err: tokio_rusqlite::Error) -> StoreError {
    match err {
        tokio_rusqlite::Error::Other(boxed) => match boxed.downcast::<StoreError>() {
            Ok(store_err) => *store_err,
            Err(other) => StoreError::Db(other.to_string()),
        },
        other => StoreError::from(other),
    }
}

pub fn check_existing_direct_receipt_tx(
    tx: &rusqlite::Transaction<'_>,
    caller_device_id: &str,
    request_id: &str,
    payload_hash: &str,
) -> Result<Option<OperationReceipt>, StoreError> {
    let row: Option<(String, String)> = tx
        .query_row(
            "SELECT payload_hash, receipt_json
             FROM operation_receipts
             WHERE caller_device_id = ?1 AND request_id = ?2",
            rusqlite::params![caller_device_id, request_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    match row {
        Some((stored_hash, receipt_json)) => {
            if stored_hash != payload_hash {
                return Err(StoreError::IdempotencyConflict);
            }
            let receipt: OperationReceipt = serde_json::from_str(&receipt_json)
                .map_err(|e| StoreError::Db(format!("corrupt receipt json: {e}")))?;
            Ok(Some(receipt))
        }
        None => Ok(None),
    }
}

pub fn check_existing_turn_receipt_tx(
    tx: &rusqlite::Transaction<'_>,
    caller_device_id: &str,
    turn_id: &str,
    step_index: i64,
    normalized_action_key: Option<&str>,
    payload_hash: &str,
) -> Result<Option<OperationReceipt>, StoreError> {
    let by_step: Option<(String, String)> = tx
        .query_row(
            "SELECT payload_hash, receipt_json
             FROM operation_receipts
             WHERE caller_device_id = ?1 AND turn_id = ?2 AND step_index = ?3",
            rusqlite::params![caller_device_id, turn_id, step_index],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    if let Some((stored_hash, receipt_json)) = by_step {
        if stored_hash != payload_hash {
            return Err(StoreError::IdempotencyConflict);
        }
        let receipt: OperationReceipt = serde_json::from_str(&receipt_json)
            .map_err(|e| StoreError::Db(format!("corrupt receipt json: {e}")))?;
        return Ok(Some(receipt));
    }

    if let Some(norm_key) = normalized_action_key {
        let by_norm: Option<String> = tx
            .query_row(
                "SELECT receipt_json
                 FROM operation_receipts
                 WHERE caller_device_id = ?1 AND turn_id = ?2 AND normalized_action_key = ?3
                 ORDER BY rowid ASC
                 LIMIT 1",
                rusqlite::params![caller_device_id, turn_id, norm_key],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(receipt_json) = by_norm {
            let receipt: OperationReceipt = serde_json::from_str(&receipt_json)
                .map_err(|e| StoreError::Db(format!("corrupt receipt json: {e}")))?;
            return Ok(Some(receipt));
        }
    }

    Ok(None)
}

pub fn insert_receipt_tx(
    tx: &rusqlite::Transaction<'_>,
    caller_device_id: &str,
    ctx: &ReceiptContext,
    payload_hash: &str,
    receipt: &OperationReceipt,
    now_str: &str,
) -> Result<(), StoreError> {
    let receipt_json = serde_json::to_string(receipt)
        .map_err(|e| StoreError::Db(format!("failed to serialize receipt: {e}")))?;

    let (request_id, turn_id, step_index, normalized_action_key) = match ctx {
        ReceiptContext::Direct { request_id } => (Some(request_id.as_str()), None, None, None),
        ReceiptContext::TurnStep {
            turn_id,
            step_index,
            normalized_action_key,
        } => (
            None,
            Some(turn_id.as_str()),
            Some(*step_index),
            normalized_action_key.as_deref(),
        ),
    };

    tx.execute(
        "INSERT INTO operation_receipts (
            receipt_id,
            caller_device_id,
            request_id,
            turn_id,
            step_index,
            normalized_action_key,
            operation,
            payload_hash,
            status,
            message,
            revision,
            receipt_json,
            created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        rusqlite::params![
            &receipt.receipt_id,
            caller_device_id,
            request_id,
            turn_id,
            step_index,
            normalized_action_key,
            &receipt.operation,
            payload_hash,
            &receipt.status,
            &receipt.message,
            receipt.revision as i64,
            &receipt_json,
            now_str,
        ],
    )?;

    Ok(())
}

pub fn read_revision_tx(tx: &rusqlite::Transaction<'_>) -> Result<u64, StoreError> {
    let rev: i64 = tx.query_row("SELECT revision FROM list_meta WHERE id = 1", [], |r| {
        r.get(0)
    })?;
    Ok(rev.max(0) as u64)
}

pub fn bump_revision_tx(tx: &rusqlite::Transaction<'_>) -> Result<u64, StoreError> {
    tx.execute(
        "UPDATE list_meta SET revision = revision + 1 WHERE id = 1",
        [],
    )?;
    read_revision_tx(tx)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub fn canonical_payload_hash(operation: &str, args: &serde_json::Value) -> String {
    let canonical = canonicalize_json(args);
    let combined = format!(
        "{}:{}",
        operation,
        serde_json::to_string(&canonical).unwrap_or_default()
    );
    sha256_hex(combined.as_bytes())
}

fn canonicalize_json(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut sorted = serde_json::Map::new();
            for k in keys {
                if let Some(v) = map.get(k) {
                    sorted.insert(k.clone(), canonicalize_json(v));
                }
            }
            serde_json::Value::Object(sorted)
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(canonicalize_json).collect())
        }
        other => other.clone(),
    }
}

pub fn format_utc(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Nanos, true)
}

pub fn parse_utc(s: &str) -> Result<DateTime<Utc>, StoreError> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| StoreError::Db(format!("invalid RFC3339 timestamp '{s}': {e}")))
}
