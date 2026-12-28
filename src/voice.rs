use crate::config::{Config, Profile};
use async_trait::async_trait;
use futures_util::StreamExt;
use reqwest::multipart::{Form, Part};
use serde::Deserialize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use thiserror::Error;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroize;

pub const ELEVENLABS_DEFAULT_BASE_URL: &str = "https://api.elevenlabs.io";
pub const ELEVENLABS_STT_MODEL_ID: &str = "scribe_v1";
pub const ELEVENLABS_TTS_MODEL_ID: &str = "eleven_turbo_v2_5";
pub const ELEVENLABS_DEFAULT_VOICE_ID: &str = "21m00Tcm4TlvDq8ikWAM";

/// Transient audio byte buffer that zeroes its backing memory on drop and on explicit clear.
pub struct ZeroizingAudio {
    bytes: Vec<u8>,
    pub mime_type: String,
}

impl ZeroizingAudio {
    pub fn new(bytes: Vec<u8>, mime_type: impl Into<String>) -> Self {
        Self {
            bytes,
            mime_type: mime_type.into(),
        }
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.bytes
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Explicitly overwrite and release audio bytes immediately after transcription.
    pub fn clear_and_zero(&mut self) {
        self.bytes.zeroize();
        self.bytes.clear();
        self.bytes.shrink_to_fit();
    }
}

impl Drop for ZeroizingAudio {
    fn drop(&mut self) {
        self.bytes.zeroize();
    }
}

impl std::fmt::Debug for ZeroizingAudio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ZeroizingAudio")
            .field("len", &self.bytes.len())
            .field("mime_type", &self.mime_type)
            .finish()
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum VoiceError {
    #[error("speech provider rate-limited the request: {0}")]
    RateLimited(String),

    #[error("speech provider unavailable: {0}")]
    ProviderUnavailable(String),

    #[error("invalid audio input: {0}")]
    InvalidAudio(String),

    #[error("voice operation canceled")]
    Canceled,
}

#[async_trait]
pub trait SttProvider: Send + Sync + std::fmt::Debug {
    async fn transcribe(
        &self,
        audio: &[u8],
        mime_type: &str,
        cancel: &CancellationToken,
    ) -> Result<String, VoiceError>;
}

#[async_trait]
pub trait TtsProvider: Send + Sync + std::fmt::Debug {
    async fn synthesize(
        &self,
        text: &str,
        cancel: &CancellationToken,
    ) -> Result<Vec<u8>, VoiceError>;
}

// ---------------------------------------------------------------------------
// Deterministic Fake Providers (dev profile & automated tests)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum FakeVoiceBehavior {
    Normal,
    ForceError(VoiceError),
    OverrideText(String),
}

#[derive(Debug)]
pub struct FakeSttProvider {
    delay: Mutex<Duration>,
    behavior: Mutex<FakeVoiceBehavior>,
    calls: AtomicUsize,
}

impl Default for FakeSttProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeSttProvider {
    pub fn new() -> Self {
        Self {
            delay: Mutex::new(Duration::ZERO),
            behavior: Mutex::new(FakeVoiceBehavior::Normal),
            calls: AtomicUsize::new(0),
        }
    }

    pub fn with_delay(self, delay: Duration) -> Self {
        *self.delay.lock().expect("FakeSttProvider delay lock") = delay;
        self
    }

    pub fn with_error(self, err: VoiceError) -> Self {
        *self.behavior.lock().expect("FakeSttProvider behavior lock") =
            FakeVoiceBehavior::ForceError(err);
        self
    }

    pub fn set_delay(&self, delay: Duration) {
        *self.delay.lock().expect("FakeSttProvider delay lock") = delay;
    }

    pub fn set_behavior(&self, behavior: FakeVoiceBehavior) {
        *self.behavior.lock().expect("FakeSttProvider behavior lock") = behavior;
    }

    pub fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl SttProvider for FakeSttProvider {
    async fn transcribe(
        &self,
        audio: &[u8],
        _mime_type: &str,
        cancel: &CancellationToken,
    ) -> Result<String, VoiceError> {
        if cancel.is_cancelled() {
            return Err(VoiceError::Canceled);
        }
        self.calls.fetch_add(1, Ordering::SeqCst);

        let delay = *self.delay.lock().expect("FakeSttProvider delay lock");
        if !delay.is_zero() {
            tokio::select! {
                _ = cancel.cancelled() => return Err(VoiceError::Canceled),
                _ = tokio::time::sleep(delay) => {}
            }
        }
        if cancel.is_cancelled() {
            return Err(VoiceError::Canceled);
        }

        let behavior = self
            .behavior
            .lock()
            .expect("FakeSttProvider behavior lock")
            .clone();
        match behavior {
            FakeVoiceBehavior::ForceError(err) => return Err(err),
            FakeVoiceBehavior::OverrideText(txt) => return Ok(txt),
            FakeVoiceBehavior::Normal => {}
        }

        // Empty or all-zero audio represents silence.
        if audio.is_empty() || audio.iter().all(|&b| b == 0) {
            return Ok(String::new());
        }

        if let Ok(as_utf8) = std::str::from_utf8(audio) {
            let trimmed = as_utf8.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("SILENCE") {
                return Ok(String::new());
            }
            if let Some(rest) = trimmed.strip_prefix("FAKE_TEXT:") {
                return Ok(rest.trim().to_string());
            }
            // If caller sent plain printable UTF-8 text in dev/test mode, use it directly.
            if trimmed
                .chars()
                .all(|c| !c.is_control() || c.is_whitespace())
            {
                return Ok(trimmed.to_string());
            }
        }

        // Binary browser microphone payload in dev profile (e.g. WebM/WAV/Ogg):
        // check for an embedded "FAKE_TEXT:" marker, otherwise return a sensible dev utterance.
        if let Some(pos) = find_subslice(audio, b"FAKE_TEXT:") {
            let after = &audio[pos + b"FAKE_TEXT:".len()..];
            if let Ok(text) = std::str::from_utf8(after) {
                return Ok(text.trim_matches('\0').trim().to_string());
            }
        }

        // Minimal WAV silence check (44-byte header + all-zero PCM samples).
        if audio.len() > 44 && &audio[0..4] == b"RIFF" && audio[44..].iter().all(|&b| b == 0) {
            return Ok(String::new());
        }

        Ok("Add coffee to groceries and show the list".to_string())
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[derive(Debug)]
pub struct FakeTtsProvider {
    delay: Mutex<Duration>,
    forced_error: Mutex<Option<VoiceError>>,
    calls: AtomicUsize,
}

impl Default for FakeTtsProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeTtsProvider {
    pub fn new() -> Self {
        Self {
            delay: Mutex::new(Duration::ZERO),
            forced_error: Mutex::new(None),
            calls: AtomicUsize::new(0),
        }
    }

    pub fn with_delay(self, delay: Duration) -> Self {
        *self.delay.lock().expect("FakeTtsProvider delay lock") = delay;
        self
    }

    pub fn with_error(self, err: VoiceError) -> Self {
        *self
            .forced_error
            .lock()
            .expect("FakeTtsProvider error lock") = Some(err);
        self
    }

    pub fn set_delay(&self, delay: Duration) {
        *self.delay.lock().expect("FakeTtsProvider delay lock") = delay;
    }

    pub fn set_error(&self, err: Option<VoiceError>) {
        *self
            .forced_error
            .lock()
            .expect("FakeTtsProvider error lock") = err;
    }

    pub fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

/// Produce a small deterministic MP3-tagged byte sequence (ID3v2 header + MPEG1 Layer 3 frame)
/// suitable for browser `<audio>` element playback and automated assertions.
pub fn synthesize_fake_mp3_bytes(text: &str) -> Vec<u8> {
    // ID3v2.3 header (10 bytes, zero payload size) + valid 128kbps 44.1kHz MPEG1 Layer 3 silent frame (417 bytes).
    let mut out = Vec::with_capacity(10 + 417);
    out.extend_from_slice(b"ID3\x03\x00\x00\x00\x00\x00\x00");
    // Frame header: 0xFF 0xFB 0x90 0x00 (MPEG1, Layer III, no CRC, 128kbps, 44100Hz, stereo)
    out.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
    // Pad remainder of frame to 417 bytes deterministically based on text length.
    let seed = (text.len() & 0x7F) as u8;
    out.resize(10 + 417, seed.min(1));
    out
}

#[async_trait]
impl TtsProvider for FakeTtsProvider {
    async fn synthesize(
        &self,
        text: &str,
        cancel: &CancellationToken,
    ) -> Result<Vec<u8>, VoiceError> {
        if cancel.is_cancelled() {
            return Err(VoiceError::Canceled);
        }
        self.calls.fetch_add(1, Ordering::SeqCst);

        let delay = *self.delay.lock().expect("FakeTtsProvider delay lock");
        if !delay.is_zero() {
            tokio::select! {
                _ = cancel.cancelled() => return Err(VoiceError::Canceled),
                _ = tokio::time::sleep(delay) => {}
            }
        }
        if cancel.is_cancelled() {
            return Err(VoiceError::Canceled);
        }

        if let Some(err) = self
            .forced_error
            .lock()
            .expect("FakeTtsProvider error lock")
            .clone()
        {
            return Err(err);
        }

        Ok(synthesize_fake_mp3_bytes(text))
    }
}

// ---------------------------------------------------------------------------
// Live ElevenLabs Providers (`reqwest`)
// ---------------------------------------------------------------------------

pub struct ElevenLabsSttProvider {
    http: reqwest::Client,
    api_key: String,
    base_url: String,
    model_id: String,
}

impl std::fmt::Debug for ElevenLabsSttProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ElevenLabsSttProvider")
            .field("base_url", &self.base_url)
            .field("model_id", &self.model_id)
            .field("api_key", &"[REDACTED]")
            .finish()
    }
}

impl ElevenLabsSttProvider {
    pub fn new(api_key: impl Into<String>) -> Self {
        Self::with_base_url(api_key, ELEVENLABS_DEFAULT_BASE_URL)
    }

    pub fn with_base_url(api_key: impl Into<String>, base_url: impl Into<String>) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .expect("reqwest client builds");
        Self {
            http,
            api_key: api_key.into(),
            base_url: base_url.into().trim_end_matches('/').to_string(),
            model_id: ELEVENLABS_STT_MODEL_ID.to_string(),
        }
    }
}

#[derive(Deserialize)]
struct ElevenLabsSttResponse {
    #[serde(default)]
    text: String,
}

fn filename_for_mime(mime_type: &str) -> (&'static str, &'static str) {
    let lower = mime_type.to_lowercase();
    if lower.contains("wav") {
        ("recording.wav", "audio/wav")
    } else if lower.contains("ogg") {
        ("recording.ogg", "audio/ogg")
    } else if lower.contains("mp4") || lower.contains("m4a") {
        ("recording.m4a", "audio/mp4")
    } else if lower.contains("mpeg") || lower.contains("mp3") {
        ("recording.mp3", "audio/mpeg")
    } else {
        ("recording.webm", "audio/webm")
    }
}

#[async_trait]
impl SttProvider for ElevenLabsSttProvider {
    async fn transcribe(
        &self,
        audio: &[u8],
        mime_type: &str,
        cancel: &CancellationToken,
    ) -> Result<String, VoiceError> {
        if cancel.is_cancelled() {
            return Err(VoiceError::Canceled);
        }
        if audio.is_empty() {
            return Ok(String::new());
        }

        let (filename, norm_mime) = filename_for_mime(mime_type);
        let file_part = Part::bytes(audio.to_vec())
            .file_name(filename)
            .mime_str(norm_mime)
            .map_err(|e| VoiceError::InvalidAudio(e.to_string()))?;

        let form = Form::new()
            .text("model_id", self.model_id.clone())
            .part("file", file_part);

        let url = format!("{}/v1/speech-to-text", self.base_url);
        let req_fut = self
            .http
            .post(&url)
            .header("xi-api-key", &self.api_key)
            .multipart(form)
            .send();

        let resp = tokio::select! {
            _ = cancel.cancelled() => return Err(VoiceError::Canceled),
            res = req_fut => res.map_err(|e| VoiceError::ProviderUnavailable(e.to_string()))?,
        };

        let status = resp.status();
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(VoiceError::RateLimited(
                "ElevenLabs transcription rate limit exceeded".to_string(),
            ));
        }
        if !status.is_success() {
            return Err(VoiceError::ProviderUnavailable(format!(
                "ElevenLabs transcription returned HTTP {}",
                status.as_u16()
            )));
        }

        let body: ElevenLabsSttResponse = tokio::select! {
            _ = cancel.cancelled() => return Err(VoiceError::Canceled),
            res = resp.json() => res.map_err(|e| VoiceError::ProviderUnavailable(e.to_string()))?,
        };

        Ok(body.text.trim().to_string())
    }
}

pub struct ElevenLabsTtsProvider {
    http: reqwest::Client,
    api_key: String,
    voice_id: String,
    base_url: String,
    model_id: String,
}

impl std::fmt::Debug for ElevenLabsTtsProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ElevenLabsTtsProvider")
            .field("base_url", &self.base_url)
            .field("voice_id", &self.voice_id)
            .field("model_id", &self.model_id)
            .field("api_key", &"[REDACTED]")
            .finish()
    }
}

impl ElevenLabsTtsProvider {
    pub fn new(api_key: impl Into<String>, voice_id: impl Into<String>) -> Self {
        Self::with_base_url(api_key, voice_id, ELEVENLABS_DEFAULT_BASE_URL)
    }

    pub fn with_base_url(
        api_key: impl Into<String>,
        voice_id: impl Into<String>,
        base_url: impl Into<String>,
    ) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .expect("reqwest client builds");
        Self {
            http,
            api_key: api_key.into(),
            voice_id: voice_id.into(),
            base_url: base_url.into().trim_end_matches('/').to_string(),
            model_id: ELEVENLABS_TTS_MODEL_ID.to_string(),
        }
    }
}

#[async_trait]
impl TtsProvider for ElevenLabsTtsProvider {
    async fn synthesize(
        &self,
        text: &str,
        cancel: &CancellationToken,
    ) -> Result<Vec<u8>, VoiceError> {
        if cancel.is_cancelled() {
            return Err(VoiceError::Canceled);
        }
        if text.trim().is_empty() {
            return Ok(Vec::new());
        }

        let url = format!(
            "{}/v1/text-to-speech/{}/stream",
            self.base_url, self.voice_id
        );
        let payload = serde_json::json!({
            "text": text,
            "model_id": self.model_id,
            "output_format": "mp3_44100_128",
        });

        let req_fut = self
            .http
            .post(&url)
            .header("xi-api-key", &self.api_key)
            .header("accept", "audio/mpeg")
            .json(&payload)
            .send();

        let resp = tokio::select! {
            _ = cancel.cancelled() => return Err(VoiceError::Canceled),
            res = req_fut => res.map_err(|e| VoiceError::ProviderUnavailable(e.to_string()))?,
        };

        let status = resp.status();
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(VoiceError::RateLimited(
                "ElevenLabs TTS rate limit exceeded".to_string(),
            ));
        }
        if !status.is_success() {
            return Err(VoiceError::ProviderUnavailable(format!(
                "ElevenLabs TTS returned HTTP {}",
                status.as_u16()
            )));
        }

        let mut stream = resp.bytes_stream();
        let mut out = Vec::new();
        loop {
            tokio::select! {
                _ = cancel.cancelled() => {
                    out.zeroize();
                    return Err(VoiceError::Canceled);
                }
                chunk = stream.next() => {
                    match chunk {
                        Some(Ok(bytes)) => out.extend_from_slice(&bytes),
                        Some(Err(err)) => {
                            out.zeroize();
                            return Err(VoiceError::ProviderUnavailable(err.to_string()));
                        }
                        None => break,
                    }
                }
            }
        }

        if cancel.is_cancelled() {
            out.zeroize();
            return Err(VoiceError::Canceled);
        }
        Ok(out)
    }
}

pub fn build_voice_providers_from_config(
    config: &Config,
) -> (Arc<dyn SttProvider>, Arc<dyn TtsProvider>) {
    if config.profile == Profile::Live {
        if let Some(api_key) = config.elevenlabs_api_key.as_deref() {
            let voice_id = config
                .elevenlabs_voice_id
                .as_deref()
                .unwrap_or(ELEVENLABS_DEFAULT_VOICE_ID);
            return (
                Arc::new(ElevenLabsSttProvider::new(api_key)),
                Arc::new(ElevenLabsTtsProvider::new(api_key, voice_id)),
            );
        }
    }
    (
        Arc::new(FakeSttProvider::new()),
        Arc::new(FakeTtsProvider::new()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fake_stt_tts_silence_zeroize_and_cancellation() {
        let mut buf = ZeroizingAudio::new(b"FAKE_TEXT:milk".to_vec(), "audio/webm");
        assert_eq!(buf.len(), 14);
        let stt = FakeSttProvider::new();
        let tts = FakeTtsProvider::new();
        let cancel = CancellationToken::new();

        let text = stt
            .transcribe(buf.as_slice(), &buf.mime_type, &cancel)
            .await
            .unwrap();
        assert_eq!(text, "milk");
        buf.clear_and_zero();
        assert!(buf.is_empty());

        let silent = stt
            .transcribe(&[0u8; 64], "audio/wav", &cancel)
            .await
            .unwrap();
        assert!(silent.is_empty());

        let mp3 = tts
            .synthesize("Added milk to groceries.", &cancel)
            .await
            .unwrap();
        assert!(mp3.starts_with(b"ID3"));
        assert!(mp3.len() > 100);

        // Pre-canceled token aborts immediately.
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        assert_eq!(
            stt.transcribe(b"FAKE_TEXT:coffee", "audio/webm", &cancelled)
                .await,
            Err(VoiceError::Canceled)
        );
        assert_eq!(
            tts.synthesize("hello", &cancelled).await,
            Err(VoiceError::Canceled)
        );
    }
}
