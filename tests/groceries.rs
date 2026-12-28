use chrono::{TimeZone, Utc};
use futures_util::{SinkExt, StreamExt};
use jarvis::auth::{self, DeviceRole, CONTROLLER_COOKIE_NAME};
use jarvis::clock::FakeClock;
use jarvis::config::Config;
use jarvis::server::{spawn_servers, RunningServers, Snapshot};
use jarvis::store::OperationReceipt;
use reqwest::{Client, StatusCode};
use std::sync::Arc;
use tempfile::TempDir;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use uuid::Uuid;

struct TestHarness {
    _dir: TempDir,
    servers: RunningServers,
    clock: Arc<FakeClock>,
}

impl TestHarness {
    async fn start() -> Self {
        let dir = TempDir::new().expect("create tempdir");
        let db_path = dir.path().join("jarvis.sqlite");
        let config = Config::for_tests(db_path);
        let clock = Arc::new(FakeClock::new(
            Utc.with_ymd_and_hms(2026, 12, 18, 21, 0, 0).unwrap(),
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

    fn control_url(&self, path: &str) -> String {
        format!("http://{}{}", self.servers.control_addr, path)
    }

    fn control_origin(&self) -> String {
        format!("http://{}", self.servers.control_addr)
    }

    async fn pair_controller(&self, name: &str) -> (Client, String, String) {
        let issued =
            auth::issue_pairing_code(&self.servers.state.store, name, DeviceRole::Controller, 300)
                .await
                .expect("issue pairing code");

        let client = Client::builder()
            .cookie_store(true)
            .build()
            .expect("build reqwest client");

        let resp = client
            .post(self.control_url("/api/auth/pair"))
            .header("Origin", self.control_origin())
            .json(&serde_json::json!({ "code": issued.code }))
            .send()
            .await
            .expect("pair request");
        assert_eq!(resp.status(), StatusCode::OK);

        let cookie_val = resp
            .headers()
            .get_all(reqwest::header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find_map(|raw| {
                let first = raw.split(';').next()?.trim();
                let (k, v) = first.split_once('=')?;
                if k == CONTROLLER_COOKIE_NAME {
                    Some(v.to_string())
                } else {
                    None
                }
            })
            .expect("session cookie returned");

        let body: serde_json::Value = resp.json().await.expect("pair json");
        let device_id = body["device_id"].as_str().unwrap().to_string();
        (client, device_id, cookie_val)
    }

    async fn connect_control_ws(
        &self,
        cookie_token: &str,
    ) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>
    {
        let ws_url = format!("ws://{}/ws", self.servers.control_addr);
        let mut req = ws_url.into_client_request().expect("ws request");
        req.headers_mut()
            .insert("Origin", self.control_origin().parse().unwrap());
        req.headers_mut().insert(
            "Cookie",
            format!("{CONTROLLER_COOKIE_NAME}={cookie_token}")
                .parse()
                .unwrap(),
        );
        let (ws, _resp) = tokio_tungstenite::connect_async(req)
            .await
            .expect("connect control ws");
        ws
    }
}

async fn read_ws_json(
    ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> serde_json::Value {
    let msg = tokio::time::timeout(std::time::Duration::from_secs(3), ws.next())
        .await
        .expect("timed out waiting for ws frame")
        .expect("ws stream ended")
        .expect("ws frame error");
    match msg {
        WsMessage::Text(txt) => serde_json::from_str(&txt).expect("valid ws json"),
        other => panic!("unexpected ws message: {other:?}"),
    }
}

#[tokio::test]
async fn two_controllers_add_read_check_and_restore() {
    let h = TestHarness::start().await;
    let (ctrl_a, _, _) = h.pair_controller("Phone A").await;
    let (ctrl_b, _, _) = h.pair_controller("Phone B").await;

    // Controller A adds Coffee with explicit quantity.
    let add_resp = ctrl_a
        .post(h.control_url("/api/commands"))
        .header("Origin", h.control_origin())
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "groceries.add",
            "args": { "name": "Coffee", "quantity": "1 bag" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(add_resp.status(), StatusCode::OK);
    let add_receipt: OperationReceipt = add_resp.json().await.unwrap();
    assert_eq!(add_receipt.status, "ok");
    assert_eq!(add_receipt.revision, 1);
    let item = add_receipt.item.expect("added item");
    assert_eq!(item.name, "Coffee");
    assert_eq!(item.quantity.as_deref(), Some("1 bag"));
    assert!(!item.checked);

    // Controller B reads snapshot and sees Coffee.
    let snap_b: Snapshot = ctrl_b
        .get(h.control_url("/api/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap_b.revision, 1);
    assert_eq!(snap_b.groceries.len(), 1);
    assert_eq!(snap_b.groceries[0].id, item.id);
    assert!(!snap_b.groceries[0].checked);

    // Controller B checks off Coffee.
    let check_receipt: OperationReceipt = ctrl_b
        .post(h.control_url("/api/commands"))
        .header("Origin", h.control_origin())
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "groceries.set_checked",
            "args": { "id": item.id, "checked": true }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(check_receipt.status, "ok");
    assert_eq!(check_receipt.revision, 2);
    assert!(check_receipt.item.as_ref().unwrap().checked);

    // Controller A sees Coffee checked off, then restores it.
    let snap_a: Snapshot = ctrl_a
        .get(h.control_url("/api/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap_a.revision, 2);
    assert!(snap_a.groceries[0].checked);

    let restore_receipt: OperationReceipt = ctrl_a
        .post(h.control_url("/api/commands"))
        .header("Origin", h.control_origin())
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "groceries.set_checked",
            "args": { "id": item.id, "checked": false }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(restore_receipt.status, "ok");
    assert_eq!(restore_receipt.revision, 3);
    assert!(!restore_receipt.item.as_ref().unwrap().checked);

    h.servers.shutdown().await;
}

#[tokio::test]
async fn idempotent_retry_returns_single_row_and_receipt_and_payload_mismatch_returns_409() {
    let h = TestHarness::start().await;
    let (ctrl_a, _, _) = h.pair_controller("Phone A").await;

    let req_id = "retry-coffee-001";

    // First send saves Coffee.
    let r1: OperationReceipt = ctrl_a
        .post(h.control_url("/api/commands"))
        .header("Origin", h.control_origin())
        .json(&serde_json::json!({
            "request_id": req_id,
            "operation": "groceries.add",
            "args": { "name": "Coffee" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r1.status, "ok");
    assert_eq!(r1.revision, 1);

    // Simulate dropped reply and resend exact same (caller, request_id, payload).
    let r2: OperationReceipt = ctrl_a
        .post(h.control_url("/api/commands"))
        .header("Origin", h.control_origin())
        .json(&serde_json::json!({
            "request_id": req_id,
            "operation": "groceries.add",
            "args": { "name": "Coffee" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r1, r2);

    // Verify 1 grocery row and 1 receipt in SQLite.
    let snap: Snapshot = ctrl_a
        .get(h.control_url("/api/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap.revision, 1);
    assert_eq!(snap.groceries.len(), 1);

    let receipt_count: i64 = h
        .servers
        .state
        .store
        .conn()
        .call(|c| {
            c.query_row("SELECT COUNT(*) FROM operation_receipts", [], |r| r.get(0))
                .map_err(tokio_rusqlite::Error::from)
        })
        .await
        .unwrap();
    assert_eq!(receipt_count, 1);

    // Replaying the same request_id with a different payload must return 409 Conflict.
    let conflict_resp = ctrl_a
        .post(h.control_url("/api/commands"))
        .header("Origin", h.control_origin())
        .json(&serde_json::json!({
            "request_id": req_id,
            "operation": "groceries.add",
            "args": { "name": "Tea" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict_resp.status(), StatusCode::CONFLICT);

    let snap_after: Snapshot = ctrl_a
        .get(h.control_url("/api/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap_after.groceries.len(), 1);
    assert_eq!(snap_after.groceries[0].name, "Coffee");

    h.servers.shutdown().await;
}

#[tokio::test]
async fn duplicate_open_item_trimmed_case_insensitive_returns_already_on_list() {
    let h = TestHarness::start().await;
    let (ctrl_a, _, _) = h.pair_controller("Phone A").await;
    let (ctrl_b, _, _) = h.pair_controller("Phone B").await;

    let first: OperationReceipt = ctrl_a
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
    assert_eq!(first.status, "ok");

    let dup: OperationReceipt = ctrl_b
        .post(h.control_url("/api/commands"))
        .header("Origin", h.control_origin())
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "groceries.add",
            "args": { "name": "  cOfFeE  " }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dup.status, "already_on_list");
    assert_eq!(dup.revision, 1);
    assert_eq!(
        dup.item.as_ref().unwrap().id,
        first.item.as_ref().unwrap().id
    );

    let snap: Snapshot = ctrl_a
        .get(h.control_url("/api/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap.groceries.len(), 1);

    h.servers.shutdown().await;
}

#[tokio::test]
async fn race_two_concurrent_check_offs_stays_consistent() {
    let h = TestHarness::start().await;
    let (ctrl_a, _, _) = h.pair_controller("Phone A").await;
    let (ctrl_b, _, _) = h.pair_controller("Phone B").await;

    let added: OperationReceipt = ctrl_a
        .post(h.control_url("/api/commands"))
        .header("Origin", h.control_origin())
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "groceries.add",
            "args": { "name": "Oat milk" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let item_id = added.item.unwrap().id;

    let url = h.control_url("/api/commands");
    let origin = h.control_origin();

    let req_a = ctrl_a
        .post(&url)
        .header("Origin", &origin)
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "groceries.set_checked",
            "args": { "id": item_id, "checked": true }
        }))
        .send();
    let req_b = ctrl_b
        .post(&url)
        .header("Origin", &origin)
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "groceries.set_checked",
            "args": { "id": item_id, "checked": true }
        }))
        .send();

    let (resp_a, resp_b) = tokio::join!(req_a, req_b);
    let rec_a: OperationReceipt = resp_a.unwrap().json().await.unwrap();
    let rec_b: OperationReceipt = resp_b.unwrap().json().await.unwrap();
    assert_eq!(rec_a.status, "ok");
    assert_eq!(rec_b.status, "ok");

    let snap_a: Snapshot = ctrl_a
        .get(h.control_url("/api/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let snap_b: Snapshot = ctrl_b
        .get(h.control_url("/api/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(snap_a.revision, 2);
    assert_eq!(snap_b.revision, 2);
    assert_eq!(snap_a.groceries.len(), 1);
    assert!(snap_a.groceries[0].checked);
    assert_eq!(snap_a.groceries, snap_b.groceries);

    h.servers.shutdown().await;
}

#[tokio::test]
async fn undo_reverses_clean_edit_and_rejects_after_intervening_edit() {
    let h = TestHarness::start().await;
    let (ctrl_a, _, _) = h.pair_controller("Phone A").await;
    let (ctrl_b, _, _) = h.pair_controller("Phone B").await;

    // 1. Add Bananas and immediately undo -> removed from list.
    let add_bananas: OperationReceipt = ctrl_a
        .post(h.control_url("/api/commands"))
        .header("Origin", h.control_origin())
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "groceries.add",
            "args": { "name": "Bananas" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let undo_tok = add_bananas.undo_token.expect("undo token for add");

    let undo_res: OperationReceipt = ctrl_a
        .post(h.control_url("/api/commands"))
        .header("Origin", h.control_origin())
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "groceries.undo",
            "args": {
                "receipt_id": undo_tok.receipt_id,
                "item_id": undo_tok.item_id,
                "expected_updated_at": undo_tok.expected_updated_at
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(undo_res.status, "ok");

    let snap_empty: Snapshot = ctrl_a
        .get(h.control_url("/api/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(snap_empty.groceries.is_empty());

    // 2. Add Apples, check off Apples, then undo check-off -> Apples unchecked again.
    let add_apples: OperationReceipt = ctrl_a
        .post(h.control_url("/api/commands"))
        .header("Origin", h.control_origin())
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "groceries.add",
            "args": { "name": "Apples" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let apples_id = add_apples.item.unwrap().id;
    h.clock.advance(chrono::Duration::seconds(1));

    let check_apples: OperationReceipt = ctrl_a
        .post(h.control_url("/api/commands"))
        .header("Origin", h.control_origin())
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "groceries.set_checked",
            "args": { "id": apples_id, "checked": true }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let check_undo = check_apples.undo_token.expect("undo token for check");

    let undo_check: OperationReceipt = ctrl_a
        .post(h.control_url("/api/commands"))
        .header("Origin", h.control_origin())
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "groceries.undo",
            "args": {
                "receipt_id": check_undo.receipt_id,
                "item_id": check_undo.item_id,
                "expected_updated_at": check_undo.expected_updated_at
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(undo_check.status, "ok");
    assert!(!undo_check.item.unwrap().checked);

    // 3. Intervening edit rejects undo (even without advancing FakeClock!).
    let add_oranges: OperationReceipt = ctrl_a
        .post(h.control_url("/api/commands"))
        .header("Origin", h.control_origin())
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "groceries.add",
            "args": { "name": "Oranges" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let oranges_undo = add_oranges.undo_token.expect("undo token for oranges");

    // Controller B performs an intervening edit on Oranges.
    let _intervening: OperationReceipt = ctrl_b
        .post(h.control_url("/api/commands"))
        .header("Origin", h.control_origin())
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "groceries.set_checked",
            "args": { "id": oranges_undo.item_id, "checked": true }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // Controller A's undo must be rejected as conflict.
    let rejected: OperationReceipt = ctrl_a
        .post(h.control_url("/api/commands"))
        .header("Origin", h.control_origin())
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "groceries.undo",
            "args": {
                "receipt_id": oranges_undo.receipt_id,
                "item_id": oranges_undo.item_id,
                "expected_updated_at": oranges_undo.expected_updated_at
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rejected.status, "conflict");

    // Oranges must still be present and checked.
    let final_snap: Snapshot = ctrl_b
        .get(h.control_url("/api/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let oranges = final_snap
        .groceries
        .iter()
        .find(|i| i.name == "Oranges")
        .expect("Oranges still present");
    assert!(oranges.checked);

    h.servers.shutdown().await;
}

#[tokio::test]
async fn live_ws_broadcast_updates_both_controllers_and_request_snapshot_recovers() {
    let h = TestHarness::start().await;
    let (ctrl_a, _, tok_a) = h.pair_controller("Phone A").await;
    let (_ctrl_b, _, tok_b) = h.pair_controller("Phone B").await;

    let mut ws_a = h.connect_control_ws(&tok_a).await;
    let mut ws_b = h.connect_control_ws(&tok_b).await;

    // Both receive initial snapshot on connect.
    let init_a = read_ws_json(&mut ws_a).await;
    let init_b = read_ws_json(&mut ws_b).await;
    assert_eq!(init_a["type"], "snapshot");
    assert_eq!(init_a["data"]["revision"], 0);
    assert_eq!(init_b["type"], "snapshot");
    assert_eq!(init_b["data"]["revision"], 0);

    // Controller A adds Coffee -> both WebSockets receive live groceries_updated.
    let _added: OperationReceipt = ctrl_a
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

    let upd_a = read_ws_json(&mut ws_a).await;
    let upd_b = read_ws_json(&mut ws_b).await;
    assert_eq!(upd_a["type"], "groceries_updated");
    assert_eq!(upd_a["revision"], 1);
    assert_eq!(upd_a["groceries"][0]["name"], "Coffee");
    assert_eq!(upd_b["type"], "groceries_updated");
    assert_eq!(upd_b["revision"], 1);
    assert_eq!(upd_b["groceries"][0]["name"], "Coffee");

    // Controller B requests fresh snapshot (e.g., after detecting a revision gap).
    ws_b.send(WsMessage::Text(
        serde_json::json!({"type": "request_snapshot"})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();

    let recovered = read_ws_json(&mut ws_b).await;
    assert_eq!(recovered["type"], "snapshot");
    assert_eq!(recovered["data"]["revision"], 1);
    assert_eq!(recovered["data"]["groceries"][0]["name"], "Coffee");

    h.servers.shutdown().await;
}
