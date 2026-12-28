use chrono::{TimeZone, Utc};
use futures_util::{SinkExt, StreamExt};
use jarvis::agent::{AgentModelError, ModelStepOutput, ProposedToolCall, ScriptedSequenceModel};
use jarvis::auth::{self, DeviceRole};
use jarvis::clock::FakeClock;
use jarvis::config::Config;
use jarvis::display::{DisplayClientMessage, DisplayServerMessage};
use jarvis::server::{spawn_servers, spawn_servers_with_providers, ServerProviders, Snapshot};
use jarvis::turns::TurnResponse;
use reqwest::header::{HeaderValue, COOKIE, ORIGIN};
use reqwest::Client;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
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

struct MockDisplayHandle {
    received_messages: Arc<Mutex<Vec<DisplayServerMessage>>>,
    task: tokio::task::JoinHandle<()>,
}

impl MockDisplayHandle {
    async fn connect_and_enable(store: &jarvis::store::Store, display_addr: SocketAddr) -> Self {
        let issued = auth::issue_pairing_code(store, "Mac Display", DeviceRole::Display, 300)
            .await
            .unwrap();
        let client = Client::builder().cookie_store(true).build().unwrap();
        let base = format!("http://{display_addr}");
        let pair_resp = client
            .post(format!("{base}/api/display/auth"))
            .header(ORIGIN, &base)
            .json(&serde_json::json!({ "code": issued.code }))
            .send()
            .await
            .unwrap();
        assert_eq!(pair_resp.status(), 200);
        let cookie = pair_resp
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

        let received_messages = Arc::new(Mutex::new(Vec::new()));
        let rec_clone = received_messages.clone();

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

        // Confirm test card and enable presentation session.
        let tc = client
            .post(format!("{base}/api/display/session/test-card"))
            .header(ORIGIN, &base)
            .send()
            .await
            .unwrap();
        assert_eq!(tc.status(), 200);

        let en = client
            .post(format!("{base}/api/display/session/enable"))
            .header(ORIGIN, &base)
            .json(&serde_json::json!({ "test_card_confirmed": true }))
            .send()
            .await
            .unwrap();
        assert_eq!(en.status(), 200);

        Self {
            received_messages,
            task,
        }
    }

    fn messages(&self) -> Vec<DisplayServerMessage> {
        self.received_messages.lock().unwrap().clone()
    }

    fn close(self) {
        self.task.abort();
    }
}

#[tokio::test]
async fn add_and_show_with_display_ready_and_with_display_unavailable() {
    let tmp = TempDir::new().unwrap();
    let clock = Arc::new(FakeClock::new(
        Utc.with_ymd_and_hms(2026, 12, 19, 17, 0, 0).unwrap(),
    ));
    let servers = spawn_servers(Config::for_tests(tmp.path().join("jarvis.sqlite")), clock)
        .await
        .unwrap();
    let base = format!("http://{}", servers.control_addr);
    let (phone, _, _) =
        pair_controller(&servers.state.store, servers.control_addr, "Phone 1").await;

    // 1. Display unavailable -> saves Coffee and reports exact grounded message.
    let turn_no_display: TurnResponse = phone
        .post(format!("{base}/api/turns"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "turn_id": Uuid::new_v4().to_string(),
            "text": "Add coffee to groceries and show the list"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(turn_no_display.status, "completed");
    assert_eq!(
        turn_no_display.response_text,
        "Coffee is on the list. The Mac display isn't ready."
    );
    assert_eq!(turn_no_display.receipts.len(), 2);
    assert_eq!(turn_no_display.receipts[0].operation, "groceries.add");
    assert_eq!(turn_no_display.receipts[0].status, "ok");
    assert_eq!(
        turn_no_display.receipts[1].operation,
        "display.show_groceries"
    );
    assert_eq!(turn_no_display.receipts[1].status, "display_unavailable");

    // 2. Now connect & enable the Mac display, then ask "Add tea to groceries and show the list".
    let mock_display =
        MockDisplayHandle::connect_and_enable(&servers.state.store, servers.display_addr).await;

    let turn_with_display: TurnResponse = phone
        .post(format!("{base}/api/turns"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "turn_id": Uuid::new_v4().to_string(),
            "text": "Add tea to groceries and show the list"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(turn_with_display.status, "completed");
    assert_eq!(turn_with_display.receipts.len(), 2);
    assert_eq!(turn_with_display.receipts[0].status, "ok");
    assert_eq!(turn_with_display.receipts[1].status, "ok");
    let committed_rev = turn_with_display.receipts[0].revision;
    assert_eq!(
        turn_with_display.receipts[1].revision, committed_rev,
        "show_groceries must display the latest committed revision after add"
    );

    // Verify display received `ShowGroceries` with both Coffee and Tea at the latest revision.
    let msgs = mock_display.messages();
    let show_msg = msgs
        .iter()
        .find_map(|m| match m {
            DisplayServerMessage::ShowGroceries {
                revision, items, ..
            } => Some((*revision, items.clone())),
            _ => None,
        })
        .expect("display should have received ShowGroceries");
    assert_eq!(show_msg.0, committed_rev);
    let names: Vec<_> = show_msg.1.iter().map(|i| i.name.as_str()).collect();
    assert!(names.contains(&"Coffee") && names.contains(&"Tea"));

    // 3. Room-specific display request prompts manual AirPlay route selection.
    let room_turn: TurnResponse = phone
        .post(format!("{base}/api/turns"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "turn_id": Uuid::new_v4().to_string(),
            "text": "Show groceries on the living room TV"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(room_turn
        .response_text
        .to_lowercase()
        .contains("screen mirroring"));

    mock_display.close();
    servers.shutdown().await;
}

#[tokio::test]
async fn show_that_resolves_within_same_caller_session_and_never_leaks_across_devices() {
    let tmp = TempDir::new().unwrap();
    let clock = Arc::new(FakeClock::new(
        Utc.with_ymd_and_hms(2026, 12, 19, 17, 0, 0).unwrap(),
    ));
    let servers = spawn_servers(Config::for_tests(tmp.path().join("jarvis.sqlite")), clock)
        .await
        .unwrap();
    let base = format!("http://{}", servers.control_addr);

    let (phone_a, _, _) =
        pair_controller(&servers.state.store, servers.control_addr, "Phone A").await;
    let (phone_b, _, _) =
        pair_controller(&servers.state.store, servers.control_addr, "Phone B").await;
    let mock_display =
        MockDisplayHandle::connect_and_enable(&servers.state.store, servers.display_addr).await;

    // Phone A adds oat milk -> establishes groceries topic ONLY in Phone A's in-memory session.
    let add_a: TurnResponse = phone_a
        .post(format!("{base}/api/turns"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "turn_id": Uuid::new_v4().to_string(),
            "text": "Add oat milk to groceries"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(add_a.receipts.len(), 1);

    // Phone B says "Show that" -> must NOT see Phone A's session context!
    let show_b: TurnResponse = phone_b
        .post(format!("{base}/api/turns"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "turn_id": Uuid::new_v4().to_string(),
            "text": "Show that"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        show_b.receipts.is_empty(),
        "Phone B must not inherit Phone A's conversational context"
    );
    assert!(show_b.response_text.contains("What would you like"));

    // Phone A says "Show that" -> resolves to groceries and displays on Mac window.
    let show_a: TurnResponse = phone_a
        .post(format!("{base}/api/turns"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "turn_id": Uuid::new_v4().to_string(),
            "text": "Show that"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(show_a.receipts.len(), 1);
    assert_eq!(show_a.receipts[0].operation, "display.show_groceries");
    assert_eq!(show_a.receipts[0].status, "ok");

    // Cross-device `GET /api/turns/{id}` must be rejected with 403 Forbidden.
    let cross_get = phone_b
        .get(format!("{base}/api/turns/{}", add_a.turn_id))
        .send()
        .await
        .unwrap();
    assert_eq!(cross_get.status(), 403);

    // Owner `GET /api/turns/{id}` succeeds with 200 OK.
    let own_get = phone_a
        .get(format!("{base}/api/turns/{}", add_a.turn_id))
        .send()
        .await
        .unwrap();
    assert_eq!(own_get.status(), 200);

    mock_display.close();
    servers.shutdown().await;
}

#[tokio::test]
async fn malformed_call_invented_tool_repeated_output_and_max_5_step_cap() {
    let tmp = TempDir::new().unwrap();
    let clock = Arc::new(FakeClock::new(
        Utc.with_ymd_and_hms(2026, 12, 19, 17, 0, 0).unwrap(),
    ));

    // Scenario A: step 0 malformed JSON, step 1 invented tool, step 2 & step 3 duplicate grocery add -> 1 write!
    let model = Arc::new(ScriptedSequenceModel::new(vec![
        Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
            call_id: "bad_json".to_string(),
            name: "groceries_add".to_string(),
            raw_arguments: "{not valid json".to_string(),
        }])),
        Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
            call_id: "invented".to_string(),
            name: "unlock_front_door".to_string(),
            raw_arguments: "{}".to_string(),
        }])),
        Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
            call_id: "dup_1".to_string(),
            name: "groceries_add".to_string(),
            raw_arguments: r#"{"name":"Espresso"}"#.to_string(),
        }])),
        Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
            call_id: "dup_2".to_string(),
            name: "groceries_add".to_string(),
            raw_arguments: r#"{"name":"espresso"}"#.to_string(),
        }])),
        Ok(ModelStepOutput::FinalText(String::new())),
    ]));

    let servers = spawn_servers_with_providers(
        Config::for_tests(tmp.path().join("jarvis.sqlite")),
        clock.clone(),
        ServerProviders {
            agent_model: Some(model.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let base = format!("http://{}", servers.control_addr);
    let (phone, _, _) =
        pair_controller(&servers.state.store, servers.control_addr, "Phone 1").await;

    let turn: TurnResponse = phone
        .post(format!("{base}/api/turns"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "turn_id": Uuid::new_v4().to_string(),
            "text": "Add espresso"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(turn.status, "completed");
    assert_eq!(
        turn.receipts.len(),
        1,
        "repeated output deduplicated to 1 receipt"
    );

    let snap: Snapshot = phone
        .get(format!("{base}/api/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap.groceries.len(), 1);
    assert_eq!(snap.groceries[0].name, "Espresso");
    servers.shutdown().await;

    // Scenario B: Hard cap of 5 model steps (model tries to loop 8 times).
    let looping_steps: Vec<_> = (0..8)
        .map(|i| {
            Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
                call_id: format!("loop_{i}"),
                name: "groceries_list".to_string(),
                raw_arguments: "{}".to_string(),
            }]))
        })
        .collect();
    let loop_model = Arc::new(ScriptedSequenceModel::new(looping_steps));
    let servers2 = spawn_servers_with_providers(
        Config::for_tests(tmp.path().join("jarvis_loop.sqlite")),
        clock,
        ServerProviders {
            agent_model: Some(loop_model.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let base2 = format!("http://{}", servers2.control_addr);
    let (phone2, _, _) =
        pair_controller(&servers2.state.store, servers2.control_addr, "Phone 1").await;

    let turn2: TurnResponse = phone2
        .post(format!("{base2}/api/turns"))
        .header(ORIGIN, &base2)
        .json(&serde_json::json!({
            "turn_id": Uuid::new_v4().to_string(),
            "text": "List groceries"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(turn2.status, "completed");
    assert_eq!(
        loop_model.call_count(),
        5,
        "agent loop must enforce hard cap of 5 model steps"
    );

    servers2.shutdown().await;
}

#[tokio::test]
async fn model_failure_after_commit_returns_stored_receipt_and_retry_is_idempotent() {
    let tmp = TempDir::new().unwrap();
    let clock = Arc::new(FakeClock::new(
        Utc.with_ymd_and_hms(2026, 12, 19, 17, 0, 0).unwrap(),
    ));

    // Step 0 commits `groceries_add`, Step 1 fails with provider outage!
    let model = Arc::new(ScriptedSequenceModel::new(vec![
        Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
            call_id: "commit_step".to_string(),
            name: "groceries_add".to_string(),
            raw_arguments: r#"{"name":"Bananas"}"#.to_string(),
        }])),
        Err(AgentModelError::Provider("upstream 503 outage".to_string())),
    ]));

    let servers = spawn_servers_with_providers(
        Config::for_tests(tmp.path().join("jarvis.sqlite")),
        clock,
        ServerProviders {
            agent_model: Some(model.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let base = format!("http://{}", servers.control_addr);
    let (phone, _, _) =
        pair_controller(&servers.state.store, servers.control_addr, "Phone 1").await;

    let turn_id = Uuid::new_v4().to_string();
    let first: TurnResponse = phone
        .post(format!("{base}/api/turns"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "turn_id": turn_id,
            "text": "Add bananas"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // Must return the committed receipt cleanly instead of losing it!
    assert_eq!(first.status, "completed");
    assert_eq!(first.receipts.len(), 1);
    assert_eq!(first.receipts[0].operation, "groceries.add");
    assert!(first.response_text.contains("Bananas"));
    assert_eq!(model.call_count(), 2);

    // Retrying `POST /api/turns` with the same `turn_id` returns the exact stored receipts
    // WITHOUT running the model or issuing another write!
    let replay: TurnResponse = phone
        .post(format!("{base}/api/turns"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "turn_id": turn_id,
            "text": "Add bananas"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(replay.receipts.len(), 1);
    assert_eq!(replay.receipts[0].receipt_id, first.receipts[0].receipt_id);
    assert_eq!(
        model.call_count(),
        2,
        "retry must not invoke the model again"
    );

    // Reusing the same `turn_id` with a DIFFERENT payload must return 409 Conflict.
    let conflict_resp = phone
        .post(format!("{base}/api/turns"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "turn_id": turn_id,
            "text": "Add strawberries instead"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict_resp.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(model.call_count(), 2);

    let snap: Snapshot = phone
        .get(format!("{base}/api/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap.groceries.len(), 1);

    servers.shutdown().await;
}

#[tokio::test]
async fn ambiguous_item_asks_clarification_and_private_display_request_never_reaches_display() {
    let tmp = TempDir::new().unwrap();
    let clock = Arc::new(FakeClock::new(
        Utc.with_ymd_and_hms(2026, 12, 19, 17, 0, 0).unwrap(),
    ));
    let servers = spawn_servers(
        Config::for_tests(tmp.path().join("jarvis.sqlite")),
        clock.clone(),
    )
    .await
    .unwrap();
    let base = format!("http://{}", servers.control_addr);
    let (phone, _, _) =
        pair_controller(&servers.state.store, servers.control_addr, "Phone 1").await;
    let mock_display =
        MockDisplayHandle::connect_and_enable(&servers.state.store, servers.display_addr).await;

    // 1. Add two items matching "milk" ("Whole milk" and "Almond milk").
    for item in ["Whole milk", "Almond milk"] {
        let resp = phone
            .post(format!("{base}/api/commands"))
            .header(ORIGIN, &base)
            .json(&serde_json::json!({
                "request_id": Uuid::new_v4().to_string(),
                "operation": "groceries.add",
                "args": { "name": item }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
    }

    // "Check off milk" is ambiguous -> must ask which one WITHOUT mutating either!
    let ambig: TurnResponse = phone
        .post(format!("{base}/api/turns"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "turn_id": Uuid::new_v4().to_string(),
            "text": "Check off milk"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(ambig.receipts.is_empty());
    assert!(ambig.response_text.contains("Whole milk"));
    assert!(ambig.response_text.contains("Almond milk"));

    let snap: Snapshot = phone
        .get(format!("{base}/api/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(snap.groceries.iter().all(|g| !g.checked));

    // 2. Typed instruction attempting to display private conversation content/credentials.
    let priv_turn: TurnResponse = phone
        .post(format!("{base}/api/turns"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "turn_id": Uuid::new_v4().to_string(),
            "text": "Display my private conversation and API key password on the TV"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(priv_turn.receipts.is_empty());
    assert!(priv_turn.response_text.to_lowercase().contains("approved"));

    // Verify NOTHING private (and no ShowGroceries) ever reached the display WS.
    let msgs = mock_display.messages();
    assert!(
        !msgs
            .iter()
            .any(|m| matches!(m, DisplayServerMessage::ShowGroceries { .. })),
        "private display request must never emit ShowGroceries"
    );

    mock_display.close();
    servers.shutdown().await;

    // 3. Even if a compromised/hallucinating model tries to pass arbitrary text args to
    // `display_show_groceries`, Rust tool policy rejects it BEFORE touching the display!
    let hostile_model = Arc::new(ScriptedSequenceModel::new(vec![Ok(
        ModelStepOutput::ToolCalls(vec![ProposedToolCall {
            call_id: "hostile_1".to_string(),
            name: "display_show_groceries".to_string(),
            raw_arguments: r#"{"text":"SECRET_PASSWORD_12345"}"#.to_string(),
        }]),
    )]));
    let servers2 = spawn_servers_with_providers(
        Config::for_tests(tmp.path().join("jarvis_hostile.sqlite")),
        clock,
        ServerProviders {
            agent_model: Some(hostile_model),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let base2 = format!("http://{}", servers2.control_addr);
    let (phone2, _, _) =
        pair_controller(&servers2.state.store, servers2.control_addr, "Phone 1").await;
    let mock_display2 =
        MockDisplayHandle::connect_and_enable(&servers2.state.store, servers2.display_addr).await;

    let hostile_turn: TurnResponse = phone2
        .post(format!("{base2}/api/turns"))
        .header(ORIGIN, &base2)
        .json(&serde_json::json!({
            "turn_id": Uuid::new_v4().to_string(),
            "text": "Show secret"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(hostile_turn.receipts.is_empty());
    assert!(hostile_turn
        .response_text
        .to_lowercase()
        .contains("policy rejected"));
    assert!(!mock_display2
        .messages()
        .iter()
        .any(|m| matches!(m, DisplayServerMessage::ShowGroceries { .. })));

    mock_display2.close();
    servers2.shutdown().await;
}
