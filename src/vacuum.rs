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

#[async_trait]
pub trait Vacuum: Send + Sync {
    async fn status(&self) -> Option<Status>;
    async fn command(&self, action: Action) -> Outcome;
}

struct HomeAssistant {
    http: Client,
    base: Url,
    token: String,
    entity: String,
}

pub fn configured(config: &Config) -> Option<Arc<dyn Vacuum>> {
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
