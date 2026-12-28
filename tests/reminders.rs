use chrono::{Duration, TimeZone, Utc};
use futures_util::StreamExt;
use jarvis::agent::{ModelStepOutput, ProposedToolCall, ScriptedSequenceModel};
use jarvis::auth::{self, DeviceRole};
use jarvis::clock::FakeClock;
use jarvis::config::Config;
use jarvis::reminders::{self, ReminderTimeError};
use jarvis::server::{spawn_servers, spawn_servers_with_providers, ServerProviders, Snapshot};
use jarvis::store::OperationReceipt;
use jarvis::turns::TurnResponse;
use reqwest::header::{HeaderValue, COOKIE, ORIGIN};
use reqwest::Client;
use std::sync::Arc;
use tempfile::TempDir;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use uuid::Uuid;

async fn pair_controller(
    store: &jarvis::store::Store,
    control_addr: std::net::SocketAddr,
    name: &str,
) -> (Client, String, String) {
    let issued = auth::issue_pairing_code(store, name, DeviceRole::Controller, 300)
        .await
        .expect("issue pairing code");
    let client = Client::builder().cookie_store(true).build().unwrap();
    let base = format!("http://{control_addr}");
    let resp = client
        .post(format!("{base}/api/auth/pair"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({ "code": issued.code }))
        .send()
        .await
        .expect("pair request");
    assert_eq!(resp.status(), 200);
    let set_cookie = resp
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .expect("set-cookie header")
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let body: serde_json::Value = resp.json().await.unwrap();
    let device_id = body["device_id"].as_str().unwrap().to_string();
    (client, set_cookie, device_id)
}

#[tokio::test]
async fn overdue_reminder_survives_downtime_and_double_restart_as_single_due_card() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("jarvis.sqlite");
    // 2026-12-19 07:00 PST == 2026-12-19 15:00 UTC
    let clock = Arc::new(FakeClock::new(
        Utc.with_ymd_and_hms(2026, 12, 19, 15, 0, 0).unwrap(),
    ));

    // Boot 1: pair controller and create reminder due at 08:00 PST (16:00 UTC).
    let servers1 = spawn_servers(Config::for_tests(db_path.clone()), clock.clone())
        .await
        .unwrap();
    let base1 = format!("http://{}", servers1.control_addr);
    let (client, cookie, _dev_id) =
        pair_controller(&servers1.state.store, servers1.control_addr, "Phone 1").await;

    let create_resp = client
        .post(format!("{base1}/api/commands"))
        .header(ORIGIN, &base1)
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "reminders.create",
            "args": {
                "title": "Take out trash",
                "local_datetime": "2026-12-19 08:00"
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(create_resp.status(), 200);
    let receipt: OperationReceipt = create_resp.json().await.unwrap();
    assert_eq!(receipt.status, "ok");
    let created = receipt.reminder.expect("reminder in receipt");
    assert_eq!(created.state, "scheduled");
    assert_eq!(created.due_local_display, "2026-12-19 08:00 PST");
    assert!(receipt.message.contains("2026-12-19 08:00 PST"));

    // Shut down service while reminder is scheduled.
    servers1.shutdown().await;

    // Advance fake clock 90 minutes past due time while the service is DOWN.
    clock.advance(Duration::minutes(90));

    // Restart 1: startup recovery should mark it `due` once.
    let servers2 = spawn_servers(Config::for_tests(db_path.clone()), clock.clone())
        .await
        .unwrap();
    let base2 = format!("http://{}", servers2.control_addr);
    let snap2: Snapshot = client
        .get(format!("{base2}/api/snapshot"))
        .header(COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let due_list_2: Vec<_> = snap2
        .reminders
        .iter()
        .filter(|r| r.state == "due")
        .collect();
    assert_eq!(due_list_2.len(), 1);
    assert_eq!(due_list_2[0].id, created.id);
    let updated_at_after_restart1 = due_list_2[0].updated_at;

    // Advance another 10 minutes and restart a SECOND time.
    servers2.shutdown().await;
    clock.advance(Duration::minutes(10));

    let servers3 = spawn_servers(Config::for_tests(db_path.clone()), clock.clone())
        .await
        .unwrap();
    let base3 = format!("http://{}", servers3.control_addr);
    let snap3: Snapshot = client
        .get(format!("{base3}/api/snapshot"))
        .header(COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap3.reminders.len(), 1);
    let due_list_3: Vec<_> = snap3
        .reminders
        .iter()
        .filter(|r| r.state == "due")
        .collect();
    assert_eq!(due_list_3.len(), 1);
    assert_eq!(due_list_3[0].id, created.id);
    // Proves it was marked due ONCE and not re-updated on the second restart.
    assert_eq!(due_list_3[0].updated_at, updated_at_after_restart1);

    servers3.shutdown().await;
}

#[tokio::test]
async fn acknowledge_on_device_1_updates_device_2_via_ws_and_http() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("jarvis.sqlite");
    let clock = Arc::new(FakeClock::new(
        Utc.with_ymd_and_hms(2026, 12, 19, 15, 0, 0).unwrap(),
    ));

    let servers = spawn_servers_with_providers(
        Config::for_tests(db_path),
        clock.clone(),
        ServerProviders {
            reminder_poll_interval: Some(std::time::Duration::from_millis(50)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let base = format!("http://{}", servers.control_addr);

    let (phone1, _cookie1, _) =
        pair_controller(&servers.state.store, servers.control_addr, "Phone 1").await;
    let (phone2, cookie2, _) =
        pair_controller(&servers.state.store, servers.control_addr, "Phone 2").await;

    // Connect WebSocket for Phone 2.
    let mut ws_req = format!("ws://{}/ws", servers.control_addr)
        .into_client_request()
        .unwrap();
    ws_req
        .headers_mut()
        .insert(ORIGIN, HeaderValue::from_str(&base).unwrap());
    ws_req
        .headers_mut()
        .insert(COOKIE, HeaderValue::from_str(&cookie2).unwrap());
    let (mut ws2, _) = tokio_tungstenite::connect_async(ws_req).await.unwrap();

    // Consume initial snapshot frame on Phone 2 WS.
    let first = ws2.next().await.unwrap().unwrap();
    let first_json: serde_json::Value = serde_json::from_str(first.to_text().unwrap()).unwrap();
    assert_eq!(first_json["type"], "snapshot");

    // Phone 1 creates a reminder due in 15 minutes.
    let receipt: OperationReceipt = phone1
        .post(format!("{base}/api/commands"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "reminders.create",
            "args": {
                "title": "Feed the dog",
                "local_datetime": "2026-12-19 07:15"
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rem_id = receipt.reminder.unwrap().id;

    // Phone 2 receives `reminders_updated` with state=scheduled.
    let msg_created = tokio::time::timeout(std::time::Duration::from_secs(2), ws2.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let json_created: serde_json::Value =
        serde_json::from_str(msg_created.to_text().unwrap()).unwrap();
    assert_eq!(json_created["type"], "reminders_updated");
    assert_eq!(json_created["reminders"][0]["state"], "scheduled");

    // Advance clock past due time -> scheduler marks it `due` and broadcasts to Phone 2.
    clock.advance(Duration::minutes(20));
    let mut saw_due = false;
    for _ in 0..5 {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(2), ws2.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let WsMessage::Text(txt) = frame {
            let v: serde_json::Value = serde_json::from_str(&txt).unwrap();
            if v["type"] == "reminders_updated" && v["reminders"][0]["state"] == "due" {
                saw_due = true;
                break;
            }
        }
    }
    assert!(saw_due, "Phone 2 should receive due reminder over WS");

    // Phone 1 acknowledges the due reminder.
    let ack_receipt: OperationReceipt = phone1
        .post(format!("{base}/api/commands"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "reminders.acknowledge",
            "args": { "id": rem_id }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ack_receipt.status, "ok");
    assert_eq!(ack_receipt.reminder.unwrap().state, "acknowledged");

    // Phone 2 receives `reminders_updated` with state=acknowledged over WS.
    let frame_ack = tokio::time::timeout(std::time::Duration::from_secs(2), ws2.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let json_ack: serde_json::Value = serde_json::from_str(frame_ack.to_text().unwrap()).unwrap();
    assert_eq!(json_ack["type"], "reminders_updated");
    assert_eq!(json_ack["reminders"][0]["state"], "acknowledged");

    // Phone 2 also sees acknowledged state via HTTP `/api/snapshot`.
    let snap2: Snapshot = phone2
        .get(format!("{base}/api/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap2.reminders[0].state, "acknowledged");

    servers.shutdown().await;
}

#[tokio::test]
async fn canceled_reminder_never_becomes_due_after_clock_advances() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("jarvis.sqlite");
    let clock = Arc::new(FakeClock::new(
        Utc.with_ymd_and_hms(2026, 12, 19, 15, 0, 0).unwrap(),
    ));

    let servers = spawn_servers(Config::for_tests(db_path.clone()), clock.clone())
        .await
        .unwrap();
    let base = format!("http://{}", servers.control_addr);
    let (phone, cookie, _) =
        pair_controller(&servers.state.store, servers.control_addr, "Phone 1").await;

    let created: OperationReceipt = phone
        .post(format!("{base}/api/commands"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "reminders.create",
            "args": {
                "title": "Call plumber",
                "local_datetime": "2026-12-19 09:00"
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rem_id = created.reminder.unwrap().id;

    let canceled: OperationReceipt = phone
        .post(format!("{base}/api/commands"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "reminders.cancel",
            "args": { "id": rem_id }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(canceled.status, "ok");
    assert_eq!(canceled.reminder.unwrap().state, "canceled");

    // Advance clock well past the original due time and run due check + restart.
    clock.advance(Duration::hours(5));
    let marked = servers.state.check_due_reminders_now().await.unwrap();
    assert_eq!(marked, 0);

    servers.shutdown().await;
    let servers2 = spawn_servers(Config::for_tests(db_path), clock.clone())
        .await
        .unwrap();
    let base2 = format!("http://{}", servers2.control_addr);
    let snap: Snapshot = phone
        .get(format!("{base2}/api/snapshot"))
        .header(COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap.reminders.len(), 1);
    assert_eq!(snap.reminders[0].state, "canceled");

    servers2.shutdown().await;
}

#[tokio::test]
async fn dst_ambiguous_nonexistent_and_vague_times_handled_deterministically() {
    // 1. Vague request ("tomorrow morning") -> structured clarification error.
    let vague = reminders::parse_due_time(None, Some("tomorrow morning"), "America/Los_Angeles");
    assert!(matches!(
        vague,
        Err(ReminderTimeError::NeedsClarification(_))
    ));

    // 2. Fall-back DST repeated hour: 2026-11-01 01:30 in America/Los_Angeles occurs twice (PDT & PST).
    let ambiguous =
        reminders::parse_due_time(None, Some("2026-11-01 01:30"), "America/Los_Angeles");
    match ambiguous {
        Err(ReminderTimeError::AmbiguousLocalTime {
            earlier_utc,
            later_utc,
            message,
            ..
        }) => {
            assert_eq!(later_utc - earlier_utc, Duration::hours(1));
            assert!(message.contains("PDT") && message.contains("PST"));
        }
        other => panic!("expected AmbiguousLocalTime, got {other:?}"),
    }

    // Explicit disambiguation with PDT vs PST succeeds deterministically.
    let pdt = reminders::parse_due_time(None, Some("2026-11-01 01:30 PDT"), "America/Los_Angeles")
        .expect("explicit PDT resolves");
    let pst = reminders::parse_due_time(None, Some("2026-11-01 01:30 PST"), "America/Los_Angeles")
        .expect("explicit PST resolves");
    assert_eq!(pst - pdt, Duration::hours(1));
    assert_eq!(pdt, Utc.with_ymd_and_hms(2026, 11, 1, 8, 30, 0).unwrap());
    assert_eq!(pst, Utc.with_ymd_and_hms(2026, 11, 1, 9, 30, 0).unwrap());

    // 3. Spring-forward DST nonexistent gap: 2026-03-08 02:30 does not exist in America/Los_Angeles.
    let nonexistent =
        reminders::parse_due_time(None, Some("2026-03-08 02:30"), "America/Los_Angeles");
    assert!(matches!(
        nonexistent,
        Err(ReminderTimeError::NonexistentLocalTime { .. })
    ));

    // Also verify HTTP `/api/commands` and `/api/turns` reject vague/DST edge cases cleanly without writing.
    let tmp = TempDir::new().unwrap();
    let clock = Arc::new(FakeClock::new(
        Utc.with_ymd_and_hms(2026, 12, 19, 15, 0, 0).unwrap(),
    ));
    let servers = spawn_servers(Config::for_tests(tmp.path().join("jarvis.sqlite")), clock)
        .await
        .unwrap();
    let base = format!("http://{}", servers.control_addr);
    let (phone, _, _) =
        pair_controller(&servers.state.store, servers.control_addr, "Phone 1").await;

    // Direct command with vague time -> 400.
    let resp_vague = phone
        .post(format!("{base}/api/commands"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "reminders.create",
            "args": { "title": "Water plants", "local_datetime": "tomorrow morning" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp_vague.status(), 400);

    // Typed turn "Remind me to water plants tomorrow morning" asks for an exact time without writing.
    let turn_resp: TurnResponse = phone
        .post(format!("{base}/api/turns"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "turn_id": Uuid::new_v4().to_string(),
            "text": "Remind me to water plants tomorrow morning"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(turn_resp.status, "completed");
    assert!(turn_resp.receipts.is_empty());
    assert!(turn_resp
        .response_text
        .to_lowercase()
        .contains("exact time"));

    let snap: Snapshot = phone
        .get(format!("{base}/api/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(snap.reminders.is_empty());

    servers.shutdown().await;
}

#[tokio::test]
async fn duplicate_reminder_creation_across_two_model_steps_creates_one_durable_reminder() {
    let tmp = TempDir::new().unwrap();
    let clock = Arc::new(FakeClock::new(
        Utc.with_ymd_and_hms(2026, 12, 19, 15, 0, 0).unwrap(),
    ));

    // Program a model that emits the exact same reminder creation in step 0 AND step 1 of one turn!
    let args = serde_json::json!({
        "title": "Pick up dry cleaning",
        "local_datetime": "2026-12-19 10:30"
    })
    .to_string();

    let model = Arc::new(ScriptedSequenceModel::new(vec![
        Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
            call_id: "call_1".to_string(),
            name: "reminders_create".to_string(),
            raw_arguments: args.clone(),
        }])),
        Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
            call_id: "call_2".to_string(),
            name: "reminders_create".to_string(),
            raw_arguments: args,
        }])),
        Ok(ModelStepOutput::FinalText(String::new())),
    ]));

    let servers = spawn_servers_with_providers(
        Config::for_tests(tmp.path().join("jarvis.sqlite")),
        clock,
        ServerProviders {
            agent_model: Some(model),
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
            "text": "Remind me to pick up dry cleaning at 2026-12-19 10:30"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(turn.status, "completed");
    assert_eq!(turn.receipts.len(), 1, "deduplicated receipt returned once");

    let snap: Snapshot = phone
        .get(format!("{base}/api/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        snap.reminders.len(),
        1,
        "exactly ONE durable reminder must exist in SQLite"
    );
    assert_eq!(snap.reminders[0].title, "Pick up dry cleaning");

    servers.shutdown().await;
}
