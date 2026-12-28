use chrono::{Duration, TimeZone, Utc};
use futures_util::{SinkExt, StreamExt};
use jarvis::auth::{self, DeviceRole, CONTROLLER_COOKIE_NAME, DISPLAY_COOKIE_NAME};
use jarvis::clock::FakeClock;
use jarvis::config::Config;
use jarvis::display::detect_room_reference;
use jarvis::groceries;
use jarvis::server::{spawn_servers, RunningServers, Snapshot};
use jarvis::store::{OperationReceipt, Store};
use reqwest::{Client, StatusCode};
use std::sync::Arc;
use tempfile::TempDir;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use uuid::Uuid;

struct AccessHarness {
    _dir: TempDir,
    servers: RunningServers,
    clock: Arc<FakeClock>,
}

impl AccessHarness {
    async fn start_with_ack_timeout(ack_timeout_ms: u64) -> Self {
        let dir = TempDir::new().expect("create tempdir");
        let db_path = dir.path().join("jarvis.sqlite");
        let mut config = Config::for_tests(db_path);
        config.display_ack_timeout_ms = ack_timeout_ms;
        let clock = Arc::new(FakeClock::new(
            Utc.with_ymd_and_hms(2026, 12, 18, 22, 0, 0).unwrap(),
        ));
        let servers = spawn_servers(config, clock.clone())
            .await
            .expect("spawn servers");
        Self {
            _dir: dir,
            servers,
            clock,
        }
    }

    async fn start() -> Self {
        Self::start_with_ack_timeout(3000).await
    }

    fn control_url(&self, path: &str) -> String {
        format!("http://{}{}", self.servers.control_addr, path)
    }

    fn display_url(&self, path: &str) -> String {
        format!("http://{}{}", self.servers.display_addr, path)
    }

    fn control_origin(&self) -> String {
        format!("http://{}", self.servers.control_addr)
    }

    fn display_origin(&self) -> String {
        format!("http://{}", self.servers.display_addr)
    }

    async fn pair_controller(&self, name: &str) -> (Client, String, String) {
        let issued =
            auth::issue_pairing_code(&self.servers.state.store, name, DeviceRole::Controller, 300)
                .await
                .unwrap();
        let client = Client::builder().cookie_store(true).build().unwrap();
        let resp = client
            .post(self.control_url("/api/auth/pair"))
            .header("Origin", self.control_origin())
            .json(&serde_json::json!({ "code": issued.code }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let token = extract_set_cookie(&resp, CONTROLLER_COOKIE_NAME);
        let body: serde_json::Value = resp.json().await.unwrap();
        (
            client,
            body["device_id"].as_str().unwrap().to_string(),
            token,
        )
    }

    async fn pair_display(&self, name: &str) -> (Client, String, String) {
        let issued =
            auth::issue_pairing_code(&self.servers.state.store, name, DeviceRole::Display, 300)
                .await
                .unwrap();
        let client = Client::builder().cookie_store(true).build().unwrap();
        let resp = client
            .post(self.display_url("/api/display/auth"))
            .header("Origin", self.display_origin())
            .json(&serde_json::json!({ "code": issued.code }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let token = extract_set_cookie(&resp, DISPLAY_COOKIE_NAME);
        let body: serde_json::Value = resp.json().await.unwrap();
        (
            client,
            body["device_id"].as_str().unwrap().to_string(),
            token,
        )
    }

    async fn connect_ws(
        &self,
        url: String,
        origin: Option<String>,
        cookie: Option<String>,
    ) -> Result<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        tokio_tungstenite::tungstenite::Error,
    > {
        let mut req = url.into_client_request().unwrap();
        if let Some(o) = origin {
            req.headers_mut().insert("Origin", o.parse().unwrap());
        }
        if let Some(c) = cookie {
            req.headers_mut().insert("Cookie", c.parse().unwrap());
        }
        let (ws, _) = tokio_tungstenite::connect_async(req).await?;
        Ok(ws)
    }
}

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

#[tokio::test]
async fn expired_and_reused_pairing_codes_rejected_401() {
    let h = AccessHarness::start().await;
    let client = Client::new();

    // Expired code
    let expiring = auth::issue_pairing_code(
        &h.servers.state.store,
        "Late Phone",
        DeviceRole::Controller,
        60,
    )
    .await
    .unwrap();
    h.clock.advance(Duration::seconds(61));
    let resp = client
        .post(h.control_url("/api/auth/pair"))
        .header("Origin", h.control_origin())
        .json(&serde_json::json!({ "code": expiring.code }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // Single-use code: first succeeds, second fails with 401.
    let single = auth::issue_pairing_code(
        &h.servers.state.store,
        "Phone Once",
        DeviceRole::Controller,
        300,
    )
    .await
    .unwrap();
    let ok_resp = client
        .post(h.control_url("/api/auth/pair"))
        .header("Origin", h.control_origin())
        .json(&serde_json::json!({ "code": single.code }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);

    let reuse_resp = client
        .post(h.control_url("/api/auth/pair"))
        .header("Origin", h.control_origin())
        .json(&serde_json::json!({ "code": single.code }))
        .send()
        .await
        .unwrap();
    assert_eq!(reuse_resp.status(), StatusCode::UNAUTHORIZED);

    h.servers.shutdown().await;
}

#[tokio::test]
async fn rate_limiting_triggers_429_and_recovers_after_window() {
    let h = AccessHarness::start().await;
    let client = Client::new();

    for i in 0..5 {
        let resp = client
            .post(h.control_url("/api/auth/pair"))
            .header("Origin", h.control_origin())
            .json(&serde_json::json!({ "code": format!("bad-code-{i}") }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    // 6th attempt is rate-limited (429) even with a valid code.
    let valid = auth::issue_pairing_code(
        &h.servers.state.store,
        "Real Phone",
        DeviceRole::Controller,
        300,
    )
    .await
    .unwrap();
    let blocked = client
        .post(h.control_url("/api/auth/pair"))
        .header("Origin", h.control_origin())
        .json(&serde_json::json!({ "code": valid.code }))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status(), StatusCode::TOO_MANY_REQUESTS);

    // Advance FakeClock past the 60s sliding window -> valid code now works.
    h.clock.advance(Duration::seconds(61));
    let allowed = client
        .post(h.control_url("/api/auth/pair"))
        .header("Origin", h.control_origin())
        .json(&serde_json::json!({ "code": valid.code }))
        .send()
        .await
        .unwrap();
    assert_eq!(allowed.status(), StatusCode::OK);

    h.servers.shutdown().await;
}

#[tokio::test]
async fn unpaired_and_cross_role_credentials_rejected() {
    let h = AccessHarness::start().await;
    let anon = Client::new();

    // Unpaired write & read rejected with 401.
    assert_eq!(
        anon.get(h.control_url("/api/snapshot"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        anon.post(h.control_url("/api/commands"))
            .header("Origin", h.control_origin())
            .json(&serde_json::json!({
                "request_id": "unpaired-1",
                "operation": "groceries.add",
                "args": { "name": "Coffee" }
            }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    let (_ctrl, _ctrl_id, ctrl_token) = h.pair_controller("Phone").await;
    let (_disp, _disp_id, disp_token) = h.pair_display("Mac Display").await;

    // Display cookie on controller port rejected (403).
    assert_eq!(
        anon.post(h.control_url("/api/commands"))
            .header("Origin", h.control_origin())
            .header("Cookie", format!("{DISPLAY_COOKIE_NAME}={disp_token}"))
            .json(&serde_json::json!({
                "request_id": "disp-write-1",
                "operation": "groceries.add",
                "args": { "name": "Sneaky" }
            }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // Even stuffing the display session token into the controller cookie name is rejected (403)
    // because role is derived strictly from SQLite.
    assert_eq!(
        anon.post(h.control_url("/api/commands"))
            .header("Origin", h.control_origin())
            .header("Cookie", format!("{CONTROLLER_COOKIE_NAME}={disp_token}"))
            .json(&serde_json::json!({
                "request_id": "disp-spoof-1",
                "operation": "groceries.add",
                "args": { "name": "Sneaky" }
            }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // Controller cookie on display port rejected (403).
    assert_eq!(
        anon.post(h.display_url("/api/display/session/enable"))
            .header("Origin", h.display_origin())
            .header("Cookie", format!("{CONTROLLER_COOKIE_NAME}={ctrl_token}"))
            .json(&serde_json::json!({ "test_card_confirmed": true }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // Stuffing controller token into display cookie name rejected (403).
    assert_eq!(
        anon.post(h.display_url("/api/display/session/enable"))
            .header("Origin", h.display_origin())
            .header("Cookie", format!("{DISPLAY_COOKIE_NAME}={ctrl_token}"))
            .json(&serde_json::json!({ "test_card_confirmed": true }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // Controller write route does not exist on display port (404).
    assert_eq!(
        anon.post(h.display_url("/api/commands"))
            .header("Origin", h.display_origin())
            .header("Cookie", format!("{DISPLAY_COOKIE_NAME}={disp_token}"))
            .json(&serde_json::json!({
                "request_id": "disp-port-write",
                "operation": "groceries.add",
                "args": { "name": "Nope" }
            }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );

    // Cross-role pairing codes rejected.
    let disp_code = auth::issue_pairing_code(
        &h.servers.state.store,
        "DisplayOnly",
        DeviceRole::Display,
        300,
    )
    .await
    .unwrap();
    assert_eq!(
        anon.post(h.control_url("/api/auth/pair"))
            .header("Origin", h.control_origin())
            .json(&serde_json::json!({ "code": disp_code.code }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    h.servers.shutdown().await;
}

#[tokio::test]
async fn unexpected_http_and_ws_origins_rejected_403() {
    let h = AccessHarness::start().await;
    let (ctrl, _, ctrl_token) = h.pair_controller("Phone").await;
    let (disp, _, disp_token) = h.pair_display("Mac").await;

    // HTTP POST with evil origin rejected (403).
    assert_eq!(
        ctrl.post(h.control_url("/api/commands"))
            .header("Origin", "https://evil.example")
            .json(&serde_json::json!({
                "request_id": "origin-1",
                "operation": "groceries.add",
                "args": { "name": "Coffee" }
            }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // HTTP POST to controller with display origin rejected (403).
    assert_eq!(
        ctrl.post(h.control_url("/api/commands"))
            .header("Origin", h.display_origin())
            .json(&serde_json::json!({
                "request_id": "origin-2",
                "operation": "groceries.add",
                "args": { "name": "Coffee" }
            }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // HTTP POST to display with controller origin rejected (403).
    assert_eq!(
        disp.post(h.display_url("/api/display/session/enable"))
            .header("Origin", h.control_origin())
            .json(&serde_json::json!({ "test_card_confirmed": true }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // Controller WS without Origin -> rejected (403).
    let no_origin_err = h
        .connect_ws(
            format!("ws://{}/ws", h.servers.control_addr),
            None,
            Some(format!("{CONTROLLER_COOKIE_NAME}={ctrl_token}")),
        )
        .await
        .expect_err("WS without Origin must fail");
    assert!(no_origin_err.to_string().contains("403"));

    // Controller WS with wrong Origin -> rejected (403).
    let wrong_origin_err = h
        .connect_ws(
            format!("ws://{}/ws", h.servers.control_addr),
            Some(h.display_origin()),
            Some(format!("{CONTROLLER_COOKIE_NAME}={ctrl_token}")),
        )
        .await
        .expect_err("WS with display Origin on controller port must fail");
    assert!(wrong_origin_err.to_string().contains("403"));

    // Display WS with controller Origin -> rejected (403).
    let disp_wrong_origin = h
        .connect_ws(
            format!("ws://{}/ws", h.servers.display_addr),
            Some(h.control_origin()),
            Some(format!("{DISPLAY_COOKIE_NAME}={disp_token}")),
        )
        .await
        .expect_err("Display WS with controller Origin must fail");
    assert!(disp_wrong_origin.to_string().contains("403"));

    h.servers.shutdown().await;
}

#[tokio::test]
async fn revoked_controller_rejected_on_http_and_active_ws_closed_immediately() {
    let h = AccessHarness::start().await;
    let (ctrl, device_id, token) = h.pair_controller("Revokable Phone").await;

    let mut ws = h
        .connect_ws(
            format!("ws://{}/ws", h.servers.control_addr),
            Some(h.control_origin()),
            Some(format!("{CONTROLLER_COOKIE_NAME}={token}")),
        )
        .await
        .unwrap();

    // Consume initial snapshot.
    let init = next_ws_json(&mut ws).await;
    assert_eq!(init["type"], "snapshot");

    // Revoke the device.
    let revoked = h.servers.state.revoke_device(&device_id).await.unwrap();
    assert!(revoked);

    // Active WebSocket must immediately receive {"type": "revoked"} and close.
    let revoked_msg = next_ws_json(&mut ws).await;
    assert_eq!(revoked_msg["type"], "revoked");

    let next_frame = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next())
        .await
        .expect("ws should close promptly");
    match next_frame {
        None | Some(Ok(WsMessage::Close(_))) | Some(Err(_)) => {}
        other => panic!("expected ws close after revocation, got {other:?}"),
    }

    // Subsequent HTTP calls must fail with 401.
    assert_eq!(
        ctrl.get(h.control_url("/api/snapshot"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        ctrl.post(h.control_url("/api/commands"))
            .header("Origin", h.control_origin())
            .json(&serde_json::json!({
                "request_id": "after-revoke",
                "operation": "groceries.add",
                "args": { "name": "Nope" }
            }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    h.servers.shutdown().await;
}

#[tokio::test]
async fn display_u3_test_card_show_live_updates_and_dismiss() {
    let h = AccessHarness::start().await;
    let (ctrl_a, _, _) = h.pair_controller("Phone A").await;
    let (ctrl_b, _, _) = h.pair_controller("Phone B").await;
    let (disp_http, _, disp_token) = h.pair_display("Mac Display").await;

    // Initially unavailable.
    let snap0: Snapshot = ctrl_a
        .get(h.control_url("/api/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap0.display.status, "unavailable");
    assert_eq!(snap0.display.label, "Set up AirPlay");

    // Test card confirmation is required.
    let reject_enable = disp_http
        .post(h.display_url("/api/display/session/enable"))
        .header("Origin", h.display_origin())
        .json(&serde_json::json!({ "test_card_confirmed": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(reject_enable.status(), StatusCode::BAD_REQUEST);

    // Connect display WS, request test card, confirm and enable session.
    let mut disp_ws = h
        .connect_ws(
            format!("ws://{}/ws", h.servers.display_addr),
            Some(h.display_origin()),
            Some(format!("{DISPLAY_COOKIE_NAME}={disp_token}")),
        )
        .await
        .unwrap();
    let init_state = next_ws_json(&mut disp_ws).await;
    assert_eq!(init_state["type"], "display_state");
    assert_eq!(init_state["card"], "blank");

    let tc_resp = disp_http
        .post(h.display_url("/api/display/session/test-card"))
        .header("Origin", h.display_origin())
        .json(&serde_json::json!({ "label": "A" }))
        .send()
        .await
        .unwrap();
    assert_eq!(tc_resp.status(), StatusCode::OK);
    let tc_state = next_ws_json(&mut disp_ws).await;
    assert_eq!(tc_state["type"], "display_state");
    assert_eq!(tc_state["card"], "test");

    let en_resp = disp_http
        .post(h.display_url("/api/display/session/enable"))
        .header("Origin", h.display_origin())
        .json(&serde_json::json!({ "test_card_confirmed": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(en_resp.status(), StatusCode::OK);
    let en_body: serde_json::Value = en_resp.json().await.unwrap();
    let session_id = en_body["session_id"].as_str().unwrap().to_string();
    assert_eq!(en_body["idle_timeout_seconds"], 120);
    let en_state = next_ws_json(&mut disp_ws).await;
    assert_eq!(en_state["type"], "display_state");
    assert_eq!(en_state["session_id"], session_id);

    // Controller sees display ready.
    let snap1: Snapshot = ctrl_a
        .get(h.control_url("/api/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap1.display.status, "ready");
    assert_eq!(snap1.display.label, "Mac window ready");

    // Add Coffee on Controller A.
    let add_rec: OperationReceipt = ctrl_a
        .post(h.control_url("/api/commands"))
        .header("Origin", h.control_origin())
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
    let coffee_id = add_rec.item.unwrap().id;

    // Show groceries from Controller A while Display WS handles handshake.
    let show_url = h.control_url("/api/commands");
    let show_origin = h.control_origin();
    let show_fut = ctrl_a
        .post(&show_url)
        .header("Origin", &show_origin)
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "display.show_groceries",
            "args": {}
        }))
        .send();

    let display_handshake = async {
        let msg = next_ws_json(&mut disp_ws).await;
        assert_eq!(msg["type"], "show_groceries");
        assert_eq!(msg["presentation_session_id"], session_id);
        assert_eq!(msg["revision"], 1);
        assert_eq!(msg["deadline_ms"], 3000);

        // Strictly approved household grocery fields only!
        let item_obj = msg["items"][0].as_object().unwrap();
        assert_eq!(item_obj.len(), 4);
        assert!(item_obj.contains_key("id"));
        assert!(item_obj.contains_key("name"));
        assert!(item_obj.contains_key("quantity"));
        assert!(item_obj.contains_key("checked"));

        let cmd_id = msg["command_id"].as_str().unwrap().to_string();
        disp_ws
            .send(WsMessage::Text(
                serde_json::json!({
                    "type": "render_ack",
                    "command_id": cmd_id,
                    "presentation_session_id": session_id,
                    "revision": 1
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();

        let confirmed = next_ws_json(&mut disp_ws).await;
        assert_eq!(confirmed["type"], "ack_confirmed");
        assert_eq!(confirmed["command_id"], cmd_id);
        assert_eq!(confirmed["presentation_session_id"], session_id);
    };

    let (show_resp, ()) = tokio::join!(show_fut, display_handshake);
    let show_receipt: OperationReceipt = show_resp.unwrap().json().await.unwrap();
    assert_eq!(show_receipt.status, "ok");

    // Controller B checks off Coffee -> Display receives live update_groceries.
    let _check_rec: OperationReceipt = ctrl_b
        .post(h.control_url("/api/commands"))
        .header("Origin", h.control_origin())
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

    let live_upd = next_ws_json(&mut disp_ws).await;
    assert_eq!(live_upd["type"], "update_groceries");
    assert_eq!(live_upd["revision"], 2);
    assert_eq!(live_upd["items"][0]["checked"], true);

    // Dismiss from phone -> Display receives blank(dismissed), session stays enabled.
    let dismiss_rec: OperationReceipt = ctrl_a
        .post(h.control_url("/api/commands"))
        .header("Origin", h.control_origin())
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
    assert_eq!(dismiss_rec.status, "ok");

    let blank_msg = next_ws_json(&mut disp_ws).await;
    assert_eq!(blank_msg["type"], "blank");
    assert_eq!(blank_msg["reason"], "dismissed");

    // End session from display -> Display receives blank(session_ended).
    assert_eq!(
        disp_http
            .post(h.display_url("/api/display/session/end"))
            .header("Origin", h.display_origin())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    let snap_ended: Snapshot = ctrl_a
        .get(h.control_url("/api/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap_ended.display.status, "unavailable");

    h.servers.shutdown().await;
}

#[tokio::test]
async fn display_u3_close_during_show_and_reject_stale_ack_after_reconnect() {
    let h = AccessHarness::start().await;
    let (ctrl, _, _) = h.pair_controller("Phone").await;
    let (disp_http, _, disp_token) = h.pair_display("Mac").await;

    // Session 1
    let mut disp_ws1 = h
        .connect_ws(
            format!("ws://{}/ws", h.servers.display_addr),
            Some(h.display_origin()),
            Some(format!("{DISPLAY_COOKIE_NAME}={disp_token}")),
        )
        .await
        .unwrap();
    let _ = next_ws_json(&mut disp_ws1).await;

    let en1: serde_json::Value = disp_http
        .post(h.display_url("/api/display/session/enable"))
        .header("Origin", h.display_origin())
        .json(&serde_json::json!({ "test_card_confirmed": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let session_1 = en1["session_id"].as_str().unwrap().to_string();
    let _ = next_ws_json(&mut disp_ws1).await;

    // Start Show, then close Display WS immediately without acking.
    let show1_fut = ctrl
        .post(h.control_url("/api/commands"))
        .header("Origin", h.control_origin())
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "display.show_groceries",
            "args": {}
        }))
        .send();

    let close_during_show = async {
        let msg = next_ws_json(&mut disp_ws1).await;
        assert_eq!(msg["type"], "show_groceries");
        let cmd_1 = msg["command_id"].as_str().unwrap().to_string();
        let _ = disp_ws1.close(None).await;
        drop(disp_ws1);
        cmd_1
    };

    let (show1_resp, cmd_1) = tokio::join!(show1_fut, close_during_show);
    let rec1: OperationReceipt = show1_resp.unwrap().json().await.unwrap();
    assert_eq!(rec1.status, "display_unconfirmed");

    // Reconnect Display WS and open a fresh session 2.
    let mut disp_ws2 = h
        .connect_ws(
            format!("ws://{}/ws", h.servers.display_addr),
            Some(h.display_origin()),
            Some(format!("{DISPLAY_COOKIE_NAME}={disp_token}")),
        )
        .await
        .unwrap();
    let state_after_reconnect = next_ws_json(&mut disp_ws2).await;
    assert_eq!(state_after_reconnect["type"], "display_state");
    assert_eq!(state_after_reconnect["card"], "blank");
    assert!(state_after_reconnect["session_id"].is_null());

    let en2: serde_json::Value = disp_http
        .post(h.display_url("/api/display/session/enable"))
        .header("Origin", h.display_origin())
        .json(&serde_json::json!({ "test_card_confirmed": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let session_2 = en2["session_id"].as_str().unwrap().to_string();
    assert_ne!(session_1, session_2);
    let _ = next_ws_json(&mut disp_ws2).await;

    // Issue Show 2; inject stale acks with old command_id and old session_id first.
    let show2_fut = ctrl
        .post(h.control_url("/api/commands"))
        .header("Origin", h.control_origin())
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "display.show_groceries",
            "args": {}
        }))
        .send();

    let inject_stale_then_valid = async {
        let msg = next_ws_json(&mut disp_ws2).await;
        assert_eq!(msg["type"], "show_groceries");
        let cmd_2 = msg["command_id"].as_str().unwrap().to_string();
        assert_ne!(cmd_1, cmd_2);

        // Inject 3 bogus/stale acks: (cmd_1, session_1), (cmd_1, session_2), (cmd_2, session_1).
        for (c, s) in [
            (&cmd_1, &session_1),
            (&cmd_1, &session_2),
            (&cmd_2, &session_1),
        ] {
            disp_ws2
                .send(WsMessage::Text(
                    serde_json::json!({
                        "type": "render_ack",
                        "command_id": c,
                        "presentation_session_id": s,
                        "revision": 0
                    })
                    .to_string()
                    .into(),
                ))
                .await
                .unwrap();
        }

        // Verify none of the stale acks produced an ack_confirmed.
        let unexpected =
            tokio::time::timeout(std::time::Duration::from_millis(150), disp_ws2.next()).await;
        assert!(
            unexpected.is_err(),
            "stale render_ack must NOT trigger ack_confirmed"
        );

        // Now send the valid matching ack -> server confirms.
        disp_ws2
            .send(WsMessage::Text(
                serde_json::json!({
                    "type": "render_ack",
                    "command_id": cmd_2,
                    "presentation_session_id": session_2,
                    "revision": 0
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();

        let confirmed = next_ws_json(&mut disp_ws2).await;
        assert_eq!(confirmed["type"], "ack_confirmed");
        assert_eq!(confirmed["command_id"], cmd_2);
        assert_eq!(confirmed["presentation_session_id"], session_2);
    };

    let (show2_resp, ()) = tokio::join!(show2_fut, inject_stale_then_valid);
    let rec2: OperationReceipt = show2_resp.unwrap().json().await.unwrap();
    assert_eq!(rec2.status, "ok");

    h.servers.shutdown().await;
}

#[tokio::test]
async fn display_u3_dropped_ack_times_out_returns_unconfirmed_and_sends_blank() {
    let h = AccessHarness::start_with_ack_timeout(250).await;
    let (ctrl, _, _) = h.pair_controller("Phone").await;
    let (disp_http, _, disp_token) = h.pair_display("Mac").await;

    let mut disp_ws = h
        .connect_ws(
            format!("ws://{}/ws", h.servers.display_addr),
            Some(h.display_origin()),
            Some(format!("{DISPLAY_COOKIE_NAME}={disp_token}")),
        )
        .await
        .unwrap();
    let _ = next_ws_json(&mut disp_ws).await;

    disp_http
        .post(h.display_url("/api/display/session/enable"))
        .header("Origin", h.display_origin())
        .json(&serde_json::json!({ "test_card_confirmed": true }))
        .send()
        .await
        .unwrap();
    let _ = next_ws_json(&mut disp_ws).await;

    let show_fut = ctrl
        .post(h.control_url("/api/commands"))
        .header("Origin", h.control_origin())
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "display.show_groceries",
            "args": {}
        }))
        .send();

    let drop_ack_stay_online = async {
        let msg = next_ws_json(&mut disp_ws).await;
        assert_eq!(msg["type"], "show_groceries");
        assert_eq!(msg["deadline_ms"], 250);
        // Intentionally drop render_ack while staying connected.
        let blank = next_ws_json(&mut disp_ws).await;
        assert_eq!(blank["type"], "blank");
        assert_eq!(blank["reason"], "unconfirmed");
    };

    let (show_resp, ()) = tokio::join!(show_fut, drop_ack_stay_online);
    let rec: OperationReceipt = show_resp.unwrap().json().await.unwrap();
    assert_eq!(rec.status, "display_unconfirmed");

    // Verify room-name detection & manual route prompt behavior.
    assert_eq!(
        detect_room_reference("Show groceries in the living room"),
        Some("living room")
    );
    let room_rec: OperationReceipt = ctrl
        .post(h.control_url("/api/commands"))
        .header("Origin", h.control_origin())
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "display.show_groceries",
            "args": { "room": "living room" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(room_rec.status, "display_unavailable");
    assert!(room_rec.message.contains("Screen Mirroring"));

    h.servers.shutdown().await;
}

#[tokio::test]
async fn backup_and_restore_preserves_list_and_invalidates_sessions_and_codes() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("live.sqlite");
    let backup_path = dir.path().join("backup.sqlite");
    let restored_path = dir.path().join("restored.sqlite");

    let clock = Arc::new(FakeClock::new(
        Utc.with_ymd_and_hms(2026, 12, 18, 23, 0, 0).unwrap(),
    ));
    let store = Store::open(&db_path, clock.clone()).await.unwrap();

    // Pair a controller and issue a second unused pairing code.
    let code1 = auth::issue_pairing_code(&store, "Phone 1", DeviceRole::Controller, 300)
        .await
        .unwrap();
    let session = auth::exchange_pairing_code(&store, &code1.code, DeviceRole::Controller)
        .await
        .unwrap();
    let unused_code = auth::issue_pairing_code(&store, "Phone 2", DeviceRole::Controller, 300)
        .await
        .unwrap();

    // Save a grocery item.
    let _ = groceries::add_grocery(
        &store,
        &session.device_id,
        jarvis::store::ReceiptContext::Direct {
            request_id: "bak-1".to_string(),
        },
        "hash-bak-1",
        "Espresso beans",
        None,
    )
    .await
    .unwrap();

    // Online SQLite backup.
    store.backup_to_path(&backup_path).await.unwrap();

    // Restore into isolated path (mandatorily invalidates sessions and unused pairing codes).
    let restored = Store::restore_from_path(&backup_path, &restored_path, clock.clone())
        .await
        .unwrap();

    // Grocery item survived restore.
    let list = groceries::list_groceries(&restored).await.unwrap();
    assert_eq!(list.items.len(), 1);
    assert_eq!(list.items[0].name, "Espresso beans");

    // Restored session token MUST be rejected.
    let verified = auth::verify_session_token(&restored, &session.session_token)
        .await
        .unwrap();
    assert!(verified.is_none());

    // Restored unused pairing code MUST be rejected.
    let exchanged =
        auth::exchange_pairing_code(&restored, &unused_code.code, DeviceRole::Controller).await;
    assert!(exchanged.is_err());
}

#[tokio::test]
async fn startup_recovery_port_file_logout_and_display_session_expiry() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("recovery.sqlite");
    let port_file = dir.path().join("ports.json");
    let clock = Arc::new(FakeClock::new(
        Utc.with_ymd_and_hms(2026, 12, 19, 8, 0, 0).unwrap(),
    ));

    // Seed a device and an unfinished "running" turn before server launch.
    let pre_store = Store::open(&db_path, clock.clone()).await.unwrap();
    let c = auth::issue_pairing_code(&pre_store, "Phone", DeviceRole::Controller, 300)
        .await
        .unwrap();
    let sess = auth::exchange_pairing_code(&pre_store, &c.code, DeviceRole::Controller)
        .await
        .unwrap();
    let dev_id = sess.device_id.clone();
    pre_store
        .conn()
        .call(move |conn| {
            conn.execute(
                "INSERT INTO turns (turn_id, device_id, status, payload_hash, created_at, updated_at)
                 VALUES ('turn-crash-1', ?1, 'running', 'h1', '2026-12-19T08:00:00Z', '2026-12-19T08:00:00Z')",
                [&dev_id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    drop(pre_store);

    let mut config = Config::for_tests(db_path);
    config.port_file = Some(port_file.clone());
    let servers = spawn_servers(config, clock.clone()).await.unwrap();

    // Verify port file was written with bound addresses.
    let port_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&port_file).unwrap()).unwrap();
    assert_eq!(
        port_json["control_addr"].as_str().unwrap(),
        servers.control_addr.to_string()
    );
    assert_eq!(
        port_json["display_addr"].as_str().unwrap(),
        servers.display_addr.to_string()
    );

    // Verify startup recovery marked the unfinished turn as "interrupted".
    let status: String = servers
        .state
        .store
        .conn()
        .call(|conn| {
            conn.query_row(
                "SELECT status FROM turns WHERE turn_id = 'turn-crash-1'",
                [],
                |r| r.get(0),
            )
            .map_err(tokio_rusqlite::Error::from)
        })
        .await
        .unwrap();
    assert_eq!(status, "interrupted");

    // Verify /health on both ports and /api/auth/logout revokes session.
    let client = Client::new();
    let ch: serde_json::Value = client
        .get(format!("http://{}/health", servers.control_addr))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ch["role_surface"], "controller");

    let dh: serde_json::Value = client
        .get(format!("http://{}/health", servers.display_addr))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dh["role_surface"], "display");

    let logout_resp = client
        .post(format!("http://{}/api/auth/logout", servers.control_addr))
        .header("Origin", format!("http://{}", servers.control_addr))
        .header(
            "Cookie",
            format!("{CONTROLLER_COOKIE_NAME}={}", sess.session_token),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(logout_resp.status(), StatusCode::OK);
    assert!(
        auth::verify_session_token(&servers.state.store, &sess.session_token)
            .await
            .unwrap()
            .is_none()
    );

    // Verify display session expires when FakeClock advances past 900s and blanks display.
    let dc = auth::issue_pairing_code(&servers.state.store, "Mac", DeviceRole::Display, 300)
        .await
        .unwrap();
    let d_client = Client::builder().cookie_store(true).build().unwrap();
    let d_pair = d_client
        .post(format!("http://{}/api/display/auth", servers.display_addr))
        .header("Origin", format!("http://{}", servers.display_addr))
        .json(&serde_json::json!({ "code": dc.code }))
        .send()
        .await
        .unwrap();
    let d_token = extract_set_cookie(&d_pair, DISPLAY_COOKIE_NAME);

    let mut req = format!("ws://{}/ws", servers.display_addr)
        .into_client_request()
        .unwrap();
    req.headers_mut().insert(
        "Origin",
        format!("http://{}", servers.display_addr).parse().unwrap(),
    );
    req.headers_mut().insert(
        "Cookie",
        format!("{DISPLAY_COOKIE_NAME}={d_token}").parse().unwrap(),
    );
    let (mut disp_ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
    let _ = next_ws_json(&mut disp_ws).await;

    d_client
        .post(format!(
            "http://{}/api/display/session/enable",
            servers.display_addr
        ))
        .header("Origin", format!("http://{}", servers.display_addr))
        .json(&serde_json::json!({ "test_card_confirmed": true }))
        .send()
        .await
        .unwrap();
    let _ = next_ws_json(&mut disp_ws).await;

    clock.advance(Duration::seconds(901));
    servers.state.display.check_expiration().await;

    let expired_blank = next_ws_json(&mut disp_ws).await;
    assert_eq!(expired_blank["type"], "blank");
    assert_eq!(expired_blank["reason"], "session_expired");
    assert_eq!(servers.state.display.status().await.status, "unavailable");

    servers.shutdown().await;
}
