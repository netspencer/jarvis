use crate::clock::Clock;
use crate::config::normalize_origin;
use crate::store::{
    format_utc, map_tokio_rusqlite_store_error, parse_utc, sha256_hex, Store, StoreError,
};
use axum::http::{header, HeaderMap, StatusCode};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{DateTime, Duration, Utc};
use rand::rngs::OsRng;
use rand::RngCore;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use subtle::ConstantTimeEq;
use thiserror::Error;
use uuid::Uuid;

pub const CONTROLLER_COOKIE_NAME: &str = "jarvis_controller_session";
pub const DISPLAY_COOKIE_NAME: &str = "jarvis_display_session";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceRole {
    Controller,
    Display,
}

impl DeviceRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            DeviceRole::Controller => "controller",
            DeviceRole::Display => "display",
        }
    }

    pub fn from_db(s: &str) -> Result<Self, StoreError> {
        match s {
            "controller" => Ok(DeviceRole::Controller),
            "display" => Ok(DeviceRole::Display),
            other => Err(StoreError::Db(format!("unknown device role: {other}"))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceRecord {
    pub id: String,
    pub name: String,
    pub role: DeviceRole,
    pub created_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
}

/// Newly issued single-use pairing code. Raw code is redacted in `Debug`.
#[derive(Clone, Serialize)]
pub struct IssuedPairingCode {
    pub id: String,
    pub code: String,
    pub device_name: String,
    pub role: DeviceRole,
    pub expires_at: DateTime<Utc>,
}

impl std::fmt::Debug for IssuedPairingCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssuedPairingCode")
            .field("id", &self.id)
            .field("code", &"[REDACTED]")
            .field("device_name", &self.device_name)
            .field("role", &self.role)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Result of exchanging a single-use pairing code. Session token is redacted in `Debug`.
#[derive(Clone)]
pub struct ExchangedSession {
    pub device_id: String,
    pub device_name: String,
    pub role: DeviceRole,
    pub session_token: String,
}

impl std::fmt::Debug for ExchangedSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExchangedSession")
            .field("device_id", &self.device_id)
            .field("device_name", &self.device_name)
            .field("role", &self.role)
            .field("session_token", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Error)]
pub enum AuthError {
    #[error("invalid, expired, or already-used pairing code")]
    InvalidCode,

    #[error("rate limit exceeded")]
    RateLimited,

    #[error("store error: {0}")]
    Store(#[from] StoreError),
}

/// Sliding-window rate limiter keyed by client IP/identifier, backed by `Clock`.
pub struct RateLimiter {
    clock: Arc<dyn Clock>,
    max_attempts: usize,
    window: Duration,
    buckets: Mutex<HashMap<String, VecDeque<DateTime<Utc>>>>,
}

impl std::fmt::Debug for RateLimiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RateLimiter")
            .field("max_attempts", &self.max_attempts)
            .field("window_secs", &self.window.num_seconds())
            .finish()
    }
}

impl RateLimiter {
    pub fn new(clock: Arc<dyn Clock>, max_attempts: usize, window_seconds: i64) -> Self {
        Self {
            clock,
            max_attempts,
            window: Duration::seconds(window_seconds),
            buckets: Mutex::new(HashMap::new()),
        }
    }

    pub fn is_allowed(&self, key: &str) -> bool {
        let now = self.clock.now_utc();
        let cutoff = now - self.window;
        let mut guard = self.buckets.lock().expect("RateLimiter lock poisoned");
        let queue = guard.entry(key.to_string()).or_default();
        while let Some(front) = queue.front() {
            if *front <= cutoff {
                queue.pop_front();
            } else {
                break;
            }
        }
        queue.len() < self.max_attempts
    }

    pub fn record_failure(&self, key: &str) {
        let now = self.clock.now_utc();
        let cutoff = now - self.window;
        let mut guard = self.buckets.lock().expect("RateLimiter lock poisoned");
        let queue = guard.entry(key.to_string()).or_default();
        while let Some(front) = queue.front() {
            if *front <= cutoff {
                queue.pop_front();
            } else {
                break;
            }
        }
        queue.push_back(now);
    }
}

/// Generate a high-entropy single-use pairing code and store only its SHA-256 hash.
pub async fn issue_pairing_code(
    store: &Store,
    device_name: &str,
    role: DeviceRole,
    ttl_seconds: i64,
) -> Result<IssuedPairingCode, StoreError> {
    let trimmed_name = device_name.trim();
    if trimmed_name.is_empty() {
        return Err(StoreError::Validation(
            "device name must not be empty".to_string(),
        ));
    }
    if ttl_seconds <= 0 {
        return Err(StoreError::Validation(
            "ttl_seconds must be positive".to_string(),
        ));
    }

    let mut raw_bytes = [0u8; 16];
    OsRng.fill_bytes(&mut raw_bytes);
    let code = URL_SAFE_NO_PAD.encode(raw_bytes);
    let code_hash = sha256_hex(code.as_bytes());

    let id = Uuid::new_v4().to_string();
    let now = store.clock().now_utc();
    let expires_at = now + Duration::seconds(ttl_seconds);
    let created_str = format_utc(now);
    let expires_str = format_utc(expires_at);
    let name_owned = trimmed_name.to_string();
    let role_str = role.as_str().to_string();
    let id_clone = id.clone();

    store
        .conn()
        .call(move |c| {
            c.execute(
                "INSERT INTO pairing_codes (id, code_hash, device_name, role, created_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    &id_clone,
                    &code_hash,
                    &name_owned,
                    &role_str,
                    &created_str,
                    &expires_str,
                ],
            )?;
            Ok(())
        })
        .await?;

    Ok(IssuedPairingCode {
        id,
        code,
        device_name: trimmed_name.to_string(),
        role,
        expires_at,
    })
}

/// Atomically exchange a single-use pairing code for a revocable device session.
pub async fn exchange_pairing_code(
    store: &Store,
    raw_code: &str,
    expected_role: DeviceRole,
) -> Result<ExchangedSession, AuthError> {
    let trimmed = raw_code.trim();
    if trimmed.is_empty() {
        return Err(AuthError::InvalidCode);
    }

    let code_hash = sha256_hex(trimmed.as_bytes());
    let now = store.clock().now_utc();
    let now_str = format_utc(now);
    let expected_role_str = expected_role.as_str().to_string();

    let mut token_bytes = [0u8; 32];
    OsRng.fill_bytes(&mut token_bytes);
    let session_token = URL_SAFE_NO_PAD.encode(token_bytes);
    let session_token_hash = sha256_hex(session_token.as_bytes());
    let device_id = Uuid::new_v4().to_string();

    let device_id_clone = device_id.clone();
    let result = store
        .conn()
        .call(move |c| {
            let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let row: Option<(String, String, String, String, String, Option<String>)> = tx
                .query_row(
                    "SELECT id, code_hash, device_name, role, expires_at, used_at
                     FROM pairing_codes
                     WHERE code_hash = ?1",
                    [&code_hash],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                        ))
                    },
                )
                .optional()?;

            let Some((code_id, stored_hash, device_name, role_str, expires_str, used_at)) = row
            else {
                return Ok(None);
            };

            let hash_matches: bool = stored_hash.as_bytes().ct_eq(code_hash.as_bytes()).into();
            if !hash_matches {
                return Ok(None);
            }
            if used_at.is_some() {
                return Ok(None);
            }
            if role_str != expected_role_str {
                return Ok(None);
            }
            let expires_at =
                parse_utc(&expires_str).map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
            if expires_at <= now {
                return Ok(None);
            }

            tx.execute(
                "INSERT INTO devices (id, name, role, session_token_hash, created_at, revoked_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, NULL)",
                rusqlite::params![
                    &device_id_clone,
                    &device_name,
                    &role_str,
                    &session_token_hash,
                    &now_str,
                ],
            )?;

            tx.execute(
                "UPDATE pairing_codes
                 SET used_at = ?1, device_id = ?2
                 WHERE id = ?3 AND used_at IS NULL",
                rusqlite::params![&now_str, &device_id_clone, &code_id],
            )?;

            tx.commit()?;
            Ok(Some(device_name))
        })
        .await
        .map_err(map_tokio_rusqlite_store_error)?;

    match result {
        Some(device_name) => Ok(ExchangedSession {
            device_id,
            device_name,
            role: expected_role,
            session_token,
        }),
        None => Err(AuthError::InvalidCode),
    }
}

/// Look up an active (non-revoked) device by raw session token.
/// Always derives the role strictly from SQLite.
pub async fn verify_session_token(
    store: &Store,
    raw_token: &str,
) -> Result<Option<DeviceRecord>, StoreError> {
    let trimmed = raw_token.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let token_hash = sha256_hex(trimmed.as_bytes());
    let row: Option<(String, String, String, String, String, Option<String>)> = store
        .conn()
        .call(move |c| {
            c.query_row(
                "SELECT id, name, role, session_token_hash, created_at, revoked_at
                 FROM devices
                 WHERE session_token_hash = ?1 AND revoked_at IS NULL",
                [&token_hash],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .optional()
            .map_err(tokio_rusqlite::Error::from)
        })
        .await?;

    let Some((id, name, role_str, stored_hash, created_str, revoked_str)) = row else {
        return Ok(None);
    };

    let expected_hash = sha256_hex(trimmed.as_bytes());
    let matches: bool = stored_hash
        .as_bytes()
        .ct_eq(expected_hash.as_bytes())
        .into();
    if !matches || revoked_str.is_some() {
        return Ok(None);
    }

    Ok(Some(DeviceRecord {
        id,
        name,
        role: DeviceRole::from_db(&role_str)?,
        created_at: parse_utc(&created_str)?,
        revoked_at: None,
    }))
}

pub async fn is_device_active(store: &Store, device_id: &str) -> Result<bool, StoreError> {
    let id = device_id.to_string();
    let active: bool = store
        .conn()
        .call(move |c| {
            let exists: Option<i64> = c
                .query_row(
                    "SELECT 1 FROM devices WHERE id = ?1 AND revoked_at IS NULL",
                    [&id],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(exists.is_some())
        })
        .await?;
    Ok(active)
}

pub async fn list_devices(store: &Store) -> Result<Vec<DeviceRecord>, StoreError> {
    let rows: Vec<(String, String, String, String, Option<String>)> = store
        .conn()
        .call(|c| {
            let mut stmt = c.prepare(
                "SELECT id, name, role, created_at, revoked_at
                 FROM devices
                 ORDER BY created_at ASC",
            )?;
            let mapped = stmt.query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?;
            let mut out = Vec::new();
            for item in mapped {
                out.push(item?);
            }
            Ok(out)
        })
        .await?;

    let mut devices = Vec::with_capacity(rows.len());
    for (id, name, role_str, created_str, revoked_str) in rows {
        let revoked_at = match revoked_str {
            Some(s) => Some(parse_utc(&s)?),
            None => None,
        };
        devices.push(DeviceRecord {
            id,
            name,
            role: DeviceRole::from_db(&role_str)?,
            created_at: parse_utc(&created_str)?,
            revoked_at,
        });
    }
    Ok(devices)
}

pub async fn revoke_device(store: &Store, device_id: &str) -> Result<bool, StoreError> {
    let id = device_id.to_string();
    let now_str = format_utc(store.clock().now_utc());
    let updated: usize = store
        .conn()
        .call(move |c| {
            let n = c.execute(
                "UPDATE devices
                 SET revoked_at = COALESCE(revoked_at, ?1),
                     session_token_hash = NULL
                 WHERE id = ?2 AND revoked_at IS NULL",
                rusqlite::params![&now_str, &id],
            )?;
            Ok(n)
        })
        .await?;
    Ok(updated > 0)
}

/// Extract a named cookie value from the HTTP `Cookie` header(s).
pub fn extract_cookie(headers: &HeaderMap, cookie_name: &str) -> Option<String> {
    for val in headers.get_all(header::COOKIE) {
        if let Ok(raw) = val.to_str() {
            for part in raw.split(';') {
                let trimmed = part.trim();
                if let Some((k, v)) = trimmed.split_once('=') {
                    if k.trim() == cookie_name {
                        let val_trimmed = v.trim();
                        if !val_trimmed.is_empty() {
                            return Some(val_trimmed.to_string());
                        }
                    }
                }
            }
        }
    }
    None
}

pub fn build_session_cookie(cookie_name: &str, token: &str, secure: bool) -> String {
    if secure {
        format!("{cookie_name}={token}; HttpOnly; SameSite=Strict; Path=/; Secure")
    } else {
        format!("{cookie_name}={token}; HttpOnly; SameSite=Strict; Path=/")
    }
}

pub fn build_clear_cookie(cookie_name: &str, secure: bool) -> String {
    if secure {
        format!("{cookie_name}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0; Secure")
    } else {
        format!("{cookie_name}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0")
    }
}

/// Validate the `Origin` header against the listener's allowed origin set.
/// - On WebSocket upgrades (`required == true`), missing `Origin` is rejected with `403 Forbidden`.
/// - On mutating HTTP requests (`required == false`), if `Origin` is present it must match, else `403 Forbidden`.
pub fn validate_origin(
    headers: &HeaderMap,
    allowed_origins: &HashSet<String>,
    required: bool,
) -> Result<(), StatusCode> {
    match headers.get(header::ORIGIN) {
        None => {
            if required {
                Err(StatusCode::FORBIDDEN)
            } else {
                Ok(())
            }
        }
        Some(raw) => {
            let Ok(origin_str) = raw.to_str() else {
                return Err(StatusCode::FORBIDDEN);
            };
            let norm = normalize_origin(origin_str);
            if allowed_origins.contains(&norm) {
                Ok(())
            } else {
                Err(StatusCode::FORBIDDEN)
            }
        }
    }
}
