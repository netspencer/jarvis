use chrono::{TimeZone, Utc};
use futures_util::{SinkExt, StreamExt};
use jarvis::agent::{ModelStepOutput, ProposedToolCall, ScriptedSequenceModel};
use jarvis::auth::{self, DeviceRole};
use jarvis::clock::FakeClock;
use jarvis::config::Config;
use jarvis::display::{DisplayClientMessage, DisplayServerMessage};
use jarvis::server::{spawn_servers, spawn_servers_with_providers, ServerProviders, Snapshot};
use jarvis::store::OperationReceipt;
use jarvis::turns::{StopTurnResponse, TurnResponse};
use jarvis::voice::{FakeSttProvider, FakeTtsProvider, FakeVoiceBehavior, VoiceError};
use reqwest::header::{HeaderValue, CONTENT_TYPE, COOKIE, ORIGIN};
use reqwest::multipart::{Form, Part};
use reqwest::Client;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use uuid::Uuid;

async fn pair_controller(
    store: &jarvis::store::Store,
    control_addr: SocketAddr,
    name: &str,
) -> (Client, String, String) {
    let issued = auth::issue_pairing_code(store, name, DeviceRole::Controller, 300)
        .await
        .unwrap();
    let client = Client::builder().cookie_store(true).build().unwrap();
    let base = format!("http://{control_addr}");
    let resp = client
        .post(format!("{base}/api/auth/pair"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({ "code": issued.code }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let cookie = resp
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let body: serde_json::Value = resp.json().await.unwrap();
    (
        client,
        cookie,
        body["device_id"].as_str().unwrap().to_string(),
    )
}

async fn upload_voice_turn(
    client: &Client,
    base: &str,
    turn_id: &str,
    audio_bytes: Vec<u8>,
    mime_type: &str,
) -> reqwest::Response {
    let part = Part::bytes(audio_bytes)
        .file_name("recording.webm")
        .mime_str(mime_type)
        .unwrap();
    let form = Form::new()
        .text("turn_id", turn_id.to_string())
        .text("mime_type", mime_type.to_string())
        .part("audio", part);

    client
        .post(format!("{base}/api/turns"))
        .header(ORIGIN, base)
        .multipart(form)
        .send()
        .await
        .unwrap()
}

struct SimulatedDisplay {
    client: Client,
    base: String,
    received: Arc<Mutex<Vec<DisplayServerMessage>>>,
    task: tokio::task::JoinHandle<()>,
}

impl SimulatedDisplay {
    async fn connect(store: &jarvis::store::Store, display_addr: SocketAddr, name: &str) -> Self {
        let issued = auth::issue_pairing_code(store, name, DeviceRole::Display, 300)
            .await
            .unwrap();
        let client = Client::builder().cookie_store(true).build().unwrap();
        let base = format!("http://{display_addr}");
        let pair = client
            .post(format!("{base}/api/display/auth"))
            .header(ORIGIN, &base)
            .json(&serde_json::json!({ "code": issued.code }))
            .send()
            .await
            .unwrap();
        assert_eq!(pair.status(), 200);
        let cookie = pair
            .headers()
            .get(reqwest::header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();

        let mut ws_req = format!("ws://{display_addr}/ws")
            .into_client_request()
            .unwrap();
        ws_req
            .headers_mut()
            .insert(ORIGIN, HeaderValue::from_str(&base).unwrap());
        ws_req
            .headers_mut()
            .insert(COOKIE, HeaderValue::from_str(&cookie).unwrap());
        let (ws, _) = tokio_tungstenite::connect_async(ws_req).await.unwrap();
        let (mut sink, mut stream) = ws.split();

        let received = Arc::new(Mutex::new(Vec::new()));
        let rec_clone = received.clone();

        let task = tokio::spawn(async move {
            while let Some(Ok(frame)) = stream.next().await {
                if let WsMessage::Text(txt) = frame {
                    if let Ok(msg) = serde_json::from_str::<DisplayServerMessage>(txt.as_str()) {
                        rec_clone.lock().unwrap().push(msg.clone());
                        if let DisplayServerMessage::ShowGroceries {
                            command_id,
                            presentation_session_id,
                            revision,
                            ..
                        } = msg
                        {
                            let ack = DisplayClientMessage::RenderAck {
                                command_id,
                                presentation_session_id,
                                revision,
                            };
                            let _ = sink
                                .send(WsMessage::Text(serde_json::to_string(&ack).unwrap().into()))
                                .await;
                        }
                    }
                }
            }
        });

        Self {
            client,
            base,
            received,
            task,
        }
    }

    async fn enable_session(&self, label: &str) {
        let tc = self
            .client
            .post(format!("{}/api/display/session/test-card", self.base))
            .header(ORIGIN, &self.base)
            .json(&serde_json::json!({ "label": label }))
            .send()
            .await
            .unwrap();
        assert_eq!(tc.status(), 200);

        let en = self
            .client
            .post(format!("{}/api/display/session/enable", self.base))
            .header(ORIGIN, &self.base)
            .json(&serde_json::json!({ "test_card_confirmed": true }))
            .send()
            .await
            .unwrap();
        assert_eq!(en.status(), 200);
    }

    async fn end_session(&self) {
        let res = self
            .client
            .post(format!("{}/api/display/session/end", self.base))
            .header(ORIGIN, &self.base)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
    }

    fn messages(&self) -> Vec<DisplayServerMessage> {
        self.received.lock().unwrap().clone()
    }

    fn clear_messages(&self) {
        self.received.lock().unwrap().clear();
    }

    fn close(self) {
        self.task.abort();
    }
}

#[tokio::test]
async fn short_request_and_full_spoken_add_and_show_with_audio_playback() {
    let tmp = TempDir::new().unwrap();
    let clock = Arc::new(FakeClock::new(
        Utc.with_ymd_and_hms(2026, 12, 19, 17, 0, 0).unwrap(),
    ));
    let servers = spawn_servers(Config::for_tests(tmp.path().join("jarvis.sqlite")), clock)
        .await
        .unwrap();
    let base = format!("http://{}", servers.control_addr);

    let (phone1, _, _) =
        pair_controller(&servers.state.store, servers.control_addr, "Phone 1").await;
    let (phone2, _, _) =
        pair_controller(&servers.state.store, servers.control_addr, "Phone 2").await;

    let display =
        SimulatedDisplay::connect(&servers.state.store, servers.display_addr, "Mac").await;
    display.enable_session("A").await;

    // 1. Short spoken request: "milk"
    let tid1 = Uuid::new_v4().to_string();
    let resp1 = upload_voice_turn(
        &phone1,
        &base,
        &tid1,
        b"FAKE_TEXT:milk".to_vec(),
        "audio/webm",
    )
    .await;
    assert_eq!(resp1.status(), 200);
    let turn1: TurnResponse = resp1.json().await.unwrap();
    assert_eq!(turn1.status, "completed");
    assert_eq!(turn1.transcript.as_deref(), Some("milk"));
    assert_eq!(turn1.receipts.len(), 1);
    assert_eq!(turn1.receipts[0].operation, "groceries.add");
    assert!(turn1.audio_available);
    assert!(turn1.timings_ms.stt_ms.is_some());
    assert!(turn1.timings_ms.agent_ms.is_some());
    assert!(turn1.timings_ms.tts_ms.is_some());

    // Fetch MP3 bytes at `/api/turns/{id}/audio` on Phone 1.
    let audio_resp = phone1
        .get(format!("{base}/api/turns/{tid1}/audio"))
        .send()
        .await
        .unwrap();
    assert_eq!(audio_resp.status(), 200);
    assert_eq!(
        audio_resp.headers().get(CONTENT_TYPE).unwrap(),
        "audio/mpeg"
    );
    let mp3 = audio_resp.bytes().await.unwrap();
    assert!(mp3.starts_with(b"ID3"), "expected MP3/ID3 bytes");

    // Cross-device access to Phone 1's turn audio must return 403 Forbidden.
    let cross_audio = phone2
        .get(format!("{base}/api/turns/{tid1}/audio"))
        .send()
        .await
        .unwrap();
    assert_eq!(cross_audio.status(), 403);

    // 2. Full spoken request: "Add coffee to groceries and show the list"
    let tid2 = Uuid::new_v4().to_string();
    let turn2: TurnResponse = upload_voice_turn(
        &phone1,
        &base,
        &tid2,
        b"FAKE_TEXT:Add coffee to groceries and show the list".to_vec(),
        "audio/wav",
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(turn2.status, "completed");
    assert_eq!(
        turn2.transcript.as_deref(),
        Some("Add coffee to groceries and show the list")
    );
    assert_eq!(turn2.receipts.len(), 2);
    assert_eq!(turn2.receipts[0].status, "ok");
    assert_eq!(turn2.receipts[1].status, "ok");
    assert!(turn2.audio_available);

    // Stop during/after playback clears cached audio -> 404 on `/audio`.
    let stop_resp: StopTurnResponse = phone1
        .post(format!("{base}/api/turns/{tid2}/stop"))
        .header(ORIGIN, &base)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stop_resp.status, "canceled");
    assert_eq!(stop_resp.receipts.len(), 2);

    let after_stop_audio = phone1
        .get(format!("{base}/api/turns/{tid2}/audio"))
        .send()
        .await
        .unwrap();
    assert_eq!(after_stop_audio.status(), 404);

    display.close();
    servers.shutdown().await;
}

#[tokio::test]
async fn silence_and_speech_provider_failures_leave_direct_controls_working() {
    let tmp = TempDir::new().unwrap();
    let clock = Arc::new(FakeClock::new(
        Utc.with_ymd_and_hms(2026, 12, 19, 17, 0, 0).unwrap(),
    ));
    let stt = Arc::new(FakeSttProvider::new());
    let tts = Arc::new(FakeTtsProvider::new());

    let servers = spawn_servers_with_providers(
        Config::for_tests(tmp.path().join("jarvis.sqlite")),
        clock,
        ServerProviders {
            stt_provider: Some(stt.clone()),
            tts_provider: Some(tts.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let base = format!("http://{}", servers.control_addr);
    let (phone, _, _) =
        pair_controller(&servers.state.store, servers.control_addr, "Phone 1").await;

    // 1. Silence / empty audio -> skipped cleanly, zero writes, zero TTS.
    let silent_turn: TurnResponse = upload_voice_turn(
        &phone,
        &base,
        &Uuid::new_v4().to_string(),
        vec![0u8; 256],
        "audio/wav",
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(silent_turn.status, "completed");
    assert_eq!(silent_turn.transcript.as_deref(), Some(""));
    assert!(silent_turn.receipts.is_empty());
    assert!(!silent_turn.audio_available);
    assert_eq!(tts.call_count(), 0);

    // 2. Speech provider 429 throttling -> graceful error without corrupting list.
    stt.set_behavior(FakeVoiceBehavior::ForceError(VoiceError::RateLimited(
        "429".to_string(),
    )));
    let throttled: TurnResponse = upload_voice_turn(
        &phone,
        &base,
        &Uuid::new_v4().to_string(),
        b"FAKE_TEXT:Add butter".to_vec(),
        "audio/webm",
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(throttled.status, "failed");
    assert!(throttled.receipts.is_empty());
    assert!(throttled
        .response_text
        .to_lowercase()
        .contains("rate-limited"));

    // 3. Speech provider outage -> graceful error; direct list controls remain functional!
    stt.set_behavior(FakeVoiceBehavior::ForceError(
        VoiceError::ProviderUnavailable("503".to_string()),
    ));
    let failed: TurnResponse = upload_voice_turn(
        &phone,
        &base,
        &Uuid::new_v4().to_string(),
        b"FAKE_TEXT:Add butter".to_vec(),
        "audio/webm",
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(failed.status, "failed");
    assert!(failed.receipts.is_empty());

    // Direct `/api/commands` still works normally during cloud speech failure!
    let direct: OperationReceipt = phone
        .post(format!("{base}/api/commands"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "groceries.add",
            "args": { "name": "Butter" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(direct.status, "ok");

    let snap: Snapshot = phone
        .get(format!("{base}/api/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap.groceries.len(), 1);
    assert_eq!(snap.groceries[0].name, "Butter");

    servers.shutdown().await;
}

#[tokio::test]
async fn pre_upload_stop_and_stop_before_transcription_prevent_all_writes() {
    let tmp = TempDir::new().unwrap();
    let clock = Arc::new(FakeClock::new(
        Utc.with_ymd_and_hms(2026, 12, 19, 17, 0, 0).unwrap(),
    ));
    let stt = Arc::new(FakeSttProvider::new());
    let tts = Arc::new(FakeTtsProvider::new());

    let servers = spawn_servers_with_providers(
        Config::for_tests(tmp.path().join("jarvis.sqlite")),
        clock,
        ServerProviders {
            stt_provider: Some(stt.clone()),
            tts_provider: Some(tts.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let base = format!("http://{}", servers.control_addr);
    let (phone, _, _) =
        pair_controller(&servers.state.store, servers.control_addr, "Phone 1").await;

    // 1. Pre-upload Stop: Stop arrives BEFORE audio upload!
    let pre_turn_id = Uuid::new_v4().to_string();
    let pre_stop: StopTurnResponse = phone
        .post(format!("{base}/api/turns/{pre_turn_id}/stop"))
        .header(ORIGIN, &base)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pre_stop.status, "canceled");

    // Now the delayed audio upload arrives for that same `turn_id` -> must be rejected/canceled!
    let delayed: TurnResponse = upload_voice_turn(
        &phone,
        &base,
        &pre_turn_id,
        b"FAKE_TEXT:Add coffee to groceries".to_vec(),
        "audio/webm",
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(delayed.status, "canceled");
    assert!(delayed.receipts.is_empty());
    assert!(!delayed.audio_available);
    assert_eq!(stt.call_count(), 0, "pre-upload stop must never invoke STT");

    // 2. Stop BEFORE transcription completes:
    stt.set_delay(Duration::from_millis(500));
    let mid_stt_id = Uuid::new_v4().to_string();
    let phone_bg = phone.clone();
    let base_bg = base.clone();
    let tid_bg = mid_stt_id.clone();

    let upload_handle = tokio::spawn(async move {
        upload_voice_turn(
            &phone_bg,
            &base_bg,
            &tid_bg,
            b"FAKE_TEXT:Add eggs to groceries".to_vec(),
            "audio/webm",
        )
        .await
        .json::<TurnResponse>()
        .await
        .unwrap()
    });

    tokio::time::sleep(Duration::from_millis(80)).await;
    let stop_mid: StopTurnResponse = phone
        .post(format!("{base}/api/turns/{mid_stt_id}/stop"))
        .header(ORIGIN, &base)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stop_mid.status, "canceled");

    let mid_res = upload_handle.await.unwrap();
    assert_eq!(mid_res.status, "canceled");
    assert!(mid_res.receipts.is_empty());
    assert!(!mid_res.audio_available);
    assert_eq!(tts.call_count(), 0);

    let snap: Snapshot = phone
        .get(format!("{base}/api/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(snap.groceries.is_empty());

    servers.shutdown().await;
}

#[tokio::test]
async fn stop_between_saving_coffee_and_showing_display_preserves_coffee_and_skips_display_and_audio(
) {
    let tmp = TempDir::new().unwrap();
    let clock = Arc::new(FakeClock::new(
        Utc.with_ymd_and_hms(2026, 12, 19, 17, 0, 0).unwrap(),
    ));
    let (step_tx, mut step_rx) = tokio::sync::mpsc::unbounded_channel();

    // Step 0 commits Coffee; Step 1 (slow) would show display unless canceled!
    let model = Arc::new(
        ScriptedSequenceModel::new(vec![
            Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
                call_id: "add_coffee".to_string(),
                name: "groceries_add".to_string(),
                raw_arguments: r#"{"name":"Coffee"}"#.to_string(),
            }])),
            Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
                call_id: "show_list".to_string(),
                name: "display_show_groceries".to_string(),
                raw_arguments: "{}".to_string(),
            }])),
        ])
        .with_delay(Duration::from_millis(200))
        .with_step_notifier(step_tx),
    );
    let tts = Arc::new(FakeTtsProvider::new());

    let servers = spawn_servers_with_providers(
        Config::for_tests(tmp.path().join("jarvis.sqlite")),
        clock,
        ServerProviders {
            agent_model: Some(model),
            tts_provider: Some(tts.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let base = format!("http://{}", servers.control_addr);
    let (phone, _, _) =
        pair_controller(&servers.state.store, servers.control_addr, "Phone 1").await;
    let display =
        SimulatedDisplay::connect(&servers.state.store, servers.display_addr, "Mac").await;
    display.enable_session("A").await;
    display.clear_messages();

    let turn_id = Uuid::new_v4().to_string();
    let phone_bg = phone.clone();
    let base_bg = base.clone();
    let tid_bg = turn_id.clone();

    let upload_handle = tokio::spawn(async move {
        upload_voice_turn(
            &phone_bg,
            &base_bg,
            &tid_bg,
            b"FAKE_TEXT:Add coffee to groceries and show the list".to_vec(),
            "audio/webm",
        )
        .await
        .json::<TurnResponse>()
        .await
        .unwrap()
    });

    // Wait for step 0 to start, then step 1 to start (which means step 0 `groceries_add` HAS committed!).
    assert_eq!(step_rx.recv().await, Some(0));
    assert_eq!(step_rx.recv().await, Some(1));

    // Issue Stop immediately while step 1 is sleeping before returning `display_show_groceries`!
    let stop_resp: StopTurnResponse = phone
        .post(format!("{base}/api/turns/{turn_id}/stop"))
        .header(ORIGIN, &base)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stop_resp.status, "canceled");
    assert_eq!(
        stop_resp.receipts.len(),
        1,
        "Stop response reconciles already-committed Coffee write"
    );
    assert_eq!(stop_resp.receipts[0].operation, "groceries.add");

    let turn_res = upload_handle.await.unwrap();
    assert_eq!(turn_res.status, "canceled");
    assert_eq!(turn_res.receipts.len(), 1);
    assert!(!turn_res.audio_available);

    // Verify Coffee remains saved on the grocery list!
    let snap: Snapshot = phone
        .get(format!("{base}/api/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap.groceries.len(), 1);
    assert_eq!(snap.groceries[0].name, "Coffee");

    // Verify display was NOT shown and audio was NOT generated or served!
    assert!(
        !display
            .messages()
            .iter()
            .any(|m| matches!(m, DisplayServerMessage::ShowGroceries { .. })),
        "display must NOT be shown after Stop"
    );
    assert_eq!(tts.call_count(), 0, "TTS must NOT run after Stop");
    let audio_status = phone
        .get(format!("{base}/api/turns/{turn_id}/audio"))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(audio_status, 404);

    display.close();
    servers.shutdown().await;
}

#[tokio::test]
async fn full_first_demo_simulation_across_two_display_sessions_tv_a_and_tv_b() {
    let tmp = TempDir::new().unwrap();
    let clock = Arc::new(FakeClock::new(
        Utc.with_ymd_and_hms(2026, 12, 19, 17, 0, 0).unwrap(),
    ));
    let servers = spawn_servers(Config::for_tests(tmp.path().join("jarvis.sqlite")), clock)
        .await
        .unwrap();
    let base = format!("http://{}", servers.control_addr);

    let (phone1, _, _) =
        pair_controller(&servers.state.store, servers.control_addr, "Phone 1").await;
    let (phone2, _, _) =
        pair_controller(&servers.state.store, servers.control_addr, "Phone 2").await;

    // --- TV A Session ---
    let display =
        SimulatedDisplay::connect(&servers.state.store, servers.display_addr, "Mac Window").await;
    display.enable_session("A").await;

    let spoken_a: TurnResponse = upload_voice_turn(
        &phone1,
        &base,
        &Uuid::new_v4().to_string(),
        b"FAKE_TEXT:Add coffee to groceries and show the list".to_vec(),
        "audio/webm",
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(spoken_a.status, "completed");
    assert_eq!(spoken_a.receipts.len(), 2);
    assert_eq!(spoken_a.receipts[0].status, "ok");
    assert_eq!(spoken_a.receipts[1].status, "ok");
    let coffee_id = spoken_a.receipts[0].item.as_ref().unwrap().id.clone();

    // Check off coffee on Phone 2 -> TV A receives live UpdateGroceries with coffee checked.
    let check_a: OperationReceipt = phone2
        .post(format!("{base}/api/commands"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "groceries.set_checked",
            "args": { "id": coffee_id, "checked": true }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(check_a.status, "ok");

    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        display.messages().iter().any(|m| matches!(
            m,
            DisplayServerMessage::UpdateGroceries { items, .. }
                if items.iter().any(|i| i.name == "Coffee" && i.checked)
        )),
        "TV A must see live check-off from Phone 2"
    );

    // Dismiss & end TV A session.
    let dismiss_a: OperationReceipt = phone1
        .post(format!("{base}/api/commands"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "display.dismiss",
            "args": {}
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dismiss_a.status, "ok");
    display.end_session().await;
    display.clear_messages();

    // --- TV B Session (manual switch, test card confirmed, new presentation session) ---
    display.enable_session("B").await;

    // Repeat identical spoken request: "Add coffee to groceries and show the list".
    // Previous coffee was checked off, so a fresh active (unchecked) coffee entry is created and shown on B.
    let spoken_b: TurnResponse = upload_voice_turn(
        &phone1,
        &base,
        &Uuid::new_v4().to_string(),
        b"FAKE_TEXT:Add coffee to groceries and show the list".to_vec(),
        "audio/webm",
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(spoken_b.status, "completed");
    assert_eq!(spoken_b.receipts.len(), 2);
    assert_eq!(spoken_b.receipts[0].status, "ok");
    assert_eq!(spoken_b.receipts[1].status, "ok");
    let coffee_b_id = spoken_b.receipts[0].item.as_ref().unwrap().id.clone();

    let snap_b: Snapshot = phone1
        .get(format!("{base}/api/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let active_coffees: Vec<_> = snap_b
        .groceries
        .iter()
        .filter(|g| g.name == "Coffee" && !g.checked)
        .collect();
    assert_eq!(
        active_coffees.len(),
        1,
        "exactly one active Coffee entry on TV B"
    );

    // Check off and restore Coffee on TV B.
    let check_b: OperationReceipt = phone2
        .post(format!("{base}/api/commands"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "groceries.set_checked",
            "args": { "id": coffee_b_id, "checked": true }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(check_b.status, "ok");

    let restore_b: OperationReceipt = phone2
        .post(format!("{base}/api/commands"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "groceries.set_checked",
            "args": { "id": coffee_b_id, "checked": false }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(restore_b.status, "ok");
    assert!(!restore_b.item.unwrap().checked);

    // --- Close display and repeat spoken request with tea ---
    display.close();
    tokio::time::sleep(Duration::from_millis(80)).await;

    let spoken_tea: TurnResponse = upload_voice_turn(
        &phone1,
        &base,
        &Uuid::new_v4().to_string(),
        b"FAKE_TEXT:Add tea to groceries and show the list".to_vec(),
        "audio/webm",
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(spoken_tea.status, "completed");
    assert_eq!(
        spoken_tea.response_text,
        "Tea is on the list. The Mac display isn't ready."
    );
    assert_eq!(spoken_tea.receipts.len(), 2);
    assert_eq!(spoken_tea.receipts[0].status, "ok");
    assert_eq!(spoken_tea.receipts[1].status, "display_unavailable");
    assert!(spoken_tea.audio_available);

    let final_snap: Snapshot = phone1
        .get(format!("{base}/api/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(final_snap
        .groceries
        .iter()
        .any(|g| g.name == "Tea" && !g.checked));

    servers.shutdown().await;
}
