//! One configured vacuum. Only the adapter knows its external entity ID.
use crate::config::Config;
use async_trait::async_trait;
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use std::{sync::Arc, time::Duration};

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Start,
    Pause,
    Dock,
}

impl Action {
    pub fn name(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Pause => "pause",
            Self::Dock => "dock",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    pub action: Action,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Status {
    pub state: State,
    pub battery: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub station: Option<Station>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tracking: Option<Tracking>,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Tracking {
    pub revision: String,
    pub robot: Option<[f64; 2]>,
    pub dock: Option<[f64; 2]>,
    pub points: Vec<(f64, f64, bool)>,
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Station {
    Idle,
    DryingMop,
    WashingMop,
    EmptyingDustbin,
    #[serde(other)]
    Unknown,
}

impl Station {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::DryingMop => "drying the mop",
            Self::WashingMop => "washing the mop",
            Self::EmptyingDustbin => "emptying the dustbin",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Cleaning,
    Docked,
    Idle,
    Paused,
    Returning,
    Error,
    Unavailable,
    #[serde(other)]
    Unknown,
}

pub enum Outcome {
    Accepted,
    Rejected,
    Uncertain,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Room {
    pub id: u32,
    pub name: String,
    pub path: String,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Layout {
    pub revision: String,
    #[serde(rename = "viewBox")]
    pub view_box: String,
    pub rooms: Vec<Room>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CleanRoom {
    pub revision: String,
    pub room_id: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RoomResult {
    Accepted,
    Busy,
    Stale,
    Uncertain,
    Disabled,
}

#[async_trait]
pub trait Vacuum: Send + Sync {
    async fn rooms(&self) -> Option<Layout> {
        None
    }
    async fn clean_room(&self, _: &CleanRoom) -> RoomResult {
        RoomResult::Disabled
    }
    fn can_command(&self) -> bool {
        false
    }
    async fn status(&self) -> Option<Status>;
    async fn command(&self, action: Action) -> Outcome;
}

struct Ecovacs(std::path::PathBuf);

impl Ecovacs {
    #[cfg(unix)]
    async fn request<T: serde::de::DeserializeOwned>(
        &self,
        message: serde_json::Value,
        seconds: u64,
    ) -> Option<T> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::UnixStream;
        let path = self.0.with_file_name("ecovacs-rooms.sock");
        tokio::time::timeout(Duration::from_secs(seconds), async {
            let mut stream = UnixStream::connect(path).await.ok()?;
            stream
                .write_all(format!("{message}\n").as_bytes())
                .await
                .ok()?;
            let mut response = Vec::new();
            stream
                .take(1024 * 1024)
                .read_to_end(&mut response)
                .await
                .ok()?;
            serde_json::from_slice(&response).ok()
        })
        .await
        .ok()
        .flatten()
    }
}

#[async_trait]
impl Vacuum for Ecovacs {
    #[cfg(unix)]
    async fn rooms(&self) -> Option<Layout> {
        self.request(serde_json::json!({"op":"rooms"}), 3).await
    }

    #[cfg(unix)]
    async fn clean_room(&self, selection: &CleanRoom) -> RoomResult {
        #[derive(Deserialize)]
        struct Reply {
            result: RoomResult,
        }
        let Some(layout) = self.rooms().await else {
            return RoomResult::Disabled;
        };
        if layout.revision != selection.revision
            || !layout.rooms.iter().any(|room| room.id == selection.room_id)
        {
            return RoomResult::Stale;
        }
        let request = serde_json::json!({"op":"clean","revision":selection.revision,"room_id":selection.room_id});
        self.request::<Reply>(request, 38)
            .await
            .map_or(RoomResult::Uncertain, |r| r.result)
    }

    async fn status(&self) -> Option<Status> {
        let bytes = tokio::fs::read(&self.0).await.ok()?;
        let status: Status = serde_json::from_slice(&bytes).ok()?;
        let age = chrono::Utc::now()
            .timestamp()
            .checked_sub(status.observed_at?)?;
        if !(0..=90).contains(&age) || status.battery.is_some_and(|level| level > 100) {
            return None;
        }
        Some(status)
    }

    async fn command(&self, _: Action) -> Outcome {
        Outcome::Rejected
    }
}

struct HomeAssistant {
    http: Client,
    base: Url,
    token: String,
    entity: String,
}

pub fn configured(config: &Config) -> Option<Arc<dyn Vacuum>> {
    if let Some(path) = &config.ecovacs_status_file {
        return Some(Arc::new(Ecovacs(path.clone())));
    }
    let entity = config.ha_vacuum_entity.as_deref()?.trim();
    let id = entity.strip_prefix("vacuum.")?;
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return None;
    }
    let url = config.ha_url.as_deref()?;
    let rest = url
        .strip_prefix("wss://")
        .map(|s| format!("https://{s}"))
        .or_else(|| url.strip_prefix("ws://").map(|s| format!("http://{s}")))?;
    let base = Url::parse(rest.trim_end_matches('/').strip_suffix("/api/websocket")?).ok()?;
    if !base.username().is_empty()
        || base.password().is_some()
        || base.query().is_some()
        || base.fragment().is_some()
    {
        return None;
    }
    let http = Client::builder()
        .timeout(Duration::from_secs(6))
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()
        .ok()?;
    Some(Arc::new(HomeAssistant {
        http,
        base,
        token: config.ha_token.clone().filter(|s| !s.trim().is_empty())?,
        entity: entity.into(),
    }))
}

#[derive(Deserialize)]
struct EntityState {
    state: State,
    #[serde(default)]
    attributes: serde_json::Value,
}

#[async_trait]
impl Vacuum for HomeAssistant {
    fn can_command(&self) -> bool {
        true
    }
    async fn status(&self) -> Option<Status> {
        let url = format!(
            "{}/api/states/{}",
            self.base.as_str().trim_end_matches('/'),
            self.entity
        );
        let res = self
            .http
            .get(url)
            .bearer_auth(&self.token)
            .send()
            .await
            .ok()?;
        if !res.status().is_success() {
            return None;
        }
        let data = res.json::<EntityState>().await.ok()?;
        let battery = data.attributes["battery_level"]
            .as_u64()
            .filter(|v| *v <= 100)
            .map(|v| v as u8);
        Some(Status {
            state: data.state,
            station: None,
            observed_at: None,
            tracking: None,
            battery,
        })
    }

    async fn command(&self, action: Action) -> Outcome {
        let service = match action {
            Action::Dock => "return_to_base",
            other => other.name(),
        };
        let url = format!(
            "{}/api/services/vacuum/{service}",
            self.base.as_str().trim_end_matches('/')
        );
        match self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .json(&serde_json::json!({"entity_id": self.entity}))
            .send()
            .await
        {
            Ok(res) if res.status().is_success() => Outcome::Accepted,
            Ok(res) if matches!(res.status().as_u16(), 400 | 401 | 403 | 404 | 405 | 422) => {
                Outcome::Rejected
            }
            _ => Outcome::Uncertain,
        }
    }
}
