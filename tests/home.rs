use chrono::{TimeZone, Utc};
use futures_util::{SinkExt, StreamExt};
use jarvis::agent::{ModelStepOutput, ProposedToolCall, ScriptedSequenceModel};
use jarvis::auth::{self, DeviceRole};
use jarvis::clock::FakeClock;
use jarvis::config::Config;
use jarvis::home::{HomeAssistantWsClient, HomeClient, HomeSceneConfig, SceneActivationResult};
use jarvis::server::{spawn_servers, spawn_servers_with_providers, ServerProviders};
use jarvis::store::OperationReceipt;
use jarvis::turns::TurnResponse;
use reqwest::header::ORIGIN;
use reqwest::Client;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

#[derive(Clone, Copy)]
enum MockHaMode {
    Success,
    SlowSuccess,
    DropAfterCallService,
    RejectCallService,
}

struct MockHaServer {
    addr: SocketAddr,
    expected_token: String,
    connections: Arc<AtomicUsize>,
    call_service_count: Arc<AtomicUsize>,
    received_entities: Arc<Mutex<Vec<String>>>,
    handle: tokio::task::JoinHandle<()>,
}

impl MockHaServer {
    async fn start(expected_token: &str, mode: MockHaMode) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let connections = Arc::new(AtomicUsize::new(0));
        let call_service_count = Arc::new(AtomicUsize::new(0));
        let received_entities = Arc::new(Mutex::new(Vec::new()));

        let conns_clone = connections.clone();
        let calls_clone = call_service_count.clone();
        let entities_clone = received_entities.clone();
        let token_owned = expected_token.to_string();

        let handle = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                conns_clone.fetch_add(1, Ordering::SeqCst);
                let token_expected = token_owned.clone();
                let calls = calls_clone.clone();
                let entities = entities_clone.clone();

                tokio::spawn(async move {
                    let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                        return;
                    };

                    let _ = ws
                        .send(Message::Text(
                            serde_json::json!({
                                "type": "auth_required",
                                "ha_version": "2026.1.0"
                            })
                            .to_string()
                            .into(),
                        ))
                        .await;

                    // Receive auth frame.
                    let Some(Ok(Message::Text(auth_txt))) = ws.next().await else {
                        return;
                    };
                    let auth_val: serde_json::Value =
                        serde_json::from_str(auth_txt.as_str()).unwrap_or_default();
                    if auth_val["type"] != "auth"
                        || auth_val["access_token"].as_str() != Some(token_expected.as_str())
                    {
                        let _ = ws
                            .send(Message::Text(
                                serde_json::json!({
                                    "type": "auth_invalid",
                                    "message": "Invalid access token"
                                })
                                .to_string()
                                .into(),
                            ))
                            .await;
                        return;
                    }

                    let _ = ws
                        .send(Message::Text(
                            serde_json::json!({
                                "type": "auth_ok",
                                "ha_version": "2026.1.0"
                            })
                            .to_string()
                            .into(),
                        ))
                        .await;

                    // Receive call_service frame.
                    let Some(Ok(Message::Text(cmd_txt))) = ws.next().await else {
                        return;
                    };
                    let cmd_val: serde_json::Value =
                        serde_json::from_str(cmd_txt.as_str()).unwrap_or_default();
                    if cmd_val["type"] == "call_service" {
                        calls.fetch_add(1, Ordering::SeqCst);
                        if let Some(eid) = cmd_val["service_data"]["entity_id"].as_str() {
                            entities.lock().unwrap().push(eid.to_string());
                        }
                        let id = cmd_val["id"].as_u64().unwrap_or(1);

                        match mode {
                            MockHaMode::Success | MockHaMode::SlowSuccess => {
                                if matches!(mode, MockHaMode::SlowSuccess) {
                                    tokio::time::sleep(Duration::from_millis(150)).await;
                                }
                                let _ = ws
                                    .send(Message::Text(
                                        serde_json::json!({
                                            "id": id,
                                            "type": "result",
                                            "success": true,
                                            "result": { "context": { "id": "ctx-1" } }
                                        })
                                        .to_string()
                                        .into(),
                                    ))
                                    .await;
                            }
                            MockHaMode::DropAfterCallService => {
                                // Simulate mid-flight disconnect right after receiving call_service.
                                drop(ws);
                            }
                            MockHaMode::RejectCallService => {
                                let _ = ws
                                    .send(Message::Text(
                                        serde_json::json!({
                                            "id": id,
                                            "type": "result",
                                            "success": false,
                                            "error": { "code": "unknown_error", "message": "bridge offline" }
                                        })
                                        .to_string()
                                        .into(),
                                    ))
                                    .await;
                            }
                        }
                    }
                });
            }
        });

        Self {
            addr,
            expected_token: expected_token.to_string(),
            connections,
            call_service_count,
            received_entities,
            handle,
        }
    }

    fn ws_url(&self) -> String {
        format!("ws://{}/api/websocket", self.addr)
    }

    fn shutdown(self) {
        self.handle.abort();
    }
}

async fn pair_controller(
    store: &jarvis::store::Store,
    control_addr: SocketAddr,
    name: &str,
) -> Client {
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
    client
}

#[tokio::test]
async fn concurrent_scene_retries_dispatch_once_and_replay_final_result() {
    let hub = MockHaServer::start("test-token", MockHaMode::SlowSuccess).await;
    let tmp = TempDir::new().unwrap();
    let mut config = Config::for_tests(tmp.path().join("jarvis.sqlite"));
    config.ha_url = Some(hub.ws_url());
    config.ha_token = Some("test-token".into());
    config.ha_scene_entity = Some("scene.dinner".into());
    config.home_scene_name = Some("Dinner".into());
    let servers = spawn_servers(config, Arc::new(FakeClock::new(Utc::now())))
        .await
        .unwrap();
    let base = format!("http://{}", servers.control_addr);
    let phone = pair_controller(&servers.state.store, servers.control_addr, "Phone").await;
    let request = serde_json::json!({
        "request_id": Uuid::new_v4().to_string(),
        "operation": "home.activate_scene",
        "args": { "scene_name": "Dinner" }
    });
    let send = || async {
        phone
            .post(format!("{base}/api/commands"))
            .header(ORIGIN, &base)
            .json(&request)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<OperationReceipt>()
            .await
            .unwrap()
    };
    let (first, second) = tokio::join!(send(), send());
    let replay = send().await;
    assert_eq!(first.receipt_id, second.receipt_id);
    assert_eq!(first.receipt_id, replay.receipt_id);
    assert_eq!(replay.status, "accepted_unconfirmed_state");
    assert_eq!(hub.call_service_count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn happy_path_scene_activation_distinguishes_service_acceptance_from_confirmed_state() {
    let secret_token = "super-secret-ha-long-lived-token-999";
    let mock_ha = MockHaServer::start(secret_token, MockHaMode::Success).await;

    let tmp = TempDir::new().unwrap();
    let clock = Arc::new(FakeClock::new(
        Utc.with_ymd_and_hms(2026, 12, 19, 18, 0, 0).unwrap(),
    ));
    let mut config = Config::for_tests(tmp.path().join("jarvis.sqlite"));
    config.ha_url = Some(mock_ha.ws_url());
    config.ha_token = Some(secret_token.to_string());
    config.ha_scene_entity = Some("scene.kitchen_dinner".to_string());
    config.home_scene_name = Some("Dinner".to_string());

    // Verify token is NEVER present in Config's Debug output.
    let debug_str = format!("{config:?}");
    assert!(!debug_str.contains(secret_token));

    let servers = spawn_servers(config, clock).await.unwrap();
    let base = format!("http://{}", servers.control_addr);
    let phone = pair_controller(&servers.state.store, servers.control_addr, "Phone 1").await;

    // `/api/auth/status` advertises friendly scene name only, never token or entity internals.
    let status_val: serde_json::Value = phone
        .get(format!("{base}/api/auth/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status_val["home_scene_name"], "Dinner");
    assert!(!status_val.to_string().contains(secret_token));

    // Direct `/api/commands` activation using friendly name "Dinner".
    let receipt: OperationReceipt = phone
        .post(format!("{base}/api/commands"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "home.activate_scene",
            "args": { "scene_name": "Dinner" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(receipt.status, "accepted_unconfirmed_state");
    assert!(
        receipt.message.to_lowercase().contains("not confirmed"),
        "message must distinguish service acceptance from confirmed physical state: {}",
        receipt.message
    );

    // Verify mock HA received the resolved allowlisted entity `scene.kitchen_dinner`.
    assert_eq!(mock_ha.call_service_count.load(Ordering::SeqCst), 1);
    assert_eq!(
        *mock_ha.received_entities.lock().unwrap(),
        vec!["scene.kitchen_dinner".to_string()]
    );

    // Also works via `/api/turns` natural language request.
    let turn: TurnResponse = phone
        .post(format!("{base}/api/turns"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "turn_id": Uuid::new_v4().to_string(),
            "text": "Activate dinner lighting scene"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(turn.status, "completed");
    assert_eq!(turn.receipts.len(), 1);
    assert_eq!(turn.receipts[0].status, "accepted_unconfirmed_state");
    assert_eq!(mock_ha.call_service_count.load(Ordering::SeqCst), 2);

    servers.shutdown().await;
    mock_ha.shutdown();
}

#[tokio::test]
async fn unknown_entity_rejected_server_side_without_contacting_hub() {
    let mock_ha = MockHaServer::start("tok-123", MockHaMode::Success).await;

    let tmp = TempDir::new().unwrap();
    let clock = Arc::new(FakeClock::new(
        Utc.with_ymd_and_hms(2026, 12, 19, 18, 0, 0).unwrap(),
    ));
    let mut config = Config::for_tests(tmp.path().join("jarvis.sqlite"));
    config.ha_url = Some(mock_ha.ws_url());
    config.ha_token = Some("tok-123".to_string());
    config.ha_scene_entity = Some("scene.kitchen_dinner".to_string());
    config.home_scene_name = Some("Dinner".to_string());

    let servers = spawn_servers(config, clock).await.unwrap();
    let base = format!("http://{}", servers.control_addr);
    let phone = pair_controller(&servers.state.store, servers.control_addr, "Phone 1").await;

    for forbidden in ["lock.front_door", "scene.bedroom_bright", "Party Mode"] {
        let receipt: OperationReceipt = phone
            .post(format!("{base}/api/commands"))
            .header(ORIGIN, &base)
            .json(&serde_json::json!({
                "request_id": Uuid::new_v4().to_string(),
                "operation": "home.activate_scene",
                "args": { "scene_name": forbidden }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(receipt.status, "error");
        assert!(receipt.message.to_lowercase().contains("allowlist"));
    }

    // Strict server-side allowlist must reject BEFORE opening any WebSocket connection.
    assert_eq!(mock_ha.connections.load(Ordering::SeqCst), 0);
    assert_eq!(mock_ha.call_service_count.load(Ordering::SeqCst), 0);

    servers.shutdown().await;
    mock_ha.shutdown();
}

#[tokio::test]
async fn unconfigured_home_assistant_hides_tool_and_disables_command() {
    let tmp = TempDir::new().unwrap();
    let clock = Arc::new(FakeClock::new(
        Utc.with_ymd_and_hms(2026, 12, 19, 18, 0, 0).unwrap(),
    ));

    // Model attempts to call `home_activate_scene` even though HA is not configured.
    let model = Arc::new(ScriptedSequenceModel::new(vec![
        Ok(ModelStepOutput::ToolCalls(vec![ProposedToolCall {
            call_id: "c1".to_string(),
            name: "home_activate_scene".to_string(),
            raw_arguments: r#"{"scene_name":"Dinner"}"#.to_string(),
        }])),
        Ok(ModelStepOutput::FinalText(
            "Home lighting is disabled.".to_string(),
        )),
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
    let phone = pair_controller(&servers.state.store, servers.control_addr, "Phone 1").await;

    // `/api/auth/status` has no scene name.
    let status_val: serde_json::Value = phone
        .get(format!("{base}/api/auth/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(status_val["home_scene_name"].is_null());

    // Direct command reports disabled cleanly.
    let receipt: OperationReceipt = phone
        .post(format!("{base}/api/commands"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "request_id": Uuid::new_v4().to_string(),
            "operation": "home.activate_scene",
            "args": { "scene_name": "Dinner" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(receipt.status, "disabled");

    // Agent turn: tool must NOT be exposed in model's tool list, and calling it produces zero receipts.
    let turn: TurnResponse = phone
        .post(format!("{base}/api/turns"))
        .header(ORIGIN, &base)
        .json(&serde_json::json!({
            "turn_id": Uuid::new_v4().to_string(),
            "text": "Turn on dinner lights"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(turn.receipts.is_empty());
    let seen_tools = model.last_seen_tool_names();
    assert!(
        !seen_tools.contains(&"home_activate_scene".to_string()),
        "home_activate_scene must NOT be exposed when unconfigured"
    );

    servers.shutdown().await;
}

#[tokio::test]
async fn disconnected_hub_and_mid_flight_disconnect_never_auto_retry() {
    // 1. Disconnected hub (bind then immediately drop listener so port refuses connection).
    let dead_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead_listener.local_addr().unwrap();
    drop(dead_listener);

    let cfg_dead = HomeSceneConfig::new(
        format!("ws://{dead_addr}/api/websocket"),
        "tok",
        "scene.dinner",
        "Dinner",
    )
    .unwrap()
    .with_timeouts(Duration::from_millis(500), Duration::from_millis(500));
    let client_dead = HomeAssistantWsClient::new(cfg_dead);
    let res_dead = client_dead.activate_scene("Dinner").await.unwrap();
    assert!(matches!(
        res_dead,
        SceneActivationResult::HubDisconnected(_)
    ));

    // 2. Mid-flight disconnect right after receiving `call_service`:
    // Must return `UncertainOutcome` and NEVER automatically retry (count stays strictly 1!).
    let mock_drop = MockHaServer::start("tok-drop", MockHaMode::DropAfterCallService).await;
    let cfg_drop = HomeSceneConfig::new(
        mock_drop.ws_url(),
        &mock_drop.expected_token,
        "scene.dinner",
        "Dinner",
    )
    .unwrap()
    .with_timeouts(Duration::from_secs(2), Duration::from_secs(2));
    let client_drop = HomeAssistantWsClient::new(cfg_drop);
    let res_drop = client_drop.activate_scene("Dinner").await.unwrap();
    assert!(matches!(
        res_drop,
        SceneActivationResult::UncertainOutcome(_)
    ));
    assert_eq!(res_drop.receipt_status(), "uncertain");
    assert!(res_drop.receipt_message().contains("Did not retry"));
    assert_eq!(
        mock_drop.call_service_count.load(Ordering::SeqCst),
        1,
        "uncertain mid-flight command must NEVER be retried automatically"
    );
    assert_eq!(mock_drop.connections.load(Ordering::SeqCst), 1);

    // 3. Explicit rejection from HA (`success: false`).
    let mock_reject = MockHaServer::start("tok-rej", MockHaMode::RejectCallService).await;
    let cfg_rej =
        HomeSceneConfig::new(mock_reject.ws_url(), "tok-rej", "scene.dinner", "Dinner").unwrap();
    let client_rej = HomeAssistantWsClient::new(cfg_rej);
    let res_rej = client_rej.activate_scene("Dinner").await.unwrap();
    assert!(matches!(res_rej, SceneActivationResult::Rejected(_)));
    assert_eq!(mock_reject.call_service_count.load(Ordering::SeqCst), 1);

    mock_drop.shutdown();
    mock_reject.shutdown();
}

#[tokio::test]
async fn vacuum_is_private_allowlisted_and_deduplicated_independently_of_lighting() {
    use axum::{
        http::{HeaderMap, StatusCode},
        routing::{get, post},
        Json, Router,
    };
    use serde_json::{json, Value};
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let hub = Router::new()
        .route(
            "/api/states/vacuum.robot",
            get(|| async {
                Json(json!({
                    "state":"docked", "attributes":{"battery_level":83, "private":"secret"}
                }))
            }),
        )
        .route(
            "/api/services/vacuum/return_to_base",
            post(
                move |headers: HeaderMap, Json(body): Json<Value>| async move {
                    assert_eq!(headers["authorization"], "Bearer test-token");
                    assert_eq!(body, json!({"entity_id":"vacuum.robot"}));
                    count.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    StatusCode::OK
                },
            ),
        )
        .route(
            "/api/services/vacuum/start",
            post(|| async { StatusCode::GATEWAY_TIMEOUT }),
        )
        .route(
            "/api/services/vacuum/pause",
            post(|| async { StatusCode::FORBIDDEN }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tmp = TempDir::new().unwrap();
    let mut cfg = Config::for_tests(tmp.path().join("jarvis.sqlite"));
    cfg.ha_url = Some(format!(
        "ws://{}/api/websocket",
        listener.local_addr().unwrap()
    ));
    cfg.ha_token = Some("test-token".into());
    cfg.ha_vacuum_entity = Some("vacuum.robot/other".into());
    assert!(jarvis::vacuum::configured(&cfg).is_none());
    cfg.ha_vacuum_entity = Some("vacuum.robot".into());
    let task = tokio::spawn(async move { axum::serve(listener, hub).await.unwrap() });
    let servers = spawn_servers(cfg, Arc::new(FakeClock::new(Utc::now())))
        .await
        .unwrap();
    let base = format!("http://{}", servers.control_addr);
    let url = format!("{base}/api/vacuum");
    assert_eq!(Client::new().get(&url).send().await.unwrap().status(), 401);
    let phone = pair_controller(&servers.state.store, servers.control_addr, "Phone").await;
    let status = phone
        .get(&url)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(status, json!({"state":"docked","battery":83}));
    let send = |id: &str, args: Value| {
        phone
            .post(format!("{base}/api/commands"))
            .header(ORIGIN, &base)
            .json(&json!({"operation":"vacuum.command","request_id":id,"args":args}))
            .send()
    };
    for args in [
        json!({"action":"delete"}),
        json!({"action":"dock","entity_id":"vacuum.other"}),
    ] {
        assert_eq!(send("bad", args).await.unwrap().status(), 400);
    }
    let dock = || send("same", json!({"action":"dock"}));
    let (a, b) = tokio::join!(dock(), dock());
    assert!(a.unwrap().status().is_success() && b.unwrap().status().is_success());
    assert_eq!(
        dock()
            .await
            .unwrap()
            .json::<OperationReceipt>()
            .await
            .unwrap()
            .status,
        "accepted_unconfirmed_state"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        send("same", json!({"action":"start"}))
            .await
            .unwrap()
            .status(),
        409
    );
    for (action, status) in [("start", "uncertain"), ("pause", "error")] {
        assert_eq!(
            send(action, json!({"action":action}))
                .await
                .unwrap()
                .json::<OperationReceipt>()
                .await
                .unwrap()
                .status,
            status
        );
    }
    for text in ["Vacuum status", "Dock the vacuum"] {
        let turn = phone
            .post(format!("{base}/api/turns"))
            .header(ORIGIN, &base)
            .json(&json!({"turn_id":Uuid::new_v4().to_string(),"text":text}))
            .send()
            .await
            .unwrap()
            .json::<TurnResponse>()
            .await
            .unwrap();
        assert_eq!(turn.status, "completed");
        if text == "Vacuum status" {
            assert!(turn.response_text.contains("83%"));
        } else {
            assert_eq!(turn.receipts[0].operation, "vacuum.command");
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    task.abort();
}

#[tokio::test]
async fn direct_ecovacs_snapshot_is_private_read_only_and_expires() {
    use serde_json::{json, Value};
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("ecovacs-status.json");
    let mut cfg = Config::for_tests(tmp.path().join("jarvis.sqlite"));
    cfg.ecovacs_status_file = Some(path.clone());
    let write = |at: i64| {
        std::fs::write(&path,json!({"state":"docked","station":"drying_mop","battery":100,"observed_at":at,"unexpected":"private"}).to_string()).unwrap()
    };
    let now = Utc::now().timestamp();
    write(now);
    std::fs::write(tmp.path().join("ecovacs-map.svg"), "<svg/>").unwrap();
    let servers = spawn_servers(cfg, Arc::new(FakeClock::new(Utc::now())))
        .await
        .unwrap();
    let base = format!("http://{}", servers.control_addr);
    let url = format!("{base}/api/vacuum");
    let map = format!("{url}/map");
    assert_eq!(Client::new().get(&map).send().await.unwrap().status(), 401);
    let phone = pair_controller(&servers.state.store, servers.control_addr, "Mac").await;
    let res = phone.get(&map).send().await.unwrap();
    assert_eq!(res.headers()["cache-control"], "private, no-store");
    assert_eq!(res.text().await.unwrap(), "<svg/>");
    let status = phone
        .get(&url)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(
        status,
        json!({"state":"docked","station":"drying_mop","battery":100,"observed_at":now})
    );
    let command=phone.post(format!("{base}/api/commands")).header(ORIGIN,&base)
        .json(&json!({"request_id":"read-only","operation":"vacuum.command","args":{"action":"start"}}))
        .send().await.unwrap().json::<OperationReceipt>().await.unwrap();
    assert_eq!(command.status, "disabled");
    let turn = phone
        .post(format!("{base}/api/turns"))
        .header(ORIGIN, &base)
        .json(&json!({"turn_id":Uuid::new_v4().to_string(),"text":"Vacuum status"}))
        .send()
        .await
        .unwrap()
        .json::<TurnResponse>()
        .await
        .unwrap();
    assert!(turn.response_text.contains("drying the mop"));
    write(now - 100);
    assert_eq!(phone.get(&url).send().await.unwrap().status(), 502);
}

#[cfg(unix)]
#[tokio::test]
async fn room_bridge_limits_targets_and_replays_without_redispatch() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let folder = TempDir::new_in("/tmp").unwrap();
    let socket = tokio::net::UnixListener::bind(folder.path().join("ecovacs-rooms.sock")).unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let received = count.clone();
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = socket.accept().await {
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let message: Value = serde_json::from_str(&line).unwrap();
            let reply = if message["op"] == "rooms" {
                json!({"revision":"abc","viewBox":"0 0 10 10","rooms":[{"id":4,"name":"Kitchen","path":"M1 1"}]})
            } else {
                assert_eq!(message, json!({"op":"clean","room_id":4,"revision":"abc"}));
                received.fetch_add(1, Ordering::SeqCst);
                json!({"result":"accepted"})
            };
            reader
                .get_mut()
                .write_all(reply.to_string().as_bytes())
                .await
                .unwrap();
        }
    });
    let mut cfg = Config::for_tests(folder.path().join("jarvis.sqlite"));
    cfg.ecovacs_status_file = Some(folder.path().join("ecovacs-status.json"));
    let servers = spawn_servers(cfg, Arc::new(FakeClock::new(Utc::now())))
        .await
        .unwrap();
    let base = format!("http://{}", servers.control_addr);
    let url = format!("{base}/api/vacuum/rooms");
    let model = format!("{base}/api/vacuum/model");
    let history = format!("{base}/api/vacuum/history");
    let routes =
        json!([{"revision":"abc","saved_at":100,"points":[[1.0,2.0,false],[3.0,4.0,true]]}]);
    std::fs::write(
        folder.path().join("ecovacs-history.json"),
        routes.to_string(),
    )
    .unwrap();
    assert_eq!(
        Client::new().get(&history).send().await.unwrap().status(),
        401
    );
    std::fs::write(folder.path().join("ecovacs-abc.glb"), b"glTF").unwrap();
    std::fs::write(folder.path().join("ecovacs-def.glb"), b"old").unwrap();
    assert_eq!(
        Client::new()
            .get(format!("{model}/abc"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(Client::new().get(&url).send().await.unwrap().status(), 401);
    let phone = pair_controller(&servers.state.store, servers.control_addr, "Phone").await;
    assert_eq!(
        phone
            .get(format!("{model}/def"))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let saved = phone.get(&history).send().await.unwrap();
    assert_eq!(saved.headers()["cache-control"], "private, no-store");
    assert_eq!(saved.json::<Value>().await.unwrap(), routes);
    let asset = phone.get(format!("{model}/abc")).send().await.unwrap();
    assert_eq!(asset.headers()["cache-control"], "private, no-store");
    assert_eq!(asset.headers()["content-type"], "model/gltf-binary");
    assert_eq!(&asset.bytes().await.unwrap()[..], b"glTF");
    let resp = phone.get(&url).send().await.unwrap();
    assert_eq!(resp.headers()["cache-control"], "private, no-store");
    assert_eq!(
        resp.json::<Value>().await.unwrap()["rooms"][0]["name"],
        "Kitchen"
    );
    for (key, id, rev, status) in [
        ("old", 4, "wrong", "error"),
        ("missing", 5, "abc", "error"),
        ("a", 4, "abc", "accepted_unconfirmed_state"),
        ("a", 4, "abc", "accepted_unconfirmed_state"),
    ] {
        let receipt=phone.post(format!("{base}/api/commands")).header(ORIGIN,&base)
        .json(&json!({"request_id":key,"operation":"vacuum.clean_room","args":{"room_id":id,"revision":rev}}))
        .send().await.unwrap().json::<OperationReceipt>().await.unwrap();
        assert_eq!(receipt.status, status);
    }
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let layout = phone
        .get(&url)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(layout["last_request"]["room_id"], 4);
    assert_eq!(layout["has_model"], true);
    assert!(layout["last_request"]["requested_at"].is_string());
    task.abort();
}
