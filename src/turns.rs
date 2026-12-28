use crate::agent::{
    run_agent_turn, AgentModel, AgentOutcomeStatus, SessionMemory, DEFAULT_AGENT_DEADLINE_MS,
};
use crate::auth::DeviceRecord;
use crate::clock::Clock;
use crate::household::Household;
use crate::store::{
    format_utc, map_tokio_rusqlite_store_error, sha256_hex, OperationReceipt, Store, StoreError,
};
use crate::voice::{SttProvider, TtsProvider, VoiceError, ZeroizingAudio};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroize;

pub const AUDIO_CACHE_TTL_SECONDS: i64 = 300;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TurnTimingsMs {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stt_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tts_ms: Option<u64>,
    pub total_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnResponse {
    pub turn_id: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    pub response_text: String,
    pub receipts: Vec<OperationReceipt>,
    pub audio_available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_url: Option<String>,
    pub timings_ms: TurnTimingsMs,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StopTurnResponse {
    pub turn_id: String,
    pub status: String,
    pub receipts: Vec<OperationReceipt>,
}

#[derive(Debug, Error)]
pub enum TurnError {
    #[error("turn_id must not be empty")]
    InvalidTurnId,

    #[error("forbidden: turn belongs to another device")]
    Forbidden,

    #[error("turn not found")]
    NotFound,

    #[error("turn audio not available")]
    AudioNotFound,

    #[error("storage error: {0}")]
    Store(#[from] StoreError),
}

struct CachedAudio {
    bytes: Vec<u8>,
    created_at: DateTime<Utc>,
}

impl Drop for CachedAudio {
    fn drop(&mut self) {
        self.bytes.zeroize();
    }
}

pub struct TurnManager {
    clock: Arc<dyn Clock>,
    session_memory: SessionMemory,
    agent_deadline: Duration,
    active_tokens: Mutex<HashMap<(String, String), CancellationToken>>,
    audio_cache: Mutex<HashMap<(String, String), CachedAudio>>,
}

impl std::fmt::Debug for TurnManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnManager")
            .field("agent_deadline_ms", &self.agent_deadline.as_millis())
            .finish()
    }
}

impl TurnManager {
    pub fn new(clock: Arc<dyn Clock>, agent_deadline_ms: u64) -> Self {
        let deadline_ms = if agent_deadline_ms == 0 {
            DEFAULT_AGENT_DEADLINE_MS
        } else {
            agent_deadline_ms
        };
        Self {
            session_memory: SessionMemory::new(clock.clone()),
            clock,
            agent_deadline: Duration::from_millis(deadline_ms),
            active_tokens: Mutex::new(HashMap::new()),
            audio_cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn session_memory(&self) -> &SessionMemory {
        &self.session_memory
    }

    pub fn clear_device_session(&self, device_id: &str) {
        self.session_memory.clear_device(device_id);
    }

    /// Execute a typed turn (`POST /api/turns` with JSON).
    pub async fn execute_text_turn(
        &self,
        store: &Store,
        model: &Arc<dyn AgentModel>,
        runtime: &Household,
        caller: &DeviceRecord,
        turn_id: &str,
        text: &str,
    ) -> Result<TurnResponse, TurnError> {
        let turn_id = turn_id.trim();
        if turn_id.is_empty() {
            return Err(TurnError::InvalidTurnId);
        }

        let started_instant = Instant::now();
        let payload_hash = sha256_hex(format!("text:{}", text.trim()).as_bytes());

        let cancel = match self
            .start_or_get_turn(store, &caller.id, turn_id, &payload_hash)
            .await?
        {
            StartTurnResult::PreCanceled(resp) | StartTurnResult::Existing(resp) => {
                return Ok(resp)
            }
            StartTurnResult::Started(token) => token,
        };

        let agent_start = Instant::now();
        let outcome = run_agent_turn(
            model,
            runtime,
            &self.session_memory,
            caller,
            turn_id,
            text,
            self.agent_deadline,
            &cancel,
        )
        .await;
        let agent_ms = agent_start.elapsed().as_millis() as u64;
        let total_ms = started_instant.elapsed().as_millis() as u64;

        let stopped_in_db = is_turn_stopped(store, &caller.id, turn_id).await?;
        let final_status = if stopped_in_db
            || cancel.is_cancelled()
            || outcome.status == AgentOutcomeStatus::Canceled
        {
            "canceled"
        } else if outcome.status == AgentOutcomeStatus::Failed {
            "failed"
        } else {
            "completed"
        };

        let timings = TurnTimingsMs {
            stt_ms: None,
            agent_ms: Some(agent_ms),
            tts_ms: None,
            total_ms,
        };

        self.remove_active_token(&caller.id, turn_id);
        let stored_receipts = load_turn_receipts(store, &caller.id, turn_id).await?;
        let final_receipts = if !stored_receipts.is_empty() {
            stored_receipts
        } else {
            outcome.receipts
        };

        finalize_turn_in_db(
            store,
            &caller.id,
            turn_id,
            final_status,
            Some(text.trim()),
            &outcome.response_text,
            &timings,
        )
        .await?;

        tracing::info!(
            turn_id = %turn_id,
            status = final_status,
            agent_ms = agent_ms,
            total_ms = total_ms,
            receipt_count = final_receipts.len(),
            "completed text turn"
        );

        Ok(TurnResponse {
            turn_id: turn_id.to_string(),
            status: final_status.to_string(),
            transcript: Some(text.trim().to_string()),
            response_text: outcome.response_text,
            receipts: final_receipts,
            audio_available: false,
            audio_url: None,
            timings_ms: timings,
        })
    }

    /// Execute a spoken turn (`POST /api/turns` with `multipart/form-data` audio upload).
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_voice_turn(
        &self,
        store: &Store,
        model: &Arc<dyn AgentModel>,
        stt: &Arc<dyn SttProvider>,
        tts: &Arc<dyn TtsProvider>,
        runtime: &Household,
        caller: &DeviceRecord,
        turn_id: &str,
        mut audio: ZeroizingAudio,
    ) -> Result<TurnResponse, TurnError> {
        let turn_id = turn_id.trim();
        if turn_id.is_empty() {
            audio.clear_and_zero();
            return Err(TurnError::InvalidTurnId);
        }

        let started_instant = Instant::now();
        let payload_hash = {
            let mut h = Vec::with_capacity(6 + audio.len());
            h.extend_from_slice(b"audio:");
            h.extend_from_slice(audio.as_slice());
            let hex = sha256_hex(&h);
            h.zeroize();
            hex
        };

        let cancel = match self
            .start_or_get_turn(store, &caller.id, turn_id, &payload_hash)
            .await?
        {
            StartTurnResult::PreCanceled(resp) | StartTurnResult::Existing(resp) => {
                audio.clear_and_zero();
                return Ok(resp);
            }
            StartTurnResult::Started(token) => token,
        };

        // 1. Check cancellation BEFORE transcription.
        if cancel.is_cancelled() || is_turn_stopped(store, &caller.id, turn_id).await? {
            audio.clear_and_zero();
            return self
                .finalize_canceled_turn(store, &caller.id, turn_id, None, started_instant, None)
                .await;
        }

        // 2. Transcribe audio and IMMEDIATELY zeroize raw audio buffer.
        let stt_start = Instant::now();
        let stt_result = stt
            .transcribe(audio.as_slice(), &audio.mime_type, &cancel)
            .await;
        audio.clear_and_zero();
        let stt_ms = stt_start.elapsed().as_millis() as u64;

        // 3. Check cancellation AFTER transcription (before invoking agent!).
        if cancel.is_cancelled() || is_turn_stopped(store, &caller.id, turn_id).await? {
            return self
                .finalize_canceled_turn(
                    store,
                    &caller.id,
                    turn_id,
                    None,
                    started_instant,
                    Some(stt_ms),
                )
                .await;
        }

        let transcript = match stt_result {
            Ok(txt) => txt.trim().to_string(),
            Err(VoiceError::Canceled) => {
                return self
                    .finalize_canceled_turn(
                        store,
                        &caller.id,
                        turn_id,
                        None,
                        started_instant,
                        Some(stt_ms),
                    )
                    .await;
            }
            Err(VoiceError::RateLimited(_)) => {
                let msg = "Speech transcription is currently rate-limited. Please try again shortly or use direct list controls.";
                let timings = TurnTimingsMs {
                    stt_ms: Some(stt_ms),
                    agent_ms: None,
                    tts_ms: None,
                    total_ms: started_instant.elapsed().as_millis() as u64,
                };
                self.remove_active_token(&caller.id, turn_id);
                finalize_turn_in_db(store, &caller.id, turn_id, "failed", None, msg, &timings)
                    .await?;
                return Ok(TurnResponse {
                    turn_id: turn_id.to_string(),
                    status: "failed".to_string(),
                    transcript: None,
                    response_text: msg.to_string(),
                    receipts: Vec::new(),
                    audio_available: false,
                    audio_url: None,
                    timings_ms: timings,
                });
            }
            Err(VoiceError::ProviderUnavailable(_) | VoiceError::InvalidAudio(_)) => {
                let msg = "Speech transcription is currently unavailable. Direct list controls remain available.";
                let timings = TurnTimingsMs {
                    stt_ms: Some(stt_ms),
                    agent_ms: None,
                    tts_ms: None,
                    total_ms: started_instant.elapsed().as_millis() as u64,
                };
                self.remove_active_token(&caller.id, turn_id);
                finalize_turn_in_db(store, &caller.id, turn_id, "failed", None, msg, &timings)
                    .await?;
                return Ok(TurnResponse {
                    turn_id: turn_id.to_string(),
                    status: "failed".to_string(),
                    transcript: None,
                    response_text: msg.to_string(),
                    receipts: Vec::new(),
                    audio_available: false,
                    audio_url: None,
                    timings_ms: timings,
                });
            }
        };

        // 4. Empty / silent transcript -> skip agent cleanly with zero writes.
        if transcript.is_empty() {
            let msg = "I didn't hear anything.";
            let timings = TurnTimingsMs {
                stt_ms: Some(stt_ms),
                agent_ms: Some(0),
                tts_ms: None,
                total_ms: started_instant.elapsed().as_millis() as u64,
            };
            self.remove_active_token(&caller.id, turn_id);
            finalize_turn_in_db(
                store,
                &caller.id,
                turn_id,
                "completed",
                Some(""),
                msg,
                &timings,
            )
            .await?;
            return Ok(TurnResponse {
                turn_id: turn_id.to_string(),
                status: "completed".to_string(),
                transcript: Some(String::new()),
                response_text: msg.to_string(),
                receipts: Vec::new(),
                audio_available: false,
                audio_url: None,
                timings_ms: timings,
            });
        }

        // 5. Run bounded agent loop.
        let agent_start = Instant::now();
        let outcome = run_agent_turn(
            model,
            runtime,
            &self.session_memory,
            caller,
            turn_id,
            &transcript,
            self.agent_deadline,
            &cancel,
        )
        .await;
        let agent_ms = agent_start.elapsed().as_millis() as u64;

        let stopped_after_agent =
            cancel.is_cancelled() || is_turn_stopped(store, &caller.id, turn_id).await?;
        if stopped_after_agent || outcome.status == AgentOutcomeStatus::Canceled {
            let timings = TurnTimingsMs {
                stt_ms: Some(stt_ms),
                agent_ms: Some(agent_ms),
                tts_ms: None,
                total_ms: started_instant.elapsed().as_millis() as u64,
            };
            self.remove_active_token(&caller.id, turn_id);
            self.delete_audio(&caller.id, turn_id);
            let stored_receipts = load_turn_receipts(store, &caller.id, turn_id).await?;
            let final_receipts = if !stored_receipts.is_empty() {
                stored_receipts
            } else {
                outcome.receipts
            };
            finalize_turn_in_db(
                store,
                &caller.id,
                turn_id,
                "canceled",
                Some(&transcript),
                &outcome.response_text,
                &timings,
            )
            .await?;
            return Ok(TurnResponse {
                turn_id: turn_id.to_string(),
                status: "canceled".to_string(),
                transcript: Some(transcript),
                response_text: outcome.response_text,
                receipts: final_receipts,
                audio_available: false,
                audio_url: None,
                timings_ms: timings,
            });
        }

        // 6. Synthesize brief spoken confirmation via TTS (unless failed or canceled).
        let mut tts_ms: Option<u64> = None;
        let mut audio_available = false;
        let mut audio_url: Option<String> = None;
        let mut canceled_during_tts = false;

        if !outcome.response_text.trim().is_empty() {
            let tts_start = Instant::now();
            let tts_res = tts.synthesize(&outcome.response_text, &cancel).await;
            tts_ms = Some(tts_start.elapsed().as_millis() as u64);

            let stopped_after_tts =
                cancel.is_cancelled() || is_turn_stopped(store, &caller.id, turn_id).await?;

            match tts_res {
                Ok(mut mp3_bytes) => {
                    if stopped_after_tts {
                        mp3_bytes.zeroize();
                        canceled_during_tts = true;
                    } else if !mp3_bytes.is_empty() {
                        self.store_audio(&caller.id, turn_id, mp3_bytes);
                        audio_available = true;
                        audio_url = Some(format!("/api/turns/{turn_id}/audio"));
                    }
                }
                Err(VoiceError::Canceled) => {
                    canceled_during_tts = true;
                }
                Err(err) => {
                    // Graceful degradation: committed list writes & text receipt remain intact.
                    tracing::warn!(turn_id = %turn_id, error = %err, "TTS synthesis failed; returning text receipt");
                }
            }
        }

        let total_ms = started_instant.elapsed().as_millis() as u64;
        let timings = TurnTimingsMs {
            stt_ms: Some(stt_ms),
            agent_ms: Some(agent_ms),
            tts_ms,
            total_ms,
        };

        let final_status = if canceled_during_tts {
            "canceled"
        } else if outcome.status == AgentOutcomeStatus::Failed {
            "failed"
        } else {
            "completed"
        };

        self.remove_active_token(&caller.id, turn_id);
        if final_status == "canceled" {
            self.delete_audio(&caller.id, turn_id);
            audio_available = false;
            audio_url = None;
        }

        let stored_receipts = load_turn_receipts(store, &caller.id, turn_id).await?;
        let final_receipts = if !stored_receipts.is_empty() {
            stored_receipts
        } else {
            outcome.receipts
        };

        finalize_turn_in_db(
            store,
            &caller.id,
            turn_id,
            final_status,
            Some(&transcript),
            &outcome.response_text,
            &timings,
        )
        .await?;

        tracing::info!(
            turn_id = %turn_id,
            status = final_status,
            stt_ms = stt_ms,
            agent_ms = agent_ms,
            tts_ms = tts_ms.unwrap_or(0),
            total_ms = total_ms,
            receipt_count = final_receipts.len(),
            audio_available = audio_available,
            "completed voice turn"
        );

        Ok(TurnResponse {
            turn_id: turn_id.to_string(),
            status: final_status.to_string(),
            transcript: Some(transcript),
            response_text: outcome.response_text,
            receipts: final_receipts,
            audio_available,
            audio_url,
            timings_ms: timings,
        })
    }

    /// Cancel an active turn OR record a pre-upload stop for `(device_id, turn_id)`.
    /// Immediately clears any cached playback audio and returns any already-committed receipts.
    pub async fn stop_turn(
        &self,
        store: &Store,
        device_id: &str,
        turn_id: &str,
    ) -> Result<StopTurnResponse, TurnError> {
        let turn_id = turn_id.trim();
        if turn_id.is_empty() {
            return Err(TurnError::InvalidTurnId);
        }

        // Cancel in-flight token immediately and delete any cached playback audio.
        if let Some(token) = self.remove_active_token(device_id, turn_id) {
            token.cancel();
        }
        self.delete_audio(device_id, turn_id);

        let dev_owned = device_id.to_string();
        let tid_owned = turn_id.to_string();
        let now_str = format_utc(self.clock.now_utc());

        let receipts = store
            .conn()
            .call(move |c| {
                let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                tx.execute(
                    "INSERT OR IGNORE INTO turn_stops (device_id, turn_id, stopped_at)
                     VALUES (?1, ?2, ?3)",
                    rusqlite::params![&dev_owned, &tid_owned, &now_str],
                )?;

                tx.execute(
                    "UPDATE turns
                     SET status = 'canceled', updated_at = ?1
                     WHERE device_id = ?2 AND turn_id = ?3 AND status IN ('pending', 'running')",
                    rusqlite::params![&now_str, &dev_owned, &tid_owned],
                )?;

                let receipts = load_turn_receipts_tx(&tx, &dev_owned, &tid_owned)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                tx.commit()?;
                Ok(receipts)
            })
            .await
            .map_err(map_tokio_rusqlite_store_error)?;

        Ok(StopTurnResponse {
            turn_id: turn_id.to_string(),
            status: "canceled".to_string(),
            receipts,
        })
    }

    /// Retrieve a turn by ID. Strictly enforces caller isolation: another device gets `Forbidden` (403).
    pub async fn get_turn(
        &self,
        store: &Store,
        requesting_device_id: &str,
        turn_id: &str,
    ) -> Result<TurnResponse, TurnError> {
        let req_dev = requesting_device_id.to_string();
        let tid = turn_id.trim().to_string();
        if tid.is_empty() {
            return Err(TurnError::NotFound);
        }

        let loaded = store
            .conn()
            .call(move |c| {
                let tx = c.transaction()?;
                let own_row = load_turn_row_tx(&tx, &req_dev, &tid)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                if let Some(row) = own_row {
                    let receipts = load_turn_receipts_tx(&tx, &req_dev, &tid)
                        .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                    return Ok(LookupTurnResult::Owned(row, receipts));
                }

                let exists_other: Option<i64> = tx
                    .query_row(
                        "SELECT 1 FROM turns WHERE turn_id = ?1 LIMIT 1",
                        [&tid],
                        |r| r.get(0),
                    )
                    .optional()?;
                if exists_other.is_some() {
                    Ok(LookupTurnResult::OtherDevice)
                } else {
                    Ok(LookupTurnResult::NotFound)
                }
            })
            .await
            .map_err(map_tokio_rusqlite_store_error)?;

        match loaded {
            LookupTurnResult::Owned(row, receipts) => {
                let has_audio = self.has_audio(requesting_device_id, turn_id)
                    && !is_turn_stopped(store, requesting_device_id, turn_id).await?;
                Ok(row.into_response(receipts, has_audio))
            }
            LookupTurnResult::OtherDevice => Err(TurnError::Forbidden),
            LookupTurnResult::NotFound => Err(TurnError::NotFound),
        }
    }

    /// Retrieve cached MP3 playback audio for a turn. Enforces device isolation (403) and Stop hygiene (404).
    pub async fn get_turn_audio(
        &self,
        store: &Store,
        requesting_device_id: &str,
        turn_id: &str,
    ) -> Result<Vec<u8>, TurnError> {
        // Verify ownership first (403 for other devices, 404 for unknown turns).
        let _turn = self.get_turn(store, requesting_device_id, turn_id).await?;

        if is_turn_stopped(store, requesting_device_id, turn_id).await? {
            self.delete_audio(requesting_device_id, turn_id);
            return Err(TurnError::AudioNotFound);
        }

        let now = self.clock.now_utc();
        let ttl = ChronoDuration::seconds(AUDIO_CACHE_TTL_SECONDS);
        let mut guard = self.audio_cache.lock().expect("audio_cache lock poisoned");
        guard.retain(|_, v| now - v.created_at <= ttl);
        match guard.get(&(requesting_device_id.to_string(), turn_id.to_string())) {
            Some(entry) if !entry.bytes.is_empty() => Ok(entry.bytes.clone()),
            _ => Err(TurnError::AudioNotFound),
        }
    }

    async fn start_or_get_turn(
        &self,
        store: &Store,
        device_id: &str,
        turn_id: &str,
        payload_hash: &str,
    ) -> Result<StartTurnResult, TurnError> {
        let dev = device_id.to_string();
        let tid = turn_id.to_string();
        let hash = payload_hash.to_string();
        let now_str = format_utc(self.clock.now_utc());

        let db_res = store
            .conn()
            .call(move |c| {
                let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

                // 1. Check if Stop arrived BEFORE upload!
                let pre_stopped: Option<String> = tx
                    .query_row(
                        "SELECT stopped_at FROM turn_stops WHERE device_id = ?1 AND turn_id = ?2",
                        rusqlite::params![&dev, &tid],
                        |r| r.get(0),
                    )
                    .optional()?;

                if pre_stopped.is_some() {
                    let existing = load_turn_row_tx(&tx, &dev, &tid)
                        .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                    if existing.is_none() {
                        let timings_json =
                            serde_json::to_string(&TurnTimingsMs::default()).unwrap_or_default();
                        tx.execute(
                            "INSERT INTO turns (
                                turn_id, device_id, status, transcript, response_text,
                                payload_hash, timings_json, created_at, updated_at
                             ) VALUES (?1, ?2, 'canceled', NULL, 'Canceled.', ?3, ?4, ?5, ?5)",
                            rusqlite::params![&tid, &dev, &hash, &timings_json, &now_str],
                        )?;
                    }
                    let row = load_turn_row_tx(&tx, &dev, &tid)
                        .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?
                        .expect("turn row just ensured");
                    let receipts = load_turn_receipts_tx(&tx, &dev, &tid)
                        .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                    tx.commit()?;
                    return Ok(DbStartTurn::PreCanceled(row, receipts));
                }

                // 2. Check if turn already exists (idempotent retry or 409 conflict on payload mismatch).
                if let Some(existing_row) = load_turn_row_tx(&tx, &dev, &tid)
                    .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?
                {
                    if let Some(existing_hash) = existing_row.payload_hash.as_deref() {
                        if !existing_hash.is_empty() && existing_hash != hash {
                            return Err(tokio_rusqlite::Error::Other(Box::new(
                                StoreError::IdempotencyConflict,
                            )));
                        }
                    }
                    let receipts = load_turn_receipts_tx(&tx, &dev, &tid)
                        .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
                    tx.commit()?;
                    return Ok(DbStartTurn::Existing(existing_row, receipts));
                }

                // 3. Persist new turn BEFORE any STT/LLM/tool dispatch.
                let timings_json =
                    serde_json::to_string(&TurnTimingsMs::default()).unwrap_or_default();
                tx.execute(
                    "INSERT INTO turns (
                        turn_id, device_id, status, transcript, response_text,
                        payload_hash, timings_json, created_at, updated_at
                     ) VALUES (?1, ?2, 'running', NULL, NULL, ?3, ?4, ?5, ?5)",
                    rusqlite::params![&tid, &dev, &hash, &timings_json, &now_str],
                )?;
                tx.commit()?;
                Ok(DbStartTurn::Started)
            })
            .await
            .map_err(map_tokio_rusqlite_store_error)?;

        match db_res {
            DbStartTurn::PreCanceled(row, receipts) => Ok(StartTurnResult::PreCanceled(
                row.into_response(receipts, false),
            )),
            DbStartTurn::Existing(row, receipts) => {
                let has_audio = self.has_audio(device_id, turn_id)
                    && !is_turn_stopped(store, device_id, turn_id).await?;
                Ok(StartTurnResult::Existing(
                    row.into_response(receipts, has_audio),
                ))
            }
            DbStartTurn::Started => {
                let token = CancellationToken::new();
                self.active_tokens
                    .lock()
                    .expect("active_tokens lock poisoned")
                    .insert((device_id.to_string(), turn_id.to_string()), token.clone());
                Ok(StartTurnResult::Started(token))
            }
        }
    }

    async fn finalize_canceled_turn(
        &self,
        store: &Store,
        device_id: &str,
        turn_id: &str,
        transcript: Option<&str>,
        started_instant: Instant,
        stt_ms: Option<u64>,
    ) -> Result<TurnResponse, TurnError> {
        let timings = TurnTimingsMs {
            stt_ms,
            agent_ms: None,
            tts_ms: None,
            total_ms: started_instant.elapsed().as_millis() as u64,
        };
        self.remove_active_token(device_id, turn_id);
        self.delete_audio(device_id, turn_id);
        let receipts = load_turn_receipts(store, device_id, turn_id).await?;
        let msg = "Canceled.".to_string();
        finalize_turn_in_db(
            store, device_id, turn_id, "canceled", transcript, &msg, &timings,
        )
        .await?;
        Ok(TurnResponse {
            turn_id: turn_id.to_string(),
            status: "canceled".to_string(),
            transcript: transcript.map(ToString::to_string),
            response_text: msg,
            receipts,
            audio_available: false,
            audio_url: None,
            timings_ms: timings,
        })
    }

    fn remove_active_token(&self, device_id: &str, turn_id: &str) -> Option<CancellationToken> {
        self.active_tokens
            .lock()
            .expect("active_tokens lock poisoned")
            .remove(&(device_id.to_string(), turn_id.to_string()))
    }

    fn store_audio(&self, device_id: &str, turn_id: &str, bytes: Vec<u8>) {
        let now = self.clock.now_utc();
        let ttl = ChronoDuration::seconds(AUDIO_CACHE_TTL_SECONDS);
        let mut guard = self.audio_cache.lock().expect("audio_cache lock poisoned");
        guard.retain(|_, v| now - v.created_at <= ttl);
        guard.insert(
            (device_id.to_string(), turn_id.to_string()),
            CachedAudio {
                bytes,
                created_at: now,
            },
        );
    }

    fn delete_audio(&self, device_id: &str, turn_id: &str) {
        let mut guard = self.audio_cache.lock().expect("audio_cache lock poisoned");
        if let Some(mut removed) = guard.remove(&(device_id.to_string(), turn_id.to_string())) {
            removed.bytes.zeroize();
        }
    }

    fn has_audio(&self, device_id: &str, turn_id: &str) -> bool {
        let now = self.clock.now_utc();
        let ttl = ChronoDuration::seconds(AUDIO_CACHE_TTL_SECONDS);
        let mut guard = self.audio_cache.lock().expect("audio_cache lock poisoned");
        guard.retain(|_, v| now - v.created_at <= ttl);
        guard
            .get(&(device_id.to_string(), turn_id.to_string()))
            .map(|a| !a.bytes.is_empty())
            .unwrap_or(false)
    }
}

enum StartTurnResult {
    PreCanceled(TurnResponse),
    Existing(TurnResponse),
    Started(CancellationToken),
}

enum DbStartTurn {
    PreCanceled(TurnRow, Vec<OperationReceipt>),
    Existing(TurnRow, Vec<OperationReceipt>),
    Started,
}

enum LookupTurnResult {
    Owned(TurnRow, Vec<OperationReceipt>),
    OtherDevice,
    NotFound,
}

struct TurnRow {
    turn_id: String,
    status: String,
    transcript: Option<String>,
    response_text: Option<String>,
    payload_hash: Option<String>,
    timings_json: Option<String>,
}

impl TurnRow {
    fn into_response(self, receipts: Vec<OperationReceipt>, audio_available: bool) -> TurnResponse {
        let timings_ms: TurnTimingsMs = self
            .timings_json
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        let audio_url = if audio_available {
            Some(format!("/api/turns/{}/audio", self.turn_id))
        } else {
            None
        };
        let response_text = match self.response_text {
            Some(text) if !text.trim().is_empty() => text,
            _ if self.status == "interrupted" => {
                "This request was interrupted when the service restarted. Any completed actions are shown above; please retry only missing work.".to_string()
            }
            _ => String::new(),
        };
        TurnResponse {
            turn_id: self.turn_id,
            status: self.status,
            transcript: self.transcript,
            response_text,
            receipts,
            audio_available,
            audio_url,
            timings_ms,
        }
    }
}

fn load_turn_row_tx(
    tx: &rusqlite::Transaction<'_>,
    device_id: &str,
    turn_id: &str,
) -> Result<Option<TurnRow>, StoreError> {
    let row = tx
        .query_row(
            "SELECT turn_id, status, transcript, response_text, payload_hash, timings_json
             FROM turns
             WHERE device_id = ?1 AND turn_id = ?2",
            rusqlite::params![device_id, turn_id],
            |r| {
                Ok(TurnRow {
                    turn_id: r.get(0)?,
                    status: r.get(1)?,
                    transcript: r.get(2)?,
                    response_text: r.get(3)?,
                    payload_hash: r.get(4)?,
                    timings_json: r.get(5)?,
                })
            },
        )
        .optional()?;
    Ok(row)
}

fn load_turn_receipts_tx(
    tx: &rusqlite::Transaction<'_>,
    device_id: &str,
    turn_id: &str,
) -> Result<Vec<OperationReceipt>, StoreError> {
    let mut stmt = tx.prepare(
        "SELECT receipt_json
         FROM operation_receipts
         WHERE caller_device_id = ?1 AND turn_id = ?2
         ORDER BY rowid ASC",
    )?;
    let rows = stmt.query_map(rusqlite::params![device_id, turn_id], |r| {
        r.get::<_, String>(0)
    })?;
    let mut out = Vec::new();
    for r in rows {
        let json_str = r?;
        let receipt: OperationReceipt = serde_json::from_str(&json_str)
            .map_err(|e| StoreError::Db(format!("corrupt receipt json: {e}")))?;
        out.push(receipt);
    }
    Ok(out)
}

async fn load_turn_receipts(
    store: &Store,
    device_id: &str,
    turn_id: &str,
) -> Result<Vec<OperationReceipt>, StoreError> {
    let dev = device_id.to_string();
    let tid = turn_id.to_string();
    store
        .conn()
        .call(move |c| {
            let tx = c.transaction()?;
            let res = load_turn_receipts_tx(&tx, &dev, &tid)
                .map_err(|e| tokio_rusqlite::Error::Other(Box::new(e)))?;
            Ok(res)
        })
        .await
        .map_err(map_tokio_rusqlite_store_error)
}

async fn is_turn_stopped(
    store: &Store,
    device_id: &str,
    turn_id: &str,
) -> Result<bool, StoreError> {
    let dev = device_id.to_string();
    let tid = turn_id.to_string();
    store
        .conn()
        .call(move |c| {
            let found: Option<i64> = c
                .query_row(
                    "SELECT 1 FROM turn_stops WHERE device_id = ?1 AND turn_id = ?2",
                    rusqlite::params![&dev, &tid],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(found.is_some())
        })
        .await
        .map_err(map_tokio_rusqlite_store_error)
}

async fn finalize_turn_in_db(
    store: &Store,
    device_id: &str,
    turn_id: &str,
    status: &str,
    transcript: Option<&str>,
    response_text: &str,
    timings: &TurnTimingsMs,
) -> Result<(), StoreError> {
    let dev = device_id.to_string();
    let tid = turn_id.to_string();
    let st = status.to_string();
    let tr = transcript.map(ToString::to_string);
    let resp = response_text.to_string();
    let timings_json = serde_json::to_string(timings).unwrap_or_default();
    let now_str = format_utc(store.clock().now_utc());

    store
        .conn()
        .call(move |c| {
            c.execute(
                "UPDATE turns
                 SET status = ?1,
                     transcript = COALESCE(?2, transcript),
                     response_text = ?3,
                     timings_json = ?4,
                     updated_at = ?5
                 WHERE device_id = ?6 AND turn_id = ?7",
                rusqlite::params![&st, &tr, &resp, &timings_json, &now_str, &dev, &tid],
            )?;
            Ok(())
        })
        .await
        .map_err(map_tokio_rusqlite_store_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{
        AgentModelError, ModelStepOutput, ProposedToolCall, ScriptedModel, ScriptedSequenceModel,
    };
    use crate::auth::{self, DeviceRole};
    use crate::clock::FakeClock;
    use crate::display::DisplayHub;
    use crate::groceries;
    use crate::household::ControllerHub;
    use crate::voice::{FakeSttProvider, FakeTtsProvider};
    use chrono::TimeZone;
    use tempfile::TempDir;

    async fn setup_in_process() -> (
        TempDir,
        Arc<FakeClock>,
        Store,
        Household,
        Arc<TurnManager>,
        DeviceRecord,
        DeviceRecord,
    ) {
        let tmp = TempDir::new().unwrap();
        let clock = Arc::new(FakeClock::new(
            Utc.with_ymd_and_hms(2026, 12, 19, 17, 0, 0).unwrap(),
        ));
        let store = Store::open(tmp.path().join("turns.sqlite"), clock.clone())
            .await
            .unwrap();
        let c1 = auth::issue_pairing_code(&store, "Phone A", DeviceRole::Controller, 300)
            .await
            .unwrap();
        let s1 = auth::exchange_pairing_code(&store, &c1.code, DeviceRole::Controller)
            .await
            .unwrap();
        let d1 = auth::verify_session_token(&store, &s1.session_token)
            .await
            .unwrap()
            .unwrap();

        let c2 = auth::issue_pairing_code(&store, "Phone B", DeviceRole::Controller, 300)
            .await
            .unwrap();
        let s2 = auth::exchange_pairing_code(&store, &c2.code, DeviceRole::Controller)
            .await
            .unwrap();
        let d2 = auth::verify_session_token(&store, &s2.session_token)
            .await
            .unwrap()
            .unwrap();

        let runtime = Household {
            store: store.clone(),
            display: Arc::new(DisplayHub::new(clock.clone(), 500)),
            controller_hub: Arc::new(ControllerHub::new()),
            home_client: None,
            vacuum: None,
            timezone: "America/Los_Angeles".to_string(),
        };
        let tm = Arc::new(TurnManager::new(clock.clone(), 5000));
        (tmp, clock, store, runtime, tm, d1, d2)
    }

    #[tokio::test]
    async fn text_turn_add_and_show_missing_display_session_isolation_and_retry() {
        let (_tmp, _clock, store, runtime, tm, d1, d2) = setup_in_process().await;
        let model: Arc<dyn AgentModel> = Arc::new(ScriptedModel::new());

        let resp = tm
            .execute_text_turn(
                &store,
                &model,
                &runtime,
                &d1,
                "turn-1",
                "Add coffee to groceries and show the list",
            )
            .await
            .unwrap();
        assert_eq!(resp.status, "completed");
        assert_eq!(
            resp.response_text,
            "Coffee is on the list. The Mac display isn't ready."
        );
        assert_eq!(resp.receipts.len(), 2);

        // Retry same turn_id returns exact stored receipts without adding again.
        let replay = tm
            .execute_text_turn(
                &store,
                &model,
                &runtime,
                &d1,
                "turn-1",
                "Add coffee to groceries and show the list",
            )
            .await
            .unwrap();
        assert_eq!(replay.receipts[0].receipt_id, resp.receipts[0].receipt_id);
        assert_eq!(
            groceries::list_groceries(&store).await.unwrap().items.len(),
            1
        );

        // Cross-device GET returns Forbidden.
        assert!(matches!(
            tm.get_turn(&store, &d2.id, "turn-1").await,
            Err(TurnError::Forbidden)
        ));

        // Device 2 saying "Show that" does NOT inherit Device 1's session topic.
        let d2_show = tm
            .execute_text_turn(&store, &model, &runtime, &d2, "turn-2", "Show that")
            .await
            .unwrap();
        assert!(d2_show.receipts.is_empty());
        assert!(d2_show.response_text.contains("What would you like"));
    }

    #[tokio::test]
    async fn pre_upload_stop_and_fault_recovery_in_process() {
        let (_tmp, _clock, store, runtime, tm, d1, _d2) = setup_in_process().await;
        let stt: Arc<dyn SttProvider> = Arc::new(FakeSttProvider::new());
        let tts: Arc<dyn TtsProvider> = Arc::new(FakeTtsProvider::new());

        // Pre-upload stop prevents delayed upload from executing anything.
        let stopped = tm.stop_turn(&store, &d1.id, "turn-pre-stop").await.unwrap();
        assert_eq!(stopped.status, "canceled");

        let model: Arc<dyn AgentModel> = Arc::new(ScriptedModel::new());
        let delayed = tm
            .execute_voice_turn(
                &store,
                &model,
                &stt,
                &tts,
                &runtime,
                &d1,
                "turn-pre-stop",
                ZeroizingAudio::new(b"FAKE_TEXT:Add coffee".to_vec(), "audio/webm"),
            )
            .await
            .unwrap();
        assert_eq!(delayed.status, "canceled");
        assert!(delayed.receipts.is_empty());
        assert!(groceries::list_groceries(&store)
            .await
            .unwrap()
            .items
            .is_empty());

        // Model failure right after write commit preserves committed receipt.
        let flaky: Arc<dyn AgentModel> = Arc::new(ScriptedSequenceModel::new(vec![
            Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
                call_id: "c1".to_string(),
                name: "groceries_add".to_string(),
                raw_arguments: r#"{"name":"Tea"}"#.to_string(),
            }])),
            Err(AgentModelError::Provider("simulated crash".to_string())),
        ]));
        let recovered = tm
            .execute_text_turn(&store, &flaky, &runtime, &d1, "turn-flaky", "Add tea")
            .await
            .unwrap();
        assert_eq!(recovered.status, "completed");
        assert_eq!(recovered.receipts.len(), 1);
        assert!(recovered.response_text.contains("Tea"));
    }
}
