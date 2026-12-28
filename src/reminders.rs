use crate::store::{
    check_existing_direct_receipt_tx, check_existing_turn_receipt_tx, format_utc,
    insert_receipt_tx, map_tokio_rusqlite_store_error, parse_utc, read_revision_tx,
    OperationReceipt, ReceiptContext, ReminderItem, Store, StoreError,
};
use chrono::{DateTime, LocalResult, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use rusqlite::OptionalExtension;
use std::str::FromStr;
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ReminderTimeError {
    #[error("{0}")]
    NeedsClarification(String),

    #[error("{message}")]
    AmbiguousLocalTime {
        input: String,
        timezone: String,
        earlier_utc: DateTime<Utc>,
        later_utc: DateTime<Utc>,
        message: String,
    },

    #[error("{message}")]
    NonexistentLocalTime {
        input: String,
        timezone: String,
        message: String,
    },

    #[error("invalid timezone '{0}'")]
    InvalidTimezone(String),

    #[error("{0}")]
    InvalidFormat(String),
}

#[derive(Debug, Clone)]
pub struct ReminderMutationOutcome {
    pub receipt: OperationReceipt,
    pub mutated: bool,
    pub reminders: Vec<ReminderItem>,
}

#[derive(Debug, Clone)]
pub struct DueCheckOutcome {
    pub marked_due: usize,
    pub reminders: Vec<ReminderItem>,
}

pub fn normalize_reminder_title(title: &str) -> String {
    title.trim().to_lowercase()
}

pub fn parse_timezone(tz_name: &str) -> Result<Tz, ReminderTimeError> {
    let trimmed = tz_name.trim();
    Tz::from_str(trimmed).map_err(|_| ReminderTimeError::InvalidTimezone(trimmed.to_string()))
}

/// Format a UTC instant in the household timezone as `"YYYY-MM-DD HH:MM TZ"` (e.g. `"2026-12-19 08:00 PST"`).
pub fn format_local_display(due_utc: DateTime<Utc>, tz_name: &str) -> String {
    match parse_timezone(tz_name) {
        Ok(tz) => due_utc
            .with_timezone(&tz)
            .format("%Y-%m-%d %H:%M %Z")
            .to_string(),
        Err(_) => due_utc.format("%Y-%m-%d %H:%M UTC").to_string(),
    }
}

/// Detect underspecified/vague time phrases that require asking the user for an exact clock time.
pub fn is_vague_time_phrase(raw: &str) -> bool {
    let lower = raw.trim().to_lowercase();
    if lower.is_empty() {
        return true;
    }
    const VAGUE_PHRASES: &[&str] = &[
        "tomorrow morning",
        "tomorrow afternoon",
        "tomorrow evening",
        "tomorrow night",
        "this morning",
        "this afternoon",
        "this evening",
        "tonight",
        "later",
        "later today",
        "soon",
        "sometime",
        "next week",
        "morning",
        "afternoon",
        "evening",
        "tomorrow",
    ];
    if VAGUE_PHRASES.contains(&lower.as_str()) {
        return true;
    }
    // Also catch strings containing "morning"/"afternoon"/"evening"/"tonight" with no digits (no clock time).
    let has_digits = lower.chars().any(|c| c.is_ascii_digit());
    if !has_digits
        && (lower.contains("morning")
            || lower.contains("afternoon")
            || lower.contains("evening")
            || lower.contains("tonight")
            || lower.contains("tomorrow")
            || lower.contains("later"))
    {
        return true;
    }
    false
}

/// Parse a reminder due time from either an explicit RFC3339/UTC string or a local datetime string
/// in the household timezone (`tz_name`).
///
/// Explicit DST policy:
/// - Underspecified phrases (e.g. `"tomorrow morning"`) return `NeedsClarification` asking for a specific time.
/// - Fall-back repeated times (e.g. `2026-11-01 01:30` in `America/Los_Angeles`) return
///   `AmbiguousLocalTime` naming both instants (e.g. `PDT` vs `PST`) unless an explicit zone/offset is given.
/// - Spring-forward gap times (e.g. `2026-03-08 02:30` in `America/Los_Angeles`) return
///   `NonexistentLocalTime` explaining the daylight-saving gap.
pub fn parse_due_time(
    due_at_utc: Option<&str>,
    local_datetime: Option<&str>,
    tz_name: &str,
) -> Result<DateTime<Utc>, ReminderTimeError> {
    let tz = parse_timezone(tz_name)?;

    if let Some(raw_utc) = due_at_utc.map(str::trim).filter(|s| !s.is_empty()) {
        if is_vague_time_phrase(raw_utc) {
            return Err(ReminderTimeError::NeedsClarification(format!(
                "What exact time should I set the reminder for instead of '{raw_utc}'? Please provide a date and time (for example, 2026-12-19 08:00)."
            )));
        }
        if let Ok(dt) = DateTime::parse_from_rfc3339(raw_utc) {
            return Ok(dt.with_timezone(&Utc));
        }
        // Fallback: if someone passed a local datetime in `due_at_utc`, parse it locally so DST checks still apply.
        return parse_local_datetime_in_tz(raw_utc, tz, tz_name);
    }

    if let Some(raw_local) = local_datetime.map(str::trim).filter(|s| !s.is_empty()) {
        if is_vague_time_phrase(raw_local) {
            return Err(ReminderTimeError::NeedsClarification(format!(
                "What exact time should I set the reminder for instead of '{raw_local}'? Please provide a date and time (for example, 2026-12-19 08:00)."
            )));
        }
        if let Ok(dt) = DateTime::parse_from_rfc3339(raw_local) {
            return Ok(dt.with_timezone(&Utc));
        }
        return parse_local_datetime_in_tz(raw_local, tz, tz_name);
    }

    Err(ReminderTimeError::NeedsClarification(
        "What exact date and time should I set the reminder for?".to_string(),
    ))
}

fn parse_local_datetime_in_tz(
    raw: &str,
    tz: Tz,
    tz_name: &str,
) -> Result<DateTime<Utc>, ReminderTimeError> {
    let trimmed = raw.trim();

    // Check optional trailing timezone abbreviation (e.g. "2026-11-01 01:30 PDT" or "2026-11-01 01:30 PST")
    // to allow explicit user disambiguation during DST fall-back.
    let (date_part, explicit_abbr) = split_optional_tz_abbr(trimmed);

    let naive = parse_naive_datetime(date_part).ok_or_else(|| {
        ReminderTimeError::InvalidFormat(format!(
            "Could not parse reminder time '{trimmed}'. Use YYYY-MM-DD HH:MM (in {tz_name}) or RFC3339 UTC."
        ))
    })?;

    match tz.from_local_datetime(&naive) {
        LocalResult::Single(dt) => {
            if let Some(abbr) = explicit_abbr {
                let actual_abbr = dt.format("%Z").to_string();
                if !actual_abbr.eq_ignore_ascii_case(abbr) {
                    return Err(ReminderTimeError::InvalidFormat(format!(
                        "Time '{date_part}' in {tz_name} is {actual_abbr}, not {abbr}."
                    )));
                }
            }
            Ok(dt.with_timezone(&Utc))
        }
        LocalResult::Ambiguous(first, second) => {
            let first_abbr = first.format("%Z").to_string();
            let second_abbr = second.format("%Z").to_string();
            if let Some(abbr) = explicit_abbr {
                if first_abbr.eq_ignore_ascii_case(abbr) {
                    return Ok(first.with_timezone(&Utc));
                }
                if second_abbr.eq_ignore_ascii_case(abbr) {
                    return Ok(second.with_timezone(&Utc));
                }
            }
            let message = format!(
                "'{date_part}' in {tz_name} occurs twice due to the daylight-saving fall-back transition ({} or {}). Please specify {first_abbr}, {second_abbr}, or an explicit UTC offset.",
                first.format("%Y-%m-%d %H:%M %Z"),
                second.format("%Y-%m-%d %H:%M %Z"),
            );
            Err(ReminderTimeError::AmbiguousLocalTime {
                input: trimmed.to_string(),
                timezone: tz_name.to_string(),
                earlier_utc: first.with_timezone(&Utc),
                later_utc: second.with_timezone(&Utc),
                message,
            })
        }
        LocalResult::None => {
            let message = format!(
                "'{date_part}' does not exist in {tz_name} because clocks spring forward for daylight saving time. Please choose a valid local time."
            );
            Err(ReminderTimeError::NonexistentLocalTime {
                input: trimmed.to_string(),
                timezone: tz_name.to_string(),
                message,
            })
        }
    }
}

fn split_optional_tz_abbr(input: &str) -> (&str, Option<&str>) {
    let parts: Vec<&str> = input.split_whitespace().collect();
    if parts.len() == 3 {
        let last = parts[2];
        if last.len() >= 2 && last.len() <= 5 && last.chars().all(|c| c.is_ascii_alphabetic()) {
            let prefix_len = input.len() - last.len();
            return (input[..prefix_len].trim_end(), Some(last));
        }
    }
    (input, None)
}

fn parse_naive_datetime(s: &str) -> Option<NaiveDateTime> {
    const FORMATS: &[&str] = &[
        "%Y-%m-%d %H:%M",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%dT%H:%M:%S",
    ];
    for fmt in FORMATS {
        if let Ok(dt) = NaiveDateTime::parse_from_str(s, fmt) {
            return Some(dt);
        }
    }
    None
}

pub async fn list_reminders(store: &Store) -> Result<Vec<ReminderItem>, StoreError> {
    store
        .conn()
        .call(|c| {
            let tx = c.transaction()?;
            let items =
                read_reminders_tx(&tx).map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
            Ok(items)
        })
        .await
        .map_err(map_tokio_rusqlite_store_error)
}

pub async fn create_reminder(
    store: &Store,
    caller_device_id: &str,
    ctx: ReceiptContext,
    payload_hash: &str,
    title: &str,
    due_at_utc: DateTime<Utc>,
    timezone: &str,
) -> Result<ReminderMutationOutcome, StoreError> {
    let trimmed_title = title.trim().to_string();
    if trimmed_title.is_empty() {
        return Err(StoreError::Validation(
            "reminder title must not be empty".to_string(),
        ));
    }
    let normalized = normalize_reminder_title(&trimmed_title);
    let tz_owned = timezone.trim().to_string();
    let due_local_display = format_local_display(due_at_utc, &tz_owned);
    let due_utc_str = format_utc(due_at_utc);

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
                let reminders = read_reminders_tx(&tx)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                tx.commit()?;
                return Ok(ReminderMutationOutcome {
                    receipt: existing_receipt,
                    mutated: false,
                    reminders,
                });
            }

            let reminder_id = Uuid::new_v4().to_string();
            let request_id = request_id_for_ctx(&ctx);
            let receipt_id = Uuid::new_v4().to_string();
            let revision =
                read_revision_tx(&tx).map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;

            tx.execute(
                "INSERT INTO reminders (
                    id, title, normalized_title, due_at_utc, timezone, state,
                    created_by, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, 'scheduled', ?6, ?7, ?8)",
                rusqlite::params![
                    &reminder_id,
                    &trimmed_title,
                    &normalized,
                    &due_utc_str,
                    &tz_owned,
                    &caller,
                    &now_str,
                    &now_str,
                ],
            )?;

            let created = ReminderItem {
                id: reminder_id,
                title: trimmed_title.clone(),
                due_at_utc,
                timezone: tz_owned,
                due_local_display: due_local_display.clone(),
                state: "scheduled".to_string(),
                created_at: now,
                updated_at: now,
            };

            let receipt = OperationReceipt {
                receipt_id,
                request_id,
                operation: "reminders.create".to_string(),
                status: "ok".to_string(),
                message: format!("Reminder set: {trimmed_title} for {due_local_display}."),
                revision,
                item: None,
                reminder: Some(created),
                undo_token: None,
            };

            insert_receipt_tx(&tx, &caller, &ctx, &hash, &receipt, &now_str)
                .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;

            let reminders =
                read_reminders_tx(&tx).map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
            tx.commit()?;

            Ok(ReminderMutationOutcome {
                receipt,
                mutated: true,
                reminders,
            })
        })
        .await
        .map_err(map_tokio_rusqlite_store_error)
}

pub async fn acknowledge_reminder(
    store: &Store,
    caller_device_id: &str,
    ctx: ReceiptContext,
    payload_hash: &str,
    reminder_id: &str,
) -> Result<ReminderMutationOutcome, StoreError> {
    let target_id = reminder_id.trim().to_string();
    if target_id.is_empty() {
        return Err(StoreError::Validation(
            "reminder id must not be empty".to_string(),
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
                let reminders = read_reminders_tx(&tx)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                tx.commit()?;
                return Ok(ReminderMutationOutcome {
                    receipt: existing_receipt,
                    mutated: false,
                    reminders,
                });
            }

            let existing: Option<ReminderItem> = tx
                .query_row(
                    "SELECT id, title, due_at_utc, timezone, state, created_at, updated_at
                     FROM reminders
                     WHERE id = ?1",
                    [&target_id],
                    row_to_reminder_item,
                )
                .optional()?
                .transpose()
                .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;

            let Some(item) = existing else {
                return Err(tokio_rusqlite::Error::Other(Box::new(
                    StoreError::NotFound(format!("reminder not found: {target_id}")),
                )));
            };

            let request_id = request_id_for_ctx(&ctx);
            let receipt_id = Uuid::new_v4().to_string();
            let revision =
                read_revision_tx(&tx).map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;

            if item.state == "acknowledged" {
                let receipt = OperationReceipt {
                    receipt_id,
                    request_id,
                    operation: "reminders.acknowledge".to_string(),
                    status: "ok".to_string(),
                    message: format!("Reminder '{}' is already acknowledged.", item.title),
                    revision,
                    item: None,
                    reminder: Some(item),
                    undo_token: None,
                };
                insert_receipt_tx(&tx, &caller, &ctx, &hash, &receipt, &now_str)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                let reminders = read_reminders_tx(&tx)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                tx.commit()?;
                return Ok(ReminderMutationOutcome {
                    receipt,
                    mutated: false,
                    reminders,
                });
            }

            if item.state == "canceled" {
                let receipt = OperationReceipt {
                    receipt_id,
                    request_id,
                    operation: "reminders.acknowledge".to_string(),
                    status: "conflict".to_string(),
                    message: format!(
                        "Reminder '{}' was canceled and cannot be acknowledged.",
                        item.title
                    ),
                    revision,
                    item: None,
                    reminder: Some(item),
                    undo_token: None,
                };
                insert_receipt_tx(&tx, &caller, &ctx, &hash, &receipt, &now_str)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                let reminders = read_reminders_tx(&tx)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                tx.commit()?;
                return Ok(ReminderMutationOutcome {
                    receipt,
                    mutated: false,
                    reminders,
                });
            }

            tx.execute(
                "UPDATE reminders
                 SET state = 'acknowledged', acknowledged_at = ?1, updated_at = ?1
                 WHERE id = ?2",
                rusqlite::params![&now_str, &target_id],
            )?;

            let updated = ReminderItem {
                state: "acknowledged".to_string(),
                updated_at: now,
                ..item
            };

            let receipt = OperationReceipt {
                receipt_id,
                request_id,
                operation: "reminders.acknowledge".to_string(),
                status: "ok".to_string(),
                message: format!("Acknowledged reminder '{}'.", updated.title),
                revision,
                item: None,
                reminder: Some(updated),
                undo_token: None,
            };

            insert_receipt_tx(&tx, &caller, &ctx, &hash, &receipt, &now_str)
                .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;

            let reminders =
                read_reminders_tx(&tx).map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
            tx.commit()?;

            Ok(ReminderMutationOutcome {
                receipt,
                mutated: true,
                reminders,
            })
        })
        .await
        .map_err(map_tokio_rusqlite_store_error)
}

pub async fn cancel_reminder(
    store: &Store,
    caller_device_id: &str,
    ctx: ReceiptContext,
    payload_hash: &str,
    reminder_id: &str,
) -> Result<ReminderMutationOutcome, StoreError> {
    let target_id = reminder_id.trim().to_string();
    if target_id.is_empty() {
        return Err(StoreError::Validation(
            "reminder id must not be empty".to_string(),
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
                let reminders = read_reminders_tx(&tx)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                tx.commit()?;
                return Ok(ReminderMutationOutcome {
                    receipt: existing_receipt,
                    mutated: false,
                    reminders,
                });
            }

            let existing: Option<ReminderItem> = tx
                .query_row(
                    "SELECT id, title, due_at_utc, timezone, state, created_at, updated_at
                     FROM reminders
                     WHERE id = ?1",
                    [&target_id],
                    row_to_reminder_item,
                )
                .optional()?
                .transpose()
                .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;

            let Some(item) = existing else {
                return Err(tokio_rusqlite::Error::Other(Box::new(
                    StoreError::NotFound(format!("reminder not found: {target_id}")),
                )));
            };

            let request_id = request_id_for_ctx(&ctx);
            let receipt_id = Uuid::new_v4().to_string();
            let revision =
                read_revision_tx(&tx).map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;

            if item.state == "canceled" {
                let receipt = OperationReceipt {
                    receipt_id,
                    request_id,
                    operation: "reminders.cancel".to_string(),
                    status: "ok".to_string(),
                    message: format!("Reminder '{}' is already canceled.", item.title),
                    revision,
                    item: None,
                    reminder: Some(item),
                    undo_token: None,
                };
                insert_receipt_tx(&tx, &caller, &ctx, &hash, &receipt, &now_str)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                let reminders = read_reminders_tx(&tx)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                tx.commit()?;
                return Ok(ReminderMutationOutcome {
                    receipt,
                    mutated: false,
                    reminders,
                });
            }

            if item.state == "acknowledged" {
                let receipt = OperationReceipt {
                    receipt_id,
                    request_id,
                    operation: "reminders.cancel".to_string(),
                    status: "conflict".to_string(),
                    message: format!(
                        "Reminder '{}' was already acknowledged and cannot be canceled.",
                        item.title
                    ),
                    revision,
                    item: None,
                    reminder: Some(item),
                    undo_token: None,
                };
                insert_receipt_tx(&tx, &caller, &ctx, &hash, &receipt, &now_str)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                let reminders = read_reminders_tx(&tx)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                tx.commit()?;
                return Ok(ReminderMutationOutcome {
                    receipt,
                    mutated: false,
                    reminders,
                });
            }

            tx.execute(
                "UPDATE reminders
                 SET state = 'canceled', canceled_at = ?1, updated_at = ?1
                 WHERE id = ?2",
                rusqlite::params![&now_str, &target_id],
            )?;

            let updated = ReminderItem {
                state: "canceled".to_string(),
                updated_at: now,
                ..item
            };

            let receipt = OperationReceipt {
                receipt_id,
                request_id,
                operation: "reminders.cancel".to_string(),
                status: "ok".to_string(),
                message: format!("Canceled reminder '{}'.", updated.title),
                revision,
                item: None,
                reminder: Some(updated),
                undo_token: None,
            };

            insert_receipt_tx(&tx, &caller, &ctx, &hash, &receipt, &now_str)
                .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;

            let reminders =
                read_reminders_tx(&tx).map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
            tx.commit()?;

            Ok(ReminderMutationOutcome {
                receipt,
                mutated: true,
                reminders,
            })
        })
        .await
        .map_err(map_tokio_rusqlite_store_error)
}

/// Atomically mark all overdue `scheduled` reminders as `due` ONCE in SQLite.
/// Canceled and acknowledged reminders are never affected.
/// Safe to run on startup, wake, and periodic scheduler ticks.
pub async fn check_due_reminders(store: &Store) -> Result<DueCheckOutcome, StoreError> {
    let now = store.clock().now_utc();
    let now_str = format_utc(now);

    store
        .conn()
        .call(move |c| {
            let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let changed = tx.execute(
                "UPDATE reminders
                 SET state = 'due',
                     due_marked_at = COALESCE(due_marked_at, ?1),
                     updated_at = ?1
                 WHERE state = 'scheduled' AND due_at_utc <= ?1",
                [&now_str],
            )?;
            let reminders =
                read_reminders_tx(&tx).map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
            tx.commit()?;
            Ok(DueCheckOutcome {
                marked_due: changed,
                reminders,
            })
        })
        .await
        .map_err(map_tokio_rusqlite_store_error)
}

fn read_reminders_tx(tx: &rusqlite::Transaction<'_>) -> Result<Vec<ReminderItem>, StoreError> {
    let mut stmt = tx.prepare(
        "SELECT id, title, due_at_utc, timezone, state, created_at, updated_at
         FROM reminders
         ORDER BY
           CASE state
             WHEN 'due' THEN 0
             WHEN 'scheduled' THEN 1
             WHEN 'acknowledged' THEN 2
             ELSE 3
           END,
           due_at_utc ASC,
           rowid ASC",
    )?;
    let rows = stmt.query_map([], row_to_reminder_item)?;
    let mut items = Vec::new();
    for r in rows {
        let item = r??;
        items.push(item);
    }
    Ok(items)
}

fn row_to_reminder_item(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<ReminderItem, StoreError>> {
    let id: String = row.get(0)?;
    let title: String = row.get(1)?;
    let due_str: String = row.get(2)?;
    let timezone: String = row.get(3)?;
    let state: String = row.get(4)?;
    let created_str: String = row.get(5)?;
    let updated_str: String = row.get(6)?;

    let parsed = (|| -> Result<ReminderItem, StoreError> {
        let due_at_utc = parse_utc(&due_str)?;
        let due_local_display = format_local_display(due_at_utc, &timezone);
        Ok(ReminderItem {
            id,
            title,
            due_at_utc,
            timezone,
            due_local_display,
            state,
            created_at: parse_utc(&created_str)?,
            updated_at: parse_utc(&updated_str)?,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{self, DeviceRole};
    use crate::clock::FakeClock;
    use crate::store::canonical_payload_hash;
    use chrono::Duration;
    use std::sync::Arc;
    use tempfile::TempDir;

    #[test]
    fn dst_and_vague_time_parsing_rules() {
        assert!(matches!(
            parse_due_time(None, Some("tomorrow morning"), "America/Los_Angeles"),
            Err(ReminderTimeError::NeedsClarification(_))
        ));
        assert!(matches!(
            parse_due_time(None, Some("2026-11-01 01:30"), "America/Los_Angeles"),
            Err(ReminderTimeError::AmbiguousLocalTime { .. })
        ));
        let pdt =
            parse_due_time(None, Some("2026-11-01 01:30 PDT"), "America/Los_Angeles").unwrap();
        let pst =
            parse_due_time(None, Some("2026-11-01 01:30 PST"), "America/Los_Angeles").unwrap();
        assert_eq!(pst - pdt, Duration::hours(1));
        assert!(matches!(
            parse_due_time(None, Some("2026-03-08 02:30"), "America/Los_Angeles"),
            Err(ReminderTimeError::NonexistentLocalTime { .. })
        ));
    }

    #[tokio::test]
    async fn reminders_downtime_restart_cancel_ack_and_within_turn_dedup() {
        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("rem.sqlite");
        let clock = Arc::new(FakeClock::new(
            Utc.with_ymd_and_hms(2026, 12, 19, 15, 0, 0).unwrap(),
        ));
        let store = Store::open(&db, clock.clone()).await.unwrap();
        let code = auth::issue_pairing_code(&store, "Phone", DeviceRole::Controller, 300)
            .await
            .unwrap();
        let dev = auth::exchange_pairing_code(&store, &code.code, DeviceRole::Controller)
            .await
            .unwrap();

        let due_utc =
            parse_due_time(None, Some("2026-12-19 08:00"), "America/Los_Angeles").unwrap();
        let norm_key = format!("reminders.create:take out trash:{}", format_utc(due_utc));
        let hash = canonical_payload_hash(
            "reminders.create",
            &serde_json::json!({"title":"Take out trash","due_at_utc":format_utc(due_utc)}),
        );

        // Two steps in the same turn with identical normalized key -> ONE reminder!
        let r1 = create_reminder(
            &store,
            &dev.device_id,
            ReceiptContext::TurnStep {
                turn_id: "t1".to_string(),
                step_index: 0,
                normalized_action_key: Some(norm_key.clone()),
            },
            &hash,
            "Take out trash",
            due_utc,
            "America/Los_Angeles",
        )
        .await
        .unwrap();
        let r2 = create_reminder(
            &store,
            &dev.device_id,
            ReceiptContext::TurnStep {
                turn_id: "t1".to_string(),
                step_index: 1,
                normalized_action_key: Some(norm_key),
            },
            &hash,
            "Take out trash",
            due_utc,
            "America/Los_Angeles",
        )
        .await
        .unwrap();
        assert!(r1.mutated);
        assert!(!r2.mutated);
        assert_eq!(r1.receipt.receipt_id, r2.receipt.receipt_id);
        assert_eq!(list_reminders(&store).await.unwrap().len(), 1);

        // Create a second reminder and cancel it before advancing clock.
        let r_cancel_create = create_reminder(
            &store,
            &dev.device_id,
            ReceiptContext::Direct {
                request_id: "req-c1".to_string(),
            },
            &canonical_payload_hash(
                "reminders.create",
                &serde_json::json!({"title":"Cancel me"}),
            ),
            "Cancel me",
            due_utc,
            "America/Los_Angeles",
        )
        .await
        .unwrap();
        let cancel_id = r_cancel_create.receipt.reminder.unwrap().id;
        cancel_reminder(
            &store,
            &dev.device_id,
            ReceiptContext::Direct {
                request_id: "req-c2".to_string(),
            },
            &canonical_payload_hash("reminders.cancel", &serde_json::json!({"id": cancel_id})),
            &cancel_id,
        )
        .await
        .unwrap();

        // Simulate downtime + double reopen after advancing clock past due time.
        drop(store);
        clock.advance(Duration::hours(2));
        let store2 = Store::open(&db, clock.clone()).await.unwrap();
        let due1 = check_due_reminders(&store2).await.unwrap();
        assert_eq!(due1.marked_due, 1);
        drop(store2);

        clock.advance(Duration::minutes(15));
        let store3 = Store::open(&db, clock.clone()).await.unwrap();
        let due2 = check_due_reminders(&store3).await.unwrap();
        assert_eq!(due2.marked_due, 0);

        let all = list_reminders(&store3).await.unwrap();
        assert_eq!(all.iter().filter(|r| r.state == "due").count(), 1);
        assert_eq!(all.iter().filter(|r| r.state == "canceled").count(), 1);

        let due_id = all.iter().find(|r| r.state == "due").unwrap().id.clone();
        let ack = acknowledge_reminder(
            &store3,
            &dev.device_id,
            ReceiptContext::Direct {
                request_id: "req-ack".to_string(),
            },
            &canonical_payload_hash("reminders.acknowledge", &serde_json::json!({"id": due_id})),
            &due_id,
        )
        .await
        .unwrap();
        assert_eq!(ack.receipt.reminder.unwrap().state, "acknowledged");
    }
}
