use crate::agent::{self, AgentModel};
use crate::assets;
use crate::auth::{
    self, build_clear_cookie, build_session_cookie, extract_cookie, validate_origin, AuthError,
    DeviceRecord, DeviceRole, RateLimiter, CONTROLLER_COOKIE_NAME, DISPLAY_COOKIE_NAME,
};
use crate::clock::Clock;
use crate::config::{Config, Profile};
use crate::display::{DisplayClientMessage, DisplayHub, DisplayServerMessage, DisplayStatus};
use crate::groceries::{self, GroceryItem};
use crate::home::{self, HomeClient};
use crate::household::{self, ControllerEvent, ControllerHub, Household};
use crate::reminders::{self, ReminderTimeError};
use crate::store::{
    canonical_payload_hash, OperationReceipt, ReceiptContext, ReminderItem, Store, StoreError,
};
use crate::turns::{StopTurnResponse, TurnError, TurnManager, TurnResponse};
use crate::voice::{self, SttProvider, TtsProvider, ZeroizingAudio};
use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, DefaultBodyLimit, FromRequest, Multipart, Path, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const MAX_TURN_AUDIO_BYTES: usize = 10 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub revision: u64,
    pub groceries: Vec<GroceryItem>,
    pub reminders: Vec<ReminderItem>,
    pub display: DisplayStatus,
    pub last_receipt: Option<OperationReceipt>,
}

/// Optional injectable providers for deterministic tests and custom wiring.
#[derive(Default)]
pub struct ServerProviders {
    pub agent_model: Option<Arc<dyn AgentModel>>,
    pub stt_provider: Option<Arc<dyn SttProvider>>,
    pub tts_provider: Option<Arc<dyn TtsProvider>>,
    pub home_client: Option<Arc<dyn HomeClient>>,
    pub reminder_poll_interval: Option<Duration>,
}

#[derive(Clone)]
pub struct AppState {
    pub store: Store,
    pub config: Config,
    pub clock: Arc<dyn Clock>,
    pub display: Arc<DisplayHub>,
    pub controller_hub: Arc<ControllerHub>,
    pub rate_limiter: Arc<RateLimiter>,
    pub control_origins: Arc<HashSet<String>>,
    pub display_origins: Arc<HashSet<String>>,
    pub household: Household,
    pub turn_manager: Arc<TurnManager>,
    pub agent_model: Arc<dyn AgentModel>,
    pub stt_provider: Arc<dyn SttProvider>,
    pub tts_provider: Arc<dyn TtsProvider>,
}

impl AppState {
    /// Revoke a device in SQLite and immediately terminate any active controller or display WebSocket.
    pub async fn revoke_device(&self, device_id: &str) -> Result<bool, StoreError> {
        let revoked = auth::revoke_device(&self.store, device_id).await?;
        self.controller_hub
            .notify_device_revoked(device_id.to_string());
        self.display.revoke_device(device_id).await;
        self.turn_manager.clear_device_session(device_id);
        Ok(revoked)
    }

    pub async fn build_snapshot(&self, device_id: &str) -> Result<Snapshot, StoreError> {
        let list = groceries::list_groceries(&self.store).await?;
        let reminder_list = reminders::list_reminders(&self.store).await?;
        let display = self.display.status().await;
        let last_receipt = self.store.get_latest_receipt_for_device(device_id).await?;
        Ok(Snapshot {
            revision: list.revision,
            groceries: list.items,
            reminders: reminder_list,
            display,
            last_receipt,
        })
    }

    /// Trigger an immediate due-reminder check and broadcast updates if any changed.
    pub async fn check_due_reminders_now(&self) -> Result<usize, StoreError> {
        let res = reminders::check_due_reminders(&self.store).await?;
        if res.marked_due > 0 {
            self.controller_hub.broadcast_reminders(res.reminders);
        }
        Ok(res.marked_due)
    }
}

pub struct RunningServers {
    pub control_addr: SocketAddr,
    pub display_addr: SocketAddr,
    pub state: AppState,
    pub shutdown: CancellationToken,
    handles: Vec<JoinHandle<()>>,
}

impl RunningServers {
    pub async fn shutdown(self) {
        self.shutdown.cancel();
        for handle in self.handles {
            let _ = handle.await;
        }
    }
}

/// Initialize SQLite, bind both loopback listeners, optionally write `--port-file`,
/// and spawn the controller and display HTTP/WebSocket servers using default dev/live providers.
pub async fn spawn_servers(
    config: Config,
    clock: Arc<dyn Clock>,
) -> Result<RunningServers, Box<dyn std::error::Error + Send + Sync>> {
    spawn_servers_with_providers(config, clock, ServerProviders::default()).await
}

/// Initialize SQLite, run startup recovery (unfinished turns + overdue reminders),
/// bind both loopback listeners, and spawn all background tasks with custom/default providers.
pub async fn spawn_servers_with_providers(
    mut config: Config,
    clock: Arc<dyn Clock>,
    providers: ServerProviders,
) -> Result<RunningServers, Box<dyn std::error::Error + Send + Sync>> {
    let store = Store::open(&config.db_path, clock.clone()).await?;
    if config.seed_sample && config.profile == Profile::Dev {
        groceries::seed_sample_if_empty(&store).await?;
    }

    // Startup recovery: mark any overdue scheduled reminders as `due` immediately on launch.
    let _ = reminders::check_due_reminders(&store).await?;

    let control_listener = TcpListener::bind(config.control_addr).await?;
    let display_listener = TcpListener::bind(config.display_addr).await?;
    let control_addr = control_listener.local_addr()?;
    let display_addr = display_listener.local_addr()?;

    let control_origins = Arc::new(Config::build_allowed_origins(
        &config.control_origins,
        control_addr,
    ));
    let display_origins = Arc::new(Config::build_allowed_origins(
        &config.display_origins,
        display_addr,
    ));

    if let Some(port_file) = &config.port_file {
        if let Some(parent) = port_file.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let payload = serde_json::json!({
            "control_addr": control_addr.to_string(),
            "display_addr": display_addr.to_string(),
        });
        let tmp = port_file.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&payload)?)?;
        std::fs::rename(&tmp, port_file)?;
    }

    let display = Arc::new(DisplayHub::new(
        clock.clone(),
        config.display_ack_timeout_ms,
    ));
    let controller_hub = Arc::new(ControllerHub::new());
    let rate_limiter = Arc::new(RateLimiter::new(clock.clone(), 5, 60));

    let home_client = providers
        .home_client
        .or_else(|| home::build_home_client_from_config(&config));
    if let Some(hc) = &home_client {
        config.home_scene_name = Some(hc.configured_scene_name().to_string());
    } else {
        config.home_scene_name = None;
    }

    let agent_model = providers
        .agent_model
        .unwrap_or_else(|| agent::build_agent_model_from_config(&config));
    let (default_stt, default_tts) = voice::build_voice_providers_from_config(&config);
    let stt_provider = providers.stt_provider.unwrap_or(default_stt);
    let tts_provider = providers.tts_provider.unwrap_or(default_tts);

    let household = Household {
        store: store.clone(),
        display: display.clone(),
        controller_hub: controller_hub.clone(),
        home_client,
        vacuum: crate::vacuum::configured(&config),
        timezone: config.timezone.clone(),
    };
    let turn_manager = Arc::new(TurnManager::new(clock.clone(), config.agent_deadline_ms));

    let state = AppState {
        store,
        config,
        clock,
        display,
        controller_hub,
        rate_limiter,
        control_origins,
        display_origins,
        household,
        turn_manager,
        agent_model,
        stt_provider,
        tts_provider,
    };

    let shutdown = CancellationToken::new();
    let mut handles = Vec::new();

    // Forward display status changes to all controller WebSockets and expire stale sessions.
    {
        let display_hub = state.display.clone();
        let ctrl_hub = state.controller_hub.clone();
        let token = shutdown.clone();
        let mut status_rx = display_hub.subscribe_status();
        handles.push(tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            loop {
                tokio::select! {
                    _ = token.cancelled() => break,
                    _ = interval.tick() => {
                        display_hub.check_expiration().await;
                    }
                    res = status_rx.recv() => {
                        match res {
                            Ok(status) => ctrl_hub.broadcast_display_status(status),
                            Err(broadcast::error::RecvError::Lagged(_)) => {
                                let status = display_hub.status().await;
                                ctrl_hub.broadcast_display_status(status);
                            }
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                }
            }
        }));
    }

    // Local reminder scheduler: recheck overdue rows periodically so wake/clock advance marks
    // overdue reminders `due` once in SQLite and pushes `reminders_updated` to controllers.
    {
        let store_for_sched = state.store.clone();
        let ctrl_hub = state.controller_hub.clone();
        let token = shutdown.clone();
        let poll_dur = providers
            .reminder_poll_interval
            .unwrap_or_else(|| Duration::from_secs(1));
        handles.push(tokio::spawn(async move {
            let mut interval = tokio::time::interval(poll_dur);
            loop {
                tokio::select! {
                    _ = token.cancelled() => break,
                    _ = interval.tick() => {
                        if let Ok(res) = reminders::check_due_reminders(&store_for_sched).await {
                            if res.marked_due > 0 {
                                ctrl_hub.broadcast_reminders(res.reminders);
                            }
                        }
                    }
                }
            }
        }));
    }

    let control_router = build_control_router(state.clone());
    let display_router = build_display_router(state.clone());

    {
        let token = shutdown.clone();
        handles.push(tokio::spawn(async move {
            let svc = control_router.into_make_service_with_connect_info::<SocketAddr>();
            let _ = axum::serve(control_listener, svc)
                .with_graceful_shutdown(async move { token.cancelled().await })
                .await;
        }));
    }

    {
        let token = shutdown.clone();
        handles.push(tokio::spawn(async move {
            let svc = display_router.into_make_service_with_connect_info::<SocketAddr>();
            let _ = axum::serve(display_listener, svc)
                .with_graceful_shutdown(async move { token.cancelled().await })
                .await;
        }));
    }

    Ok(RunningServers {
        control_addr,
        display_addr,
        state,
        shutdown,
        handles,
    })
}

pub fn build_control_router(state: AppState) -> Router {
    Router::new()
        .route("/", get(|| async { Redirect::to("/control") }))
        .route("/control", get(assets::serve_index))
        .route("/assets/{*path}", get(assets::serve_static_asset))
        .route("/health", get(control_health))
        .route("/api/auth/status", get(control_auth_status))
        .route("/api/auth/pair", post(control_pair))
        .route("/api/auth/logout", post(control_logout))
        .route("/api/snapshot", get(control_snapshot))
        .route("/api/vacuum/rooms", get(control_vacuum_rooms))
        .route("/api/vacuum/history", get(control_vacuum_history))
        .route("/api/vacuum/model/{revision}", get(control_vacuum_model))
        .route("/api/vacuum/map", get(control_vacuum_map))
        .route("/api/vacuum", get(control_vacuum))
        .route("/api/commands", post(control_commands))
        .route(
            "/api/turns",
            post(control_post_turns).layer(DefaultBodyLimit::max(MAX_TURN_AUDIO_BYTES + 65536)),
        )
        .route("/api/turns/{id}", get(control_get_turn))
        .route("/api/turns/{id}/stop", post(control_stop_turn))
        .route("/api/turns/{id}/audio", get(control_get_turn_audio))
        .route("/ws", get(control_ws_upgrade))
        .with_state(state)
}

pub fn build_display_router(state: AppState) -> Router {
    Router::new()
        .route("/", get(|| async { Redirect::to("/display") }))
        .route("/display", get(assets::serve_index))
        .route("/assets/{*path}", get(assets::serve_static_asset))
        .route("/health", get(display_health))
        .route("/api/display/auth/status", get(display_auth_status))
        .route("/api/display/auth", post(display_pair))
        .route("/api/display/session/test-card", post(display_test_card))
        .route("/api/display/session/enable", post(display_enable_session))
        .route("/api/display/session/end", post(display_end_session))
        .route("/ws", get(display_ws_upgrade))
        .with_state(state)
}

// ---------------------------------------------------------------------------
// Error & Auth Helpers
// ---------------------------------------------------------------------------

struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(serde_json::json!({ "error": self.message })),
        )
            .into_response()
    }
}

impl From<StoreError> for ApiError {
    fn from(err: StoreError) -> Self {
        match err {
            StoreError::IdempotencyConflict => ApiError::new(
                StatusCode::CONFLICT,
                "request_id already used with a different payload",
            ),
            StoreError::NotFound(msg) => ApiError::new(StatusCode::NOT_FOUND, msg),
            StoreError::Validation(msg) => ApiError::new(StatusCode::BAD_REQUEST, msg),
            StoreError::Db(_) | StoreError::Io(_) => {
                ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal storage error")
            }
        }
    }
}

async fn authenticate_controller(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<DeviceRecord, ApiError> {
    if let Some(token) = extract_cookie(headers, CONTROLLER_COOKIE_NAME) {
        let device = auth::verify_session_token(&state.store, &token).await?;
        return match device {
            Some(d) if d.role == DeviceRole::Controller => Ok(d),
            Some(_) => Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "credential role is not authorized for controller access",
            )),
            None => Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "invalid or revoked controller session",
            )),
        };
    }

    if extract_cookie(headers, DISPLAY_COOKIE_NAME).is_some() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "display credentials are not allowed on the controller surface",
        ));
    }

    Err(ApiError::new(
        StatusCode::UNAUTHORIZED,
        "controller authentication required",
    ))
}

async fn authenticate_display(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<DeviceRecord, ApiError> {
    if let Some(token) = extract_cookie(headers, DISPLAY_COOKIE_NAME) {
        let device = auth::verify_session_token(&state.store, &token).await?;
        return match device {
            Some(d) if d.role == DeviceRole::Display => Ok(d),
            Some(_) => Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "credential role is not authorized for display access",
            )),
            None => Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "invalid or revoked display session",
            )),
        };
    }

    if extract_cookie(headers, CONTROLLER_COOKIE_NAME).is_some() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "controller credentials are not allowed on the display surface",
        ));
    }

    Err(ApiError::new(
        StatusCode::UNAUTHORIZED,
        "display authentication required",
    ))
}

fn check_origin(
    headers: &HeaderMap,
    allowed: &HashSet<String>,
    required: bool,
) -> Result<(), ApiError> {
    validate_origin(headers, allowed, required)
        .map_err(|_| ApiError::new(StatusCode::FORBIDDEN, "unexpected request origin"))
}

// ---------------------------------------------------------------------------
// Controller HTTP Handlers (Port 8787)
// ---------------------------------------------------------------------------

async fn control_health() -> impl IntoResponse {
    Json(serde_json::json!({
        "status": "ok",
        "role_surface": "controller"
    }))
}

#[derive(Serialize)]
struct ControlAuthStatusResponse {
    authenticated: bool,
    device_id: Option<String>,
    device_name: Option<String>,
    role: Option<DeviceRole>,
    profile: &'static str,
    cloud_voice_enabled: bool,
    vacuum_enabled: bool,
    vacuum_control: bool,
    vacuum_map: bool,
    home_scene_name: Option<String>,
}

async fn control_auth_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ControlAuthStatusResponse>, ApiError> {
    let device = match extract_cookie(&headers, CONTROLLER_COOKIE_NAME) {
        Some(token) => auth::verify_session_token(&state.store, &token)
            .await?
            .filter(|d| d.role == DeviceRole::Controller),
        None => None,
    };

    Ok(Json(ControlAuthStatusResponse {
        authenticated: device.is_some(),
        device_id: device.as_ref().map(|d| d.id.clone()),
        device_name: device.as_ref().map(|d| d.name.clone()),
        role: device.as_ref().map(|d| d.role),
        profile: state.config.profile.as_str(),
        cloud_voice_enabled: state.config.cloud_voice_enabled,
        vacuum_control: device.is_some() && state.household.vacuum_control_enabled(),
        vacuum_map: device.is_some()
            && state
                .config
                .ecovacs_status_file
                .as_ref()
                .is_some_and(|p| p.with_file_name("ecovacs-map.svg").is_file()),
        vacuum_enabled: device.is_some() && state.household.vacuum.is_some(),
        home_scene_name: device
            .as_ref()
            .and_then(|_| state.config.home_scene_name.clone()),
    }))
}

#[derive(Deserialize)]
struct PairRequest {
    code: String,
}

async fn control_pair(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<PairRequest>,
) -> Result<Response, ApiError> {
    check_origin(&headers, &state.control_origins, false)?;

    let rate_key = format!("control:{}", peer.ip());
    if !state.rate_limiter.is_allowed(&rate_key) {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too many failed pairing attempts; please wait and try again",
        ));
    }

    match auth::exchange_pairing_code(&state.store, &req.code, DeviceRole::Controller).await {
        Ok(session) => {
            let cookie = build_session_cookie(
                CONTROLLER_COOKIE_NAME,
                &session.session_token,
                state.config.secure_cookies,
            );
            let mut resp = Json(serde_json::json!({
                "device_id": session.device_id,
                "device_name": session.device_name,
                "role": session.role,
            }))
            .into_response();
            if let Ok(val) = HeaderValue::from_str(&cookie) {
                resp.headers_mut().append(header::SET_COOKIE, val);
            }
            Ok(resp)
        }
        Err(AuthError::InvalidCode) => {
            state.rate_limiter.record_failure(&rate_key);
            Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "invalid, expired, or already-used pairing code",
            ))
        }
        Err(AuthError::RateLimited) => Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate limit exceeded",
        )),
        Err(AuthError::Store(e)) => Err(e.into()),
    }
}

async fn control_logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    check_origin(&headers, &state.control_origins, false)?;

    if let Some(token) = extract_cookie(&headers, CONTROLLER_COOKIE_NAME) {
        if let Some(device) = auth::verify_session_token(&state.store, &token).await? {
            if device.role == DeviceRole::Controller {
                let _ = state.revoke_device(&device.id).await;
            }
        }
    }

    let clear = build_clear_cookie(CONTROLLER_COOKIE_NAME, state.config.secure_cookies);
    let mut resp = Json(serde_json::json!({ "status": "ok" })).into_response();
    if let Ok(val) = HeaderValue::from_str(&clear) {
        resp.headers_mut().append(header::SET_COOKIE, val);
    }
    Ok(resp)
}

async fn control_snapshot(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Snapshot>, ApiError> {
    let device = authenticate_controller(&state, &headers).await?;
    let snapshot = state.build_snapshot(&device.id).await?;
    Ok(Json(snapshot))
}

#[derive(Deserialize)]
struct CommandRequest {
    request_id: String,
    operation: String,
    #[serde(default)]
    args: serde_json::Value,
}

#[derive(Deserialize)]
struct AddGroceryArgs {
    name: String,
    #[serde(default)]
    quantity: Option<String>,
}

#[derive(Deserialize)]
struct SetCheckedArgs {
    id: String,
    checked: bool,
}

#[derive(Deserialize)]
struct UndoArgs {
    receipt_id: String,
    item_id: String,
    expected_updated_at: DateTime<Utc>,
}

#[derive(Deserialize, Default)]
struct ShowGroceriesArgs {
    #[serde(default)]
    room: Option<String>,
}

#[derive(Deserialize)]
struct CreateReminderArgs {
    title: String,
    #[serde(default)]
    due_at_utc: Option<String>,
    #[serde(default)]
    local_datetime: Option<String>,
}

#[derive(Deserialize)]
struct ReminderIdArgs {
    id: String,
}

#[derive(Deserialize)]
struct ActivateSceneArgs {
    scene_name: String,
}

async fn control_vacuum_rooms(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    check_origin(&headers, &state.control_origins, false)?;
    authenticate_controller(&state, &headers).await?;
    let unavailable = || ApiError::new(StatusCode::NOT_FOUND, "No room map available.");
    let vacuum = state.household.vacuum.as_ref().ok_or_else(unavailable)?;
    let layout = vacuum.rooms().await.ok_or_else(unavailable)?;
    // An accepted target is separate from the robot's measured location and activity.
    let last_request = state
        .store
        .latest_room_request()
        .await?
        .and_then(|(hash, at)| {
            layout
                .rooms
                .iter()
                .find(|room| {
                    canonical_payload_hash(
                        "vacuum.clean_room",
                        &serde_json::json!({
                            "room_id":room.id, "revision":layout.revision
                        }),
                    ) == hash
                })
                .map(|room| serde_json::json!({"room_id":room.id,"requested_at":at}))
        });
    let has_model = model_path(&state, &layout.revision).is_some_and(|path| path.is_file());
    let body = serde_json::json!({"revision":layout.revision,"rooms":layout.rooms,"has_model":has_model,
        "viewBox":layout.view_box,"last_request":last_request});
    Ok(([(header::CACHE_CONTROL, "private, no-store")], Json(body)).into_response())
}

#[derive(Deserialize, Serialize)]
struct SavedRoute {
    revision: String,
    saved_at: i64,
    points: Vec<(f64, f64, bool)>,
}

async fn control_vacuum_history(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    check_origin(&headers, &state.control_origins, false)?;
    authenticate_controller(&state, &headers).await?;
    let missing = || ApiError::new(StatusCode::NOT_FOUND, "No route history.");
    let path = state
        .config
        .ecovacs_status_file
        .as_ref()
        .ok_or_else(missing)?
        .with_file_name("ecovacs-history.json");
    let routes: Vec<SavedRoute> = match tokio::fs::read(path).await {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| missing())?,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => vec![],
        Err(_) => return Err(missing()),
    };
    Ok(([(header::CACHE_CONTROL, "private, no-store")], Json(routes)).into_response())
}

fn model_path(state: &AppState, revision: &str) -> Option<std::path::PathBuf> {
    if revision.is_empty()
        || revision.len() > 64
        || !revision.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    Some(
        state
            .config
            .ecovacs_status_file
            .as_ref()?
            .with_file_name(format!("ecovacs-{revision}.glb")),
    )
}

async fn control_vacuum_model(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(revision): Path<String>,
) -> Result<Response, ApiError> {
    check_origin(&headers, &state.control_origins, false)?;
    authenticate_controller(&state, &headers).await?;
    let missing = || ApiError::new(StatusCode::NOT_FOUND, "No model for this map.");
    let vacuum = state.household.vacuum.as_ref().ok_or_else(missing)?;
    let layout = vacuum.rooms().await.ok_or_else(missing)?;
    if layout.revision != revision {
        return Err(missing());
    }
    let path = model_path(&state, &layout.revision).ok_or_else(missing)?;
    let bytes = tokio::fs::read(path).await.map_err(|_| missing())?;
    Ok((
        [
            ("content-type", "model/gltf-binary"),
            ("cache-control", "private, no-store"),
            ("x-content-type-options", "nosniff"),
            ("cross-origin-resource-policy", "same-origin"),
        ],
        bytes,
    )
        .into_response())
}

async fn control_vacuum_map(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    check_origin(&headers, &state.control_origins, false)?;
    authenticate_controller(&state, &headers).await?;
    let missing = || ApiError::new(StatusCode::NOT_FOUND, "No vacuum map available.");
    let path = state
        .config
        .ecovacs_status_file
        .as_ref()
        .ok_or_else(missing)?
        .with_file_name("ecovacs-map.svg");
    let svg = tokio::fs::read(path).await.map_err(|_| missing())?;
    Ok((
        [
            ("content-type", "image/svg+xml"),
            ("cache-control", "private, no-store"),
            (
                "content-security-policy",
                "sandbox; default-src 'none'; style-src 'unsafe-inline'; img-src data:",
            ),
            ("x-content-type-options", "nosniff"),
            ("cross-origin-resource-policy", "same-origin"),
        ],
        svg,
    )
        .into_response())
}

async fn control_vacuum(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    check_origin(&headers, &state.control_origins, false)?;
    authenticate_controller(&state, &headers).await?;
    let vacuum = state
        .household
        .vacuum
        .as_ref()
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "No vacuum configured."))?;
    vacuum
        .status()
        .await
        .map(|s| ([(header::CACHE_CONTROL, "private, no-store")], Json(s)).into_response())
        .ok_or_else(|| ApiError::new(StatusCode::BAD_GATEWAY, "Could not read vacuum status."))
}

async fn control_commands(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CommandRequest>,
) -> Result<Json<OperationReceipt>, ApiError> {
    check_origin(&headers, &state.control_origins, false)?;
    let device = authenticate_controller(&state, &headers).await?;

    let request_id = req.request_id.trim().to_string();
    if request_id.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "request_id must not be empty",
        ));
    }

    let args = if req.args.is_null() {
        serde_json::json!({})
    } else {
        req.args
    };
    let payload_hash = canonical_payload_hash(&req.operation, &args);
    let ctx = ReceiptContext::Direct {
        request_id: request_id.clone(),
    };

    match req.operation.as_str() {
        "groceries.add" => {
            let parsed: AddGroceryArgs = serde_json::from_value(args).map_err(|e| {
                ApiError::new(StatusCode::BAD_REQUEST, format!("invalid args: {e}"))
            })?;
            let outcome = groceries::add_grocery(
                &state.store,
                &device.id,
                ctx,
                &payload_hash,
                &parsed.name,
                parsed.quantity,
            )
            .await?;

            state.household.publish_groceries(&outcome).await;
            Ok(Json(outcome.receipt))
        }
        "groceries.set_checked" => {
            let parsed: SetCheckedArgs = serde_json::from_value(args).map_err(|e| {
                ApiError::new(StatusCode::BAD_REQUEST, format!("invalid args: {e}"))
            })?;
            let outcome = groceries::set_grocery_checked(
                &state.store,
                &device.id,
                ctx,
                &payload_hash,
                &parsed.id,
                parsed.checked,
            )
            .await?;

            state.household.publish_groceries(&outcome).await;
            Ok(Json(outcome.receipt))
        }
        "groceries.undo" => {
            let parsed: UndoArgs = serde_json::from_value(args).map_err(|e| {
                ApiError::new(StatusCode::BAD_REQUEST, format!("invalid args: {e}"))
            })?;
            let outcome = groceries::undo_grocery(
                &state.store,
                &device.id,
                ctx,
                &payload_hash,
                &parsed.receipt_id,
                &parsed.item_id,
                parsed.expected_updated_at,
            )
            .await?;

            state.household.publish_groceries(&outcome).await;
            Ok(Json(outcome.receipt))
        }
        "display.show_groceries" => {
            let parsed: ShowGroceriesArgs = serde_json::from_value(args).unwrap_or_default();
            let saved = household::execute_display_show_groceries(
                &state.household,
                &device.id,
                ctx,
                &payload_hash,
                parsed.room.as_deref(),
            )
            .await?;
            Ok(Json(saved))
        }
        "display.dismiss" => {
            let saved = household::execute_display_dismiss(
                &state.household,
                &device.id,
                ctx,
                &payload_hash,
            )
            .await?;
            Ok(Json(saved))
        }
        "reminders.create" => {
            let parsed: CreateReminderArgs = serde_json::from_value(args).map_err(|e| {
                ApiError::new(StatusCode::BAD_REQUEST, format!("invalid args: {e}"))
            })?;
            let due_at_utc = reminders::parse_due_time(
                parsed.due_at_utc.as_deref(),
                parsed.local_datetime.as_deref(),
                &state.config.timezone,
            )
            .map_err(|err| match err {
                ReminderTimeError::NeedsClarification(msg) => {
                    ApiError::new(StatusCode::BAD_REQUEST, msg)
                }
                ReminderTimeError::AmbiguousLocalTime { message, .. } => {
                    ApiError::new(StatusCode::BAD_REQUEST, message)
                }
                ReminderTimeError::NonexistentLocalTime { message, .. } => {
                    ApiError::new(StatusCode::BAD_REQUEST, message)
                }
                other => ApiError::new(StatusCode::BAD_REQUEST, other.to_string()),
            })?;

            let outcome = reminders::create_reminder(
                &state.store,
                &device.id,
                ctx,
                &payload_hash,
                &parsed.title,
                due_at_utc,
                &state.config.timezone,
            )
            .await?;

            state.household.publish_reminders(&outcome);
            Ok(Json(outcome.receipt))
        }
        "reminders.acknowledge" => {
            let parsed: ReminderIdArgs = serde_json::from_value(args).map_err(|e| {
                ApiError::new(StatusCode::BAD_REQUEST, format!("invalid args: {e}"))
            })?;
            let outcome = reminders::acknowledge_reminder(
                &state.store,
                &device.id,
                ctx,
                &payload_hash,
                &parsed.id,
            )
            .await?;

            state.household.publish_reminders(&outcome);
            Ok(Json(outcome.receipt))
        }
        "reminders.cancel" => {
            let parsed: ReminderIdArgs = serde_json::from_value(args).map_err(|e| {
                ApiError::new(StatusCode::BAD_REQUEST, format!("invalid args: {e}"))
            })?;
            let outcome = reminders::cancel_reminder(
                &state.store,
                &device.id,
                ctx,
                &payload_hash,
                &parsed.id,
            )
            .await?;

            state.household.publish_reminders(&outcome);
            Ok(Json(outcome.receipt))
        }
        "vacuum.clean_room" => {
            let selection: crate::vacuum::CleanRoom =
                serde_json::from_value(args).map_err(|_| {
                    ApiError::new(
                        StatusCode::BAD_REQUEST,
                        "Expected a room ID and map revision.",
                    )
                })?;
            Ok(Json(
                household::execute_room_clean(
                    &state.household,
                    &device.id,
                    ctx,
                    &payload_hash,
                    selection,
                )
                .await?,
            ))
        }
        "vacuum.command" => {
            let command: crate::vacuum::Command = serde_json::from_value(args).map_err(|_| {
                ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "Expected a vacuum action of start, pause or dock.",
                )
            })?;
            Ok(Json(
                household::execute_vacuum(
                    &state.household,
                    &device.id,
                    ctx,
                    &payload_hash,
                    command.action,
                )
                .await?,
            ))
        }
        "home.activate_scene" => {
            let parsed: ActivateSceneArgs = serde_json::from_value(args).map_err(|e| {
                ApiError::new(StatusCode::BAD_REQUEST, format!("invalid args: {e}"))
            })?;
            let saved = household::execute_home_activate_scene(
                &state.household,
                &device.id,
                ctx,
                &payload_hash,
                &parsed.scene_name,
            )
            .await?;
            Ok(Json(saved))
        }
        other => Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("unknown operation: {other}"),
        )),
    }
}

// ---------------------------------------------------------------------------
// Turns & Voice HTTP Handlers (U4 & U5)
// ---------------------------------------------------------------------------

impl From<TurnError> for ApiError {
    fn from(err: TurnError) -> Self {
        match err {
            TurnError::InvalidTurnId => ApiError::new(StatusCode::BAD_REQUEST, err.to_string()),
            TurnError::Forbidden => ApiError::new(StatusCode::FORBIDDEN, err.to_string()),
            TurnError::NotFound => ApiError::new(StatusCode::NOT_FOUND, err.to_string()),
            TurnError::AudioNotFound => ApiError::new(StatusCode::NOT_FOUND, err.to_string()),
            TurnError::Store(e) => e.into(),
        }
    }
}

#[derive(Deserialize)]
struct TextTurnRequest {
    turn_id: String,
    text: String,
}

async fn control_post_turns(
    State(state): State<AppState>,
    headers: HeaderMap,
    request: Request,
) -> Result<Json<TurnResponse>, ApiError> {
    check_origin(&headers, &state.control_origins, false)?;
    let device = authenticate_controller(&state, &headers).await?;

    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    if content_type.starts_with("multipart/form-data") {
        let mut multipart = Multipart::from_request(request, &state)
            .await
            .map_err(|e| {
                ApiError::new(StatusCode::BAD_REQUEST, format!("invalid multipart: {e}"))
            })?;

        let mut turn_id: Option<String> = None;
        let mut audio_bytes: Option<Vec<u8>> = None;
        let mut mime_type: Option<String> = None;

        while let Some(field) = multipart
            .next_field()
            .await
            .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("multipart error: {e}")))?
        {
            match field.name() {
                Some("turn_id") => {
                    let val = field.text().await.map_err(|e| {
                        ApiError::new(StatusCode::BAD_REQUEST, format!("invalid turn_id: {e}"))
                    })?;
                    turn_id = Some(val);
                }
                Some("mime_type") => {
                    let val = field.text().await.map_err(|e| {
                        ApiError::new(StatusCode::BAD_REQUEST, format!("invalid mime_type: {e}"))
                    })?;
                    if !val.trim().is_empty() {
                        mime_type = Some(val.trim().to_string());
                    }
                }
                Some("audio") => {
                    if mime_type.is_none() {
                        if let Some(ct) = field.content_type() {
                            mime_type = Some(ct.to_string());
                        }
                    }
                    let bytes = field.bytes().await.map_err(|e| {
                        ApiError::new(StatusCode::BAD_REQUEST, format!("invalid audio field: {e}"))
                    })?;
                    if bytes.len() > MAX_TURN_AUDIO_BYTES {
                        return Err(ApiError::new(
                            StatusCode::PAYLOAD_TOO_LARGE,
                            "audio recording exceeds maximum allowed size",
                        ));
                    }
                    audio_bytes = Some(bytes.to_vec());
                }
                _ => {}
            }
        }

        let turn_id = turn_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ApiError::new(StatusCode::BAD_REQUEST, "missing multipart field 'turn_id'")
            })?;
        let raw_audio = audio_bytes.ok_or_else(|| {
            ApiError::new(StatusCode::BAD_REQUEST, "missing multipart field 'audio'")
        })?;
        let audio = ZeroizingAudio::new(
            raw_audio,
            mime_type.unwrap_or_else(|| "audio/webm".to_string()),
        );

        let resp = state
            .turn_manager
            .execute_voice_turn(
                &state.store,
                &state.agent_model,
                &state.stt_provider,
                &state.tts_provider,
                &state.household,
                &device,
                &turn_id,
                audio,
            )
            .await?;
        Ok(Json(resp))
    } else {
        let bytes = Bytes::from_request(request, &state)
            .await
            .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("invalid body: {e}")))?;
        let parsed: TextTurnRequest = serde_json::from_slice(&bytes)
            .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")))?;

        let resp = state
            .turn_manager
            .execute_text_turn(
                &state.store,
                &state.agent_model,
                &state.household,
                &device,
                &parsed.turn_id,
                &parsed.text,
            )
            .await?;
        Ok(Json(resp))
    }
}

async fn control_get_turn(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<TurnResponse>, ApiError> {
    let device = authenticate_controller(&state, &headers).await?;
    let resp = state
        .turn_manager
        .get_turn(&state.store, &device.id, &id)
        .await?;
    Ok(Json(resp))
}

async fn control_stop_turn(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<StopTurnResponse>, ApiError> {
    check_origin(&headers, &state.control_origins, false)?;
    let device = authenticate_controller(&state, &headers).await?;
    let resp = state
        .turn_manager
        .stop_turn(&state.store, &device.id, &id)
        .await?;
    Ok(Json(resp))
}

async fn control_get_turn_audio(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let device = authenticate_controller(&state, &headers).await?;
    let mp3 = state
        .turn_manager
        .get_turn_audio(&state.store, &device.id, &id)
        .await?;

    let mut resp = Response::new(axum::body::Body::from(mp3));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/mpeg"));
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(resp)
}

// ---------------------------------------------------------------------------
// Controller WebSocket (Port 8787)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ControllerClientWsMsg {
    RequestSnapshot,
    Ping,
}

async fn control_ws_upgrade(
    State(state): State<AppState>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    check_origin(&headers, &state.control_origins, true)?;
    let device = authenticate_controller(&state, &headers).await?;
    Ok(ws.on_upgrade(move |socket| handle_control_ws(state, device, socket)))
}

async fn handle_control_ws(state: AppState, device: DeviceRecord, socket: WebSocket) {
    let (mut sender, mut receiver) = socket.split();
    let mut events = state.controller_hub.subscribe();

    if let Ok(snapshot) = state.build_snapshot(&device.id).await {
        let msg = serde_json::json!({
            "type": "snapshot",
            "data": snapshot,
        });
        if sender
            .send(Message::Text(msg.to_string().into()))
            .await
            .is_err()
        {
            return;
        }
    }

    let mut revoke_poll = tokio::time::interval(std::time::Duration::from_millis(500));
    revoke_poll.tick().await;

    loop {
        tokio::select! {
            _ = revoke_poll.tick() => {
                match auth::is_device_active(&state.store, &device.id).await {
                    Ok(true) => {}
                    Ok(false) => {
                        let _ = sender
                            .send(Message::Text(serde_json::json!({"type": "revoked"}).to_string().into()))
                            .await;
                        let _ = sender.send(Message::Close(None)).await;
                        break;
                    }
                    Err(_) => {}
                }
            }
            ev = events.recv() => {
                match ev {
                    Ok(ControllerEvent::DeviceRevoked(revoked_id)) => {
                        if revoked_id == device.id {
                            let _ = sender
                                .send(Message::Text(serde_json::json!({"type": "revoked"}).to_string().into()))
                                .await;
                            let _ = sender.send(Message::Close(None)).await;
                            break;
                        }
                    }
                    Ok(ControllerEvent::GroceriesUpdated { revision, groceries }) => {
                        let payload = serde_json::json!({
                            "type": "groceries_updated",
                            "revision": revision,
                            "groceries": groceries,
                        });
                        if sender.send(Message::Text(payload.to_string().into())).await.is_err() {
                            break;
                        }
                    }
                    Ok(ControllerEvent::RemindersUpdated { reminders }) => {
                        let payload = serde_json::json!({
                            "type": "reminders_updated",
                            "reminders": reminders,
                        });
                        if sender.send(Message::Text(payload.to_string().into())).await.is_err() {
                            break;
                        }
                    }
                    Ok(ControllerEvent::DisplayStatus(display)) => {
                        let payload = serde_json::json!({
                            "type": "display_status",
                            "display": display,
                        });
                        if sender.send(Message::Text(payload.to_string().into())).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if let Ok(snapshot) = state.build_snapshot(&device.id).await {
                            let payload = serde_json::json!({
                                "type": "snapshot",
                                "data": snapshot,
                            });
                            if sender.send(Message::Text(payload.to_string().into())).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = receiver.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        if !auth::is_device_active(&state.store, &device.id).await.unwrap_or(false) {
                            let _ = sender
                                .send(Message::Text(serde_json::json!({"type": "revoked"}).to_string().into()))
                                .await;
                            let _ = sender.send(Message::Close(None)).await;
                            break;
                        }
                        if let Ok(parsed) = serde_json::from_str::<ControllerClientWsMsg>(text.as_str()) {
                            match parsed {
                                ControllerClientWsMsg::RequestSnapshot => {
                                    if let Ok(snapshot) = state.build_snapshot(&device.id).await {
                                        let payload = serde_json::json!({
                                            "type": "snapshot",
                                            "data": snapshot,
                                        });
                                        if sender.send(Message::Text(payload.to_string().into())).await.is_err() {
                                            break;
                                        }
                                    }
                                }
                                ControllerClientWsMsg::Ping => {
                                    let payload = serde_json::json!({"type": "pong"});
                                    if sender.send(Message::Text(payload.to_string().into())).await.is_err() {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Ping(data))) => {
                        if sender.send(Message::Pong(data)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Display HTTP Handlers (Port 8788)
// ---------------------------------------------------------------------------

async fn display_health() -> impl IntoResponse {
    Json(serde_json::json!({
        "status": "ok",
        "role_surface": "display"
    }))
}

#[derive(Serialize)]
struct DisplayAuthStatusResponse {
    authenticated: bool,
    device_id: Option<String>,
    device_name: Option<String>,
    role: Option<DeviceRole>,
}

async fn display_auth_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<DisplayAuthStatusResponse>, ApiError> {
    let device = match extract_cookie(&headers, DISPLAY_COOKIE_NAME) {
        Some(token) => auth::verify_session_token(&state.store, &token)
            .await?
            .filter(|d| d.role == DeviceRole::Display),
        None => None,
    };

    Ok(Json(DisplayAuthStatusResponse {
        authenticated: device.is_some(),
        device_id: device.as_ref().map(|d| d.id.clone()),
        device_name: device.as_ref().map(|d| d.name.clone()),
        role: device.as_ref().map(|d| d.role),
    }))
}

async fn display_pair(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<PairRequest>,
) -> Result<Response, ApiError> {
    check_origin(&headers, &state.display_origins, false)?;

    let rate_key = format!("display:{}", peer.ip());
    if !state.rate_limiter.is_allowed(&rate_key) {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too many failed display pairing attempts; please wait and try again",
        ));
    }

    match auth::exchange_pairing_code(&state.store, &req.code, DeviceRole::Display).await {
        Ok(session) => {
            // The local Mac display listener (127.0.0.1:8788) stays outside Tailscale Serve over
            // loopback HTTP; only mark its cookie Secure if all configured display origins use HTTPS.
            let display_cookie_secure = state.config.secure_cookies
                && !state.display_origins.is_empty()
                && state
                    .display_origins
                    .iter()
                    .all(|origin| origin.starts_with("https://"));
            let cookie = build_session_cookie(
                DISPLAY_COOKIE_NAME,
                &session.session_token,
                display_cookie_secure,
            );
            let mut resp = Json(serde_json::json!({
                "device_id": session.device_id,
                "device_name": session.device_name,
                "role": session.role,
            }))
            .into_response();
            if let Ok(val) = HeaderValue::from_str(&cookie) {
                resp.headers_mut().append(header::SET_COOKIE, val);
            }
            Ok(resp)
        }
        Err(AuthError::InvalidCode) => {
            state.rate_limiter.record_failure(&rate_key);
            Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "invalid, expired, or already-used display code",
            ))
        }
        Err(AuthError::RateLimited) => Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate limit exceeded",
        )),
        Err(AuthError::Store(e)) => Err(e.into()),
    }
}

#[derive(Deserialize, Default)]
struct TestCardRequest {
    #[serde(default)]
    label: Option<String>,
}

async fn display_test_card(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<impl IntoResponse, ApiError> {
    check_origin(&headers, &state.display_origins, false)?;
    let _device = authenticate_display(&state, &headers).await?;
    let parsed: TestCardRequest = if body.is_empty() {
        TestCardRequest::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")))?
    };
    let resp = state.display.request_test_card(parsed.label).await;
    Ok(Json(resp))
}

#[derive(Deserialize)]
struct EnableSessionRequest {
    test_card_confirmed: bool,
    #[serde(default)]
    duration_seconds: Option<u64>,
    #[serde(default)]
    idle_timeout_seconds: Option<u64>,
}

async fn display_enable_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<EnableSessionRequest>,
) -> Result<impl IntoResponse, ApiError> {
    check_origin(&headers, &state.display_origins, false)?;
    let _device = authenticate_display(&state, &headers).await?;
    match state
        .display
        .enable_session(
            req.test_card_confirmed,
            req.duration_seconds,
            req.idle_timeout_seconds,
        )
        .await
    {
        Ok(resp) => Ok(Json(resp)),
        Err(msg) => Err(ApiError::new(StatusCode::BAD_REQUEST, msg)),
    }
}

async fn display_end_session(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    check_origin(&headers, &state.display_origins, false)?;
    let _device = authenticate_display(&state, &headers).await?;
    state.display.end_session().await;
    Ok(Json(serde_json::json!({ "status": "ok" })))
}

// ---------------------------------------------------------------------------
// Display WebSocket (Port 8788)
// ---------------------------------------------------------------------------

async fn display_ws_upgrade(
    State(state): State<AppState>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    check_origin(&headers, &state.display_origins, true)?;
    let device = authenticate_display(&state, &headers).await?;
    Ok(ws.on_upgrade(move |socket| handle_display_ws(state, device, socket)))
}

async fn handle_display_ws(state: AppState, device: DeviceRecord, socket: WebSocket) {
    let (mut sender, mut receiver) = socket.split();
    let (conn_id, mut out_rx) = state.display.register_connection(device.id.clone()).await;

    let mut revoke_poll = tokio::time::interval(std::time::Duration::from_millis(500));
    revoke_poll.tick().await;

    loop {
        tokio::select! {
            _ = revoke_poll.tick() => {
                match auth::is_device_active(&state.store, &device.id).await {
                    Ok(true) => {}
                    Ok(false) => {
                        if let Ok(txt) = serde_json::to_string(&DisplayServerMessage::Revoked) {
                            let _ = sender.send(Message::Text(txt.into())).await;
                        }
                        let _ = sender.send(Message::Close(None)).await;
                        break;
                    }
                    Err(_) => {}
                }
            }
            outbound = out_rx.recv() => {
                match outbound {
                    Some(msg) => {
                        let is_revoked = matches!(msg, DisplayServerMessage::Revoked);
                        if let Ok(txt) = serde_json::to_string(&msg) {
                            if sender.send(Message::Text(txt.into())).await.is_err() {
                                break;
                            }
                        }
                        if is_revoked {
                            let _ = sender.send(Message::Close(None)).await;
                            break;
                        }
                    }
                    None => break,
                }
            }
            incoming = receiver.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        if !auth::is_device_active(&state.store, &device.id).await.unwrap_or(false) {
                            if let Ok(txt) = serde_json::to_string(&DisplayServerMessage::Revoked) {
                                let _ = sender.send(Message::Text(txt.into())).await;
                            }
                            let _ = sender.send(Message::Close(None)).await;
                            break;
                        }
                        if let Ok(parsed) = serde_json::from_str::<DisplayClientMessage>(text.as_str()) {
                            state.display.handle_client_message(conn_id, parsed).await;
                        }
                    }
                    Some(Ok(Message::Ping(data))) => {
                        if sender.send(Message::Pong(data)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }

    state.display.unregister_connection(conn_id).await;
}
