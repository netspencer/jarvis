use chrono::{Duration, TimeZone, Utc};
use clap::Parser;
use futures_util::{SinkExt, StreamExt};
use jarvis::auth::{self, DeviceRole, CONTROLLER_COOKIE_NAME, DISPLAY_COOKIE_NAME};
use jarvis::clock::{Clock, FakeClock};
use jarvis::config::{AdminAction, Cli, Command, Config};
use jarvis::groceries;
use jarvis::reminders;
use jarvis::server::{spawn_servers, RunningServers, Snapshot};
use jarvis::store::{format_utc, OperationReceipt, ReceiptContext, Store};
use jarvis::turns::TurnResponse;
use reqwest::{Client, StatusCode};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;
use tempfile::TempDir;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use uuid::Uuid;

fn extract_set_cookie(resp: &reqwest::Response, name: &str) -> String {
    resp.headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find_map(|raw| {
            let first = raw.split(';').next()?.trim();
            let (k, v) = first.split_once('=')?;
            if k == name {
                Some(v.to_string())
            } else {
                None
            }
        })
        .expect("expected Set-Cookie header")
}

async fn next_ws_json(
    ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> serde_json::Value {
    let frame = tokio::time::timeout(std::time::Duration::from_secs(3), ws.next())
        .await
        .expect("timeout waiting for ws message")
        .expect("ws stream ended")
        .expect("ws error");
    match frame {
        WsMessage::Text(txt) => serde_json::from_str(&txt).expect("valid json"),
        other => panic!("unexpected ws frame: {other:?}"),
    }
}

async fn connect_ws(
    url: String,
    origin: String,
    cookie: String,
) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    let mut req = url.into_client_request().unwrap();
    req.headers_mut().insert("Origin", origin.parse().unwrap());
    req.headers_mut().insert("Cookie", cookie.parse().unwrap());
    let (ws, _) = tokio_tungstenite::connect_async(req)
        .await
        .expect("ws connect should succeed");
    ws
}

async fn pair_controller(servers: &RunningServers, name: &str) -> (String, String) {
    let issued = auth::issue_pairing_code(&servers.state.store, name, DeviceRole::Controller, 300)
        .await
        .unwrap();
    let client = Client::new();
    let origin = format!("http://{}", servers.control_addr);
    let resp = client
        .post(format!("http://{}/api/auth/pair", servers.control_addr))
        .header("Origin", &origin)
        .json(&serde_json::json!({ "code": issued.code }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let token = extract_set_cookie(&resp, CONTROLLER_COOKIE_NAME);
    let body: serde_json::Value = resp.json().await.unwrap();
    (body["device_id"].as_str().unwrap().to_string(), token)
}

async fn pair_display(servers: &RunningServers, name: &str) -> (String, String) {
    let issued = auth::issue_pairing_code(&servers.state.store, name, DeviceRole::Display, 300)
        .await
        .unwrap();
    let client = Client::new();
    let origin = format!("http://{}", servers.display_addr);
    let resp = client
        .post(format!("http://{}/api/display/auth", servers.display_addr))
        .header("Origin", &origin)
        .json(&serde_json::json!({ "code": issued.code }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let token = extract_set_cookie(&resp, DISPLAY_COOKIE_NAME);
    let body: serde_json::Value = resp.json().await.unwrap();
    (body["device_id"].as_str().unwrap().to_string(), token)
}

#[test]
fn cli_ops_commands_parse_cleanly() {
    // Serve invocation matching docs/runbook.md isolated verification & live profile flags.
    let serve = Cli::try_parse_from([
        "jarvis",
        "serve",
        "--profile",
        "live",
        "--control-addr",
        "127.0.0.1:8787",
        "--display-addr",
        "127.0.0.1:8788",
        "--data-dir",
        "/tmp/jarvis-data",
        "--db-path",
        "/tmp/jarvis-data/jarvis.sqlite",
        "--control-origin",
        "https://mac.tailnet.ts.net,http://127.0.0.1:8787",
        "--display-origin",
        "http://127.0.0.1:8788",
        "--timezone",
        "America/Los_Angeles",
        "--ha-url",
        "ws://homeassistant.local:8123/api/websocket",
        "--ha-token",
        "test-token",
        "--ha-scene-entity",
        "scene.kitchen_evening",
        "--ha-scene-name",
        "Kitchen Evening",
    ])
    .expect("serve CLI flags must parse");
    assert!(matches!(serve.command, Command::Serve(_)));

    // Admin pairing, display code, list, revoke, backup, restore, invalidate-sessions
    let pair = Cli::try_parse_from([
        "jarvis",
        "admin",
        "pair-code",
        "--device-name",
        "Sarah iPhone",
        "--ttl-seconds",
        "300",
        "--db-path",
        "/tmp/jarvis.sqlite",
    ])
    .expect("admin pair-code must parse");
    assert!(matches!(
        pair.command,
        Command::Admin(a) if matches!(a.action, AdminAction::PairCode { .. })
    ));

    let display = Cli::try_parse_from([
        "jarvis",
        "admin",
        "display-code",
        "--device-name",
        "Mac Presentation Window",
        "--ttl-seconds",
        "300",
        "--db-path",
        "/tmp/jarvis.sqlite",
    ])
    .expect("admin display-code must parse");
    assert!(matches!(
        display.command,
        Command::Admin(a) if matches!(a.action, AdminAction::DisplayCode { .. })
    ));

    let list = Cli::try_parse_from([
        "jarvis",
        "admin",
        "list-devices",
        "--db-path",
        "/tmp/jarvis.sqlite",
    ])
    .expect("admin list-devices must parse");
    assert!(matches!(
        list.command,
        Command::Admin(a) if matches!(a.action, AdminAction::ListDevices { .. })
    ));

    let revoke = Cli::try_parse_from([
        "jarvis",
        "admin",
        "revoke-device",
        "--id",
        "dev-123",
        "--db-path",
        "/tmp/jarvis.sqlite",
    ])
    .expect("admin revoke-device must parse");
    assert!(matches!(
        revoke.command,
        Command::Admin(a) if matches!(a.action, AdminAction::RevokeDevice { .. })
    ));

    let backup = Cli::try_parse_from([
        "jarvis",
        "admin",
        "backup",
        "--db-path",
        "/tmp/jarvis.sqlite",
        "--dest",
        "/tmp/backup.sqlite",
    ])
    .expect("admin backup must parse");
    assert!(matches!(
        backup.command,
        Command::Admin(a) if matches!(a.action, AdminAction::Backup { .. })
    ));

    let restore = Cli::try_parse_from([
        "jarvis",
        "admin",
        "restore",
        "--src",
        "/tmp/backup.sqlite",
        "--db-path",
        "/tmp/jarvis.sqlite",
        "--invalidate-sessions",
    ])
    .expect("admin restore with --invalidate-sessions must parse");
    assert!(matches!(
        restore.command,
        Command::Admin(a) if matches!(a.action, AdminAction::Restore { invalidate_sessions: true, .. })
    ));

    let invalidate = Cli::try_parse_from([
        "jarvis",
        "admin",
        "invalidate-sessions",
        "--db-path",
        "/tmp/jarvis.sqlite",
    ])
    .expect("admin invalidate-sessions must parse");
    assert!(matches!(
        invalidate.command,
        Command::Admin(a) if matches!(a.action, AdminAction::InvalidateSessions { .. })
    ));
}

#[tokio::test]
async fn mid_request_crash_restart_marks_interrupted_preserves_receipt_and_prevents_duplicates() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("crash-recovery.sqlite");
    let clock = Arc::new(FakeClock::new(
        Utc.with_ymd_and_hms(2026, 12, 19, 16, 0, 0).unwrap(),
    ));

    // Instance 1: pair Phone A and simulate an in-flight turn where step 0 committed Coffee,
    // step 1 never finished, and a second turn was still pending when the process died.
    let servers1 = spawn_servers(Config::for_tests(db_path.clone()), clock.clone())
        .await
        .unwrap();
    let (phone_a_id, phone_a_token) = pair_controller(&servers1, "Phone A").await;

    let now_str = format_utc(clock.now_utc());
    let dev_id_clone = phone_a_id.clone();
    let now_clone = now_str.clone();
    let mid_payload_hash = hex::encode(Sha256::digest(
        b"text:Add coffee to groceries and show the list",
    ));
    servers1
        .state
        .store
        .conn()
        .call(move |conn| {
            conn.execute(
                "INSERT INTO turns (turn_id, device_id, status, transcript, response_text, payload_hash, created_at, updated_at)
                 VALUES ('turn-mid-crash', ?1, 'running', 'Add coffee to groceries and show the list', NULL, ?3, ?2, ?2)",
                rusqlite::params![&dev_id_clone, &now_clone, &mid_payload_hash],
            )?;
            conn.execute(
                "INSERT INTO turns (turn_id, device_id, status, transcript, response_text, payload_hash, created_at, updated_at)
                 VALUES ('turn-pending-crash', ?1, 'pending', NULL, '', 'hash-pending', ?2, ?2)",
                rusqlite::params![&dev_id_clone, &now_clone],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    // Commit step 0 ("Add coffee") for the running turn right before simulated crash.
    let step0 = groceries::add_grocery(
        &servers1.state.store,
        &phone_a_id,
        ReceiptContext::TurnStep {
            turn_id: "turn-mid-crash".to_string(),
            step_index: 0,
            normalized_action_key: Some("groceries.add:coffee".to_string()),
        },
        "hash-step-0",
        "Coffee",
        None,
    )
    .await
    .unwrap();
    assert!(step0.mutated);
    let committed_receipt_id = step0.receipt.receipt_id.clone();

    // Simulate kill/shutdown without finalizing the two turns.
    servers1.shutdown().await;

    // Advance clock slightly and restart server against the same SQLite DB.
    clock.advance(Duration::seconds(10));
    let servers2 = spawn_servers(Config::for_tests(db_path.clone()), clock.clone())
        .await
        .unwrap();

    let client = Client::new();
    let origin = format!("http://{}", servers2.control_addr);
    let cookie = format!("{CONTROLLER_COOKIE_NAME}={phone_a_token}");

    // 1. GET /api/turns/turn-mid-crash reports `interrupted` AND returns the committed receipt.
    let get_mid: TurnResponse = client
        .get(format!(
            "http://{}/api/turns/turn-mid-crash",
            servers2.control_addr
        ))
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(get_mid.status, "interrupted");
    assert_eq!(get_mid.receipts.len(), 1);
    assert_eq!(get_mid.receipts[0].receipt_id, committed_receipt_id);
    assert_eq!(get_mid.receipts[0].operation, "groceries.add");
    assert_eq!(get_mid.receipts[0].item.as_ref().unwrap().name, "Coffee");
    assert!(
        get_mid.response_text.to_lowercase().contains("interrupted"),
        "expected interruption guidance, got: {}",
        get_mid.response_text
    );

    // 2. Pending turn with no receipts is also marked `interrupted` with empty receipts.
    let get_pending: TurnResponse = client
        .get(format!(
            "http://{}/api/turns/turn-pending-crash",
            servers2.control_addr
        ))
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(get_pending.status, "interrupted");
    assert!(get_pending.receipts.is_empty());
    assert!(
        get_pending
            .response_text
            .to_lowercase()
            .contains("interrupted"),
        "empty response_text on interrupted turn should still produce interruption guidance"
    );

    // 3. Re-posting the same interrupted turn_id returns the stored interrupted response and
    //    existing receipt without auto-replaying or duplicating Coffee.
    let retry_mid: TurnResponse = client
        .post(format!("http://{}/api/turns", servers2.control_addr))
        .header("Origin", &origin)
        .header("Cookie", &cookie)
        .json(&serde_json::json!({
            "turn_id": "turn-mid-crash",
            "text": "Add coffee to groceries and show the list"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(retry_mid.status, "interrupted");
    assert_eq!(retry_mid.receipts.len(), 1);
    assert_eq!(retry_mid.receipts[0].receipt_id, committed_receipt_id);

    // 4. Issuing a NEW turn requesting the same item does not duplicate Coffee.
    let fresh_same: TurnResponse = client
        .post(format!("http://{}/api/turns", servers2.control_addr))
        .header("Origin", &origin)
        .header("Cookie", &cookie)
        .json(&serde_json::json!({
            "turn_id": "turn-after-crash-1",
            "text": "Add coffee to groceries and show the list"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fresh_same.status, "completed");
    assert!(fresh_same
        .receipts
        .iter()
        .any(|r| r.operation == "groceries.add" && r.status == "already_on_list"));

    let snap: Snapshot = client
        .get(format!("http://{}/api/snapshot", servers2.control_addr))
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap.groceries.len(), 1);
    assert_eq!(snap.groceries[0].name, "Coffee");

    // 5. A new turn for a distinct item works cleanly after recovery.
    let fresh_new: TurnResponse = client
        .post(format!("http://{}/api/turns", servers2.control_addr))
        .header("Origin", &origin)
        .header("Cookie", &cookie)
        .json(&serde_json::json!({
            "turn_id": "turn-after-crash-2",
            "text": "Add oat milk"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fresh_new.status, "completed");

    let snap2: Snapshot = client
        .get(format!("http://{}/api/snapshot", servers2.control_addr))
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap2.groceries.len(), 2);

    servers2.shutdown().await;
}

#[tokio::test]
async fn no_stale_presentation_reappears_after_server_restart() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("display-restart.sqlite");
    let clock = Arc::new(FakeClock::new(
        Utc.with_ymd_and_hms(2026, 12, 19, 17, 0, 0).unwrap(),
    ));

    // Instance 1: pair controller + display, add Coffee, enable session, show groceries.
    let servers1 = spawn_servers(Config::for_tests(db_path.clone()), clock.clone())
        .await
        .unwrap();
    let (_ctrl_id, ctrl_token) = pair_controller(&servers1, "Phone").await;
    let (_disp_id, disp_token) = pair_display(&servers1, "Mac Display").await;

    let client = Client::new();
    let ctrl_origin1 = format!("http://{}", servers1.control_addr);
    let disp_origin1 = format!("http://{}", servers1.display_addr);
    let ctrl_cookie = format!("{CONTROLLER_COOKIE_NAME}={ctrl_token}");
    let disp_cookie = format!("{DISPLAY_COOKIE_NAME}={disp_token}");

    let add_rec: OperationReceipt = client
        .post(format!("http://{}/api/commands", servers1.control_addr))
        .header("Origin", &ctrl_origin1)
        .header("Cookie", &ctrl_cookie)
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "groceries.add",
            "args": { "name": "Coffee" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(add_rec.status, "ok");

    let mut disp_ws1 = connect_ws(
        format!("ws://{}/ws", servers1.display_addr),
        disp_origin1.clone(),
        disp_cookie.clone(),
    )
    .await;
    let init1 = next_ws_json(&mut disp_ws1).await;
    assert_eq!(init1["card"], "blank");

    let en1: serde_json::Value = client
        .post(format!(
            "http://{}/api/display/session/enable",
            servers1.display_addr
        ))
        .header("Origin", &disp_origin1)
        .header("Cookie", &disp_cookie)
        .json(&serde_json::json!({ "test_card_confirmed": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let old_session_id = en1["session_id"].as_str().unwrap().to_string();
    let _ = next_ws_json(&mut disp_ws1).await;

    // Show groceries and complete render_ack -> ack_confirmed so the card is actively visible.
    let show_fut = client
        .post(format!("http://{}/api/commands", servers1.control_addr))
        .header("Origin", &ctrl_origin1)
        .header("Cookie", &ctrl_cookie)
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "display.show_groceries",
            "args": {}
        }))
        .send();

    let ack_fut = async {
        let show_msg = next_ws_json(&mut disp_ws1).await;
        assert_eq!(show_msg["type"], "show_groceries");
        let cmd_id = show_msg["command_id"].as_str().unwrap().to_string();
        disp_ws1
            .send(WsMessage::Text(
                serde_json::json!({
                    "type": "render_ack",
                    "command_id": cmd_id,
                    "presentation_session_id": old_session_id,
                    "revision": 1
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
        let confirmed = next_ws_json(&mut disp_ws1).await;
        assert_eq!(confirmed["type"], "ack_confirmed");
    };

    let (show_resp, ()) = tokio::join!(show_fut, ack_fut);
    let show_rec: OperationReceipt = show_resp.unwrap().json().await.unwrap();
    assert_eq!(show_rec.status, "ok");

    let snap_before: Snapshot = client
        .get(format!("http://{}/api/snapshot", servers1.control_addr))
        .header("Cookie", &ctrl_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap_before.display.status, "ready");
    assert_eq!(snap_before.display.active_card, "groceries");

    // Shut down server 1 while groceries are actively displayed, then restart server 2.
    drop(disp_ws1);
    servers1.shutdown().await;

    let servers2 = spawn_servers(Config::for_tests(db_path.clone()), clock.clone())
        .await
        .unwrap();
    let ctrl_origin2 = format!("http://{}", servers2.control_addr);
    let disp_origin2 = format!("http://{}", servers2.display_addr);

    // 1. Snapshot reports display unavailable and blank; durable groceries survived.
    let snap_after: Snapshot = client
        .get(format!("http://{}/api/snapshot", servers2.control_addr))
        .header("Cookie", &ctrl_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap_after.groceries.len(), 1);
    assert_eq!(snap_after.groceries[0].name, "Coffee");
    assert_eq!(snap_after.display.status, "unavailable");
    assert_eq!(snap_after.display.label, "Set up AirPlay");
    assert!(snap_after.display.session_id.is_none());
    assert_eq!(snap_after.display.active_card, "blank");

    // 2. Showing groceries fails with display_unavailable until a new session is explicitly enabled.
    let show_unavail: OperationReceipt = client
        .post(format!("http://{}/api/commands", servers2.control_addr))
        .header("Origin", &ctrl_origin2)
        .header("Cookie", &ctrl_cookie)
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "display.show_groceries",
            "args": {}
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(show_unavail.status, "display_unavailable");

    // 3. Reconnecting the Mac Display WebSocket receives `blank` with no session_id (no stale card!).
    let mut disp_ws2 = connect_ws(
        format!("ws://{}/ws", servers2.display_addr),
        disp_origin2.clone(),
        disp_cookie.clone(),
    )
    .await;
    let init2 = next_ws_json(&mut disp_ws2).await;
    assert_eq!(init2["type"], "display_state");
    assert_eq!(init2["card"], "blank");
    assert!(init2["session_id"].is_null());

    // 4. Explicitly confirming & enabling a fresh session restores display capability cleanly.
    let en2: serde_json::Value = client
        .post(format!(
            "http://{}/api/display/session/enable",
            servers2.display_addr
        ))
        .header("Origin", &disp_origin2)
        .header("Cookie", &disp_cookie)
        .json(&serde_json::json!({ "test_card_confirmed": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let new_session_id = en2["session_id"].as_str().unwrap().to_string();
    assert_ne!(new_session_id, old_session_id);
    let _ = next_ws_json(&mut disp_ws2).await;

    let snap_re_enabled: Snapshot = client
        .get(format!("http://{}/api/snapshot", servers2.control_addr))
        .header("Cookie", &ctrl_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap_re_enabled.display.status, "ready");
    assert_eq!(snap_re_enabled.display.label, "Mac window ready");

    drop(disp_ws2);
    servers2.shutdown().await;
}

#[tokio::test]
async fn online_backup_isolated_restore_preserves_data_and_keeps_post_snapshot_revoked_device_denied(
) {
    let dir = TempDir::new().unwrap();
    let live_db = dir.path().join("live.sqlite");
    let backup_file = dir.path().join("nightly-backup.sqlite");
    let restored_db = dir.path().join("isolated-restored.sqlite");

    let clock = Arc::new(FakeClock::new(
        Utc.with_ymd_and_hms(2026, 12, 19, 15, 0, 0).unwrap(),
    ));

    // Instance 1: live service with Phone A, Phone B, Mac Display, and an unused pairing code.
    let servers1 = spawn_servers(Config::for_tests(live_db.clone()), clock.clone())
        .await
        .unwrap();
    let (_phone_a_id, phone_a_old_token) = pair_controller(&servers1, "Phone A").await;
    let (phone_b_id, phone_b_old_token) = pair_controller(&servers1, "Phone B").await;
    let (_disp_id, disp_old_token) = pair_display(&servers1, "Mac Display").await;

    let unused_pre_backup_code = auth::issue_pairing_code(
        &servers1.state.store,
        "Unused Phone C",
        DeviceRole::Controller,
        300,
    )
    .await
    .unwrap();

    let client = Client::new();
    let origin1 = format!("http://{}", servers1.control_addr);
    let cookie_a_old = format!("{CONTROLLER_COOKIE_NAME}={phone_a_old_token}");
    let cookie_b_old = format!("{CONTROLLER_COOKIE_NAME}={phone_b_old_token}");
    let cookie_disp_old = format!("{DISPLAY_COOKIE_NAME}={disp_old_token}");

    // Add groceries & check off one item across Phone A and Phone B.
    let coffee_rec: OperationReceipt = client
        .post(format!("http://{}/api/commands", servers1.control_addr))
        .header("Origin", &origin1)
        .header("Cookie", &cookie_a_old)
        .json(&serde_json::json!({
            "request_id": "live-add-coffee",
            "operation": "groceries.add",
            "args": { "name": "Coffee", "quantity": "1 bag" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(coffee_rec.status, "ok");

    let milk_rec: OperationReceipt = client
        .post(format!("http://{}/api/commands", servers1.control_addr))
        .header("Origin", &origin1)
        .header("Cookie", &cookie_a_old)
        .json(&serde_json::json!({
            "request_id": "live-add-milk",
            "operation": "groceries.add",
            "args": { "name": "Milk" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let milk_id = milk_rec.item.unwrap().id;

    let check_rec: OperationReceipt = client
        .post(format!("http://{}/api/commands", servers1.control_addr))
        .header("Origin", &origin1)
        .header("Cookie", &cookie_b_old)
        .json(&serde_json::json!({
            "request_id": "live-check-milk",
            "operation": "groceries.set_checked",
            "args": { "id": milk_id, "checked": true }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(check_rec.status, "ok");

    // Create two reminders: one due soon (becomes `due` before backup), one scheduled later.
    let r_soon: OperationReceipt = client
        .post(format!("http://{}/api/commands", servers1.control_addr))
        .header("Origin", &origin1)
        .header("Cookie", &cookie_a_old)
        .json(&serde_json::json!({
            "request_id": "live-rem-1",
            "operation": "reminders.create",
            "args": { "title": "Water plants", "local_datetime": "2026-12-19 07:10" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r_soon.status, "ok");

    let r_later: OperationReceipt = client
        .post(format!("http://{}/api/commands", servers1.control_addr))
        .header("Origin", &origin1)
        .header("Cookie", &cookie_a_old)
        .json(&serde_json::json!({
            "request_id": "live-rem-2",
            "operation": "reminders.create",
            "args": { "title": "Take out trash", "local_datetime": "2026-12-19 09:00" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r_later.status, "ok");

    // Advance 15 minutes so "Water plants" becomes `due` before backup.
    clock.advance(Duration::minutes(15));
    let marked = servers1.state.check_due_reminders_now().await.unwrap();
    assert_eq!(marked, 1);

    // Take an online SQLite backup while live service is running (Phone B is still active here!).
    servers1
        .state
        .store
        .backup_to_path(&backup_file)
        .await
        .unwrap();

    // AFTER the backup snapshot, revoke Phone B on the live server!
    let revoked = servers1.state.revoke_device(&phone_b_id).await.unwrap();
    assert!(revoked);
    assert_eq!(
        client
            .get(format!("http://{}/api/snapshot", servers1.control_addr))
            .header("Cookie", &cookie_b_old)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    servers1.shutdown().await;

    // Restore the pre-revocation backup into an isolated DB path.
    // `restore_from_path` mandatorily invalidates ALL restored sessions and unused pairing codes.
    let restored_store = Store::restore_from_path(&backup_file, &restored_db, clock.clone())
        .await
        .unwrap();

    // Verify groceries, receipts, and reminders all survived in the restored DB.
    let restored_list = groceries::list_groceries(&restored_store).await.unwrap();
    assert_eq!(restored_list.revision, 3);
    assert_eq!(restored_list.items.len(), 2);
    let coffee = restored_list
        .items
        .iter()
        .find(|i| i.name == "Coffee")
        .unwrap();
    assert_eq!(coffee.quantity.as_deref(), Some("1 bag"));
    assert!(!coffee.checked);
    let milk = restored_list
        .items
        .iter()
        .find(|i| i.name == "Milk")
        .unwrap();
    assert!(milk.checked);

    let restored_reminders = reminders::list_reminders(&restored_store).await.unwrap();
    assert_eq!(restored_reminders.len(), 2);
    assert_eq!(
        restored_reminders
            .iter()
            .find(|r| r.title == "Water plants")
            .unwrap()
            .state,
        "due"
    );
    assert_eq!(
        restored_reminders
            .iter()
            .find(|r| r.title == "Take out trash")
            .unwrap()
            .state,
        "scheduled"
    );

    let receipt_count: i64 = restored_store
        .conn()
        .call(|c| {
            c.query_row("SELECT COUNT(*) FROM operation_receipts", [], |r| r.get(0))
                .map_err(tokio_rusqlite::Error::from)
        })
        .await
        .unwrap();
    assert_eq!(receipt_count, 5);
    drop(restored_store);

    // Start a fresh server against the restored DB.
    let servers2 = spawn_servers(Config::for_tests(restored_db.clone()), clock.clone())
        .await
        .unwrap();
    let origin2 = format!("http://{}", servers2.control_addr);
    let disp_origin2 = format!("http://{}", servers2.display_addr);

    // Phone B (revoked AFTER snapshot) MUST be denied (401).
    assert_eq!(
        client
            .get(format!("http://{}/api/snapshot", servers2.control_addr))
            .header("Cookie", &cookie_b_old)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .post(format!("http://{}/api/commands", servers2.control_addr))
            .header("Origin", &origin2)
            .header("Cookie", &cookie_b_old)
            .json(&serde_json::json!({
                "request_id": "revoked-b-write",
                "operation": "groceries.add",
                "args": { "name": "Unauthorized" }
            }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // Phone A's pre-restore cookie MUST also be denied (401) until re-paired.
    assert_eq!(
        client
            .get(format!("http://{}/api/snapshot", servers2.control_addr))
            .header("Cookie", &cookie_a_old)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // Mac Display's pre-restore cookie MUST also be denied (401) until re-paired.
    assert_eq!(
        client
            .post(format!(
                "http://{}/api/display/session/enable",
                servers2.display_addr
            ))
            .header("Origin", &disp_origin2)
            .header("Cookie", &cookie_disp_old)
            .json(&serde_json::json!({ "test_card_confirmed": true }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // Unused pre-restore pairing code MUST be denied (401).
    assert_eq!(
        client
            .post(format!("http://{}/api/auth/pair", servers2.control_addr))
            .header("Origin", &origin2)
            .json(&serde_json::json!({ "code": unused_pre_backup_code.code }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // Re-pair ONLY approved Phone A -> full access resumes while Phone B stays denied.
    let (_phone_a_new_id, phone_a_new_token) =
        pair_controller(&servers2, "Phone A Re-paired").await;
    let cookie_a_new = format!("{CONTROLLER_COOKIE_NAME}={phone_a_new_token}");

    let snap_restored: Snapshot = client
        .get(format!("http://{}/api/snapshot", servers2.control_addr))
        .header("Cookie", &cookie_a_new)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap_restored.groceries.len(), 2);
    assert_eq!(snap_restored.reminders.len(), 2);

    let eggs_rec: OperationReceipt = client
        .post(format!("http://{}/api/commands", servers2.control_addr))
        .header("Origin", &origin2)
        .header("Cookie", &cookie_a_new)
        .json(&serde_json::json!({
            "request_id": "post-restore-eggs",
            "operation": "groceries.add",
            "args": { "name": "Eggs" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(eggs_rec.status, "ok");

    // Phone B STILL remains denied.
    assert_eq!(
        client
            .get(format!("http://{}/api/snapshot", servers2.control_addr))
            .header("Cookie", &cookie_b_old)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    servers2.shutdown().await;
}

#[tokio::test]
async fn due_reminders_survive_offline_downtime_and_multiple_restarts_without_duplicating() {
    let dir = TempDir::new().unwrap();
    let db_path: PathBuf = dir.path().join("reminders-restart.sqlite");

    // 2026-12-19 07:00 PST = 2026-12-19T15:00:00Z
    let clock = Arc::new(FakeClock::new(
        Utc.with_ymd_and_hms(2026, 12, 19, 15, 0, 0).unwrap(),
    ));

    // Instance 1: pair Phone A and create two scheduled reminders.
    let servers1 = spawn_servers(Config::for_tests(db_path.clone()), clock.clone())
        .await
        .unwrap();
    let (_phone_id, phone_token) = pair_controller(&servers1, "Phone A").await;
    let cookie = format!("{CONTROLLER_COOKIE_NAME}={phone_token}");
    let client = Client::new();
    let origin1 = format!("http://{}", servers1.control_addr);

    let r1: OperationReceipt = client
        .post(format!("http://{}/api/commands", servers1.control_addr))
        .header("Origin", &origin1)
        .header("Cookie", &cookie)
        .json(&serde_json::json!({
            "request_id": "rem-trash",
            "operation": "reminders.create",
            "args": { "title": "Take out trash", "local_datetime": "2026-12-19 08:00" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let trash_id = r1.reminder.unwrap().id;

    let r2: OperationReceipt = client
        .post(format!("http://{}/api/commands", servers1.control_addr))
        .header("Origin", &origin1)
        .header("Cookie", &cookie)
        .json(&serde_json::json!({
            "request_id": "rem-dentist",
            "operation": "reminders.create",
            "args": { "title": "Call dentist", "local_datetime": "2026-12-19 10:00" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r2.status, "ok");

    // Shut down server while both reminders are still in the future.
    servers1.shutdown().await;

    // Advance FakeClock 90 minutes while service is DOWN (now 08:30 PST = 16:30Z).
    clock.advance(Duration::minutes(90));

    // Restart #1: startup recovery immediately marks "Take out trash" as `due` once.
    let servers2 = spawn_servers(Config::for_tests(db_path.clone()), clock.clone())
        .await
        .unwrap();
    let snap2: Snapshot = client
        .get(format!("http://{}/api/snapshot", servers2.control_addr))
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap2.reminders.len(), 2);
    let due_items2: Vec<_> = snap2
        .reminders
        .iter()
        .filter(|r| r.state == "due")
        .collect();
    assert_eq!(due_items2.len(), 1);
    assert_eq!(due_items2[0].id, trash_id);
    assert_eq!(due_items2[0].title, "Take out trash");
    assert_eq!(
        snap2
            .reminders
            .iter()
            .find(|r| r.title == "Call dentist")
            .unwrap()
            .state,
        "scheduled"
    );
    servers2.shutdown().await;

    // Restart #2 while still unacknowledged: still exactly ONE due reminder card, no duplicates.
    clock.advance(Duration::minutes(5));
    let servers3 = spawn_servers(Config::for_tests(db_path.clone()), clock.clone())
        .await
        .unwrap();
    let origin3 = format!("http://{}", servers3.control_addr);
    let snap3: Snapshot = client
        .get(format!("http://{}/api/snapshot", servers3.control_addr))
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap3.reminders.len(), 2);
    let due_items3: Vec<_> = snap3
        .reminders
        .iter()
        .filter(|r| r.state == "due")
        .collect();
    assert_eq!(due_items3.len(), 1);
    assert_eq!(due_items3[0].id, trash_id);

    // Acknowledge the due reminder and restart #3 -> remains acknowledged.
    let ack: OperationReceipt = client
        .post(format!("http://{}/api/commands", servers3.control_addr))
        .header("Origin", &origin3)
        .header("Cookie", &cookie)
        .json(&serde_json::json!({
            "request_id": "ack-trash",
            "operation": "reminders.acknowledge",
            "args": { "id": trash_id }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ack.status, "ok");
    servers3.shutdown().await;

    let servers4 = spawn_servers(Config::for_tests(db_path), clock.clone())
        .await
        .unwrap();
    let snap4: Snapshot = client
        .get(format!("http://{}/api/snapshot", servers4.control_addr))
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        snap4
            .reminders
            .iter()
            .find(|r| r.id == trash_id)
            .unwrap()
            .state,
        "acknowledged"
    );
    servers4.shutdown().await;
}
