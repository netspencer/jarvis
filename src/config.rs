use clap::{Args as ClapArgs, Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    Dev,
    Live,
}

impl Profile {
    pub fn as_str(&self) -> &'static str {
        match self {
            Profile::Dev => "dev",
            Profile::Live => "live",
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "jarvis",
    about = "Jarvis Family Computer local household service"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Start the controller (8787) and display (8788) listeners.
    Serve(Box<ServeArgs>),
    /// Local household administrative commands (pairing, devices, backups).
    Admin(AdminArgs),
}

#[derive(Clone, ClapArgs)]
pub struct ServeArgs {
    /// Controller loopback bind address.
    #[arg(long, env = "JARVIS_CONTROL_ADDR", default_value = "127.0.0.1:8787")]
    pub control_addr: SocketAddr,

    /// Display loopback bind address.
    #[arg(long, env = "JARVIS_DISPLAY_ADDR", default_value = "127.0.0.1:8788")]
    pub display_addr: SocketAddr,

    /// Directory for durable local state.
    #[arg(long, env = "JARVIS_DATA_DIR", default_value = "./data")]
    pub data_dir: PathBuf,

    /// Optional explicit SQLite database path (defaults to <data-dir>/jarvis.sqlite).
    #[arg(long, env = "JARVIS_DB_PATH")]
    pub db_path: Option<PathBuf>,

    /// Comma-separated allowed browser origins for the controller listener.
    #[arg(long, env = "JARVIS_CONTROL_ORIGIN", value_delimiter = ',')]
    pub control_origin: Vec<String>,

    /// Comma-separated allowed browser origins for the display listener.
    #[arg(long, env = "JARVIS_DISPLAY_ORIGIN", value_delimiter = ',')]
    pub display_origin: Vec<String>,

    /// Whether session cookies carry the Secure attribute. Defaults to true in live profile, false in dev.
    #[arg(long, env = "JARVIS_SECURE_COOKIES")]
    pub secure_cookies: Option<bool>,

    /// Runtime profile (`dev` or `live`).
    #[arg(long, env = "JARVIS_PROFILE", value_enum, default_value_t = Profile::Dev)]
    pub profile: Profile,

    /// Household IANA timezone (e.g., America/Los_Angeles).
    #[arg(long, env = "JARVIS_TIMEZONE", default_value = "America/Los_Angeles")]
    pub timezone: String,

    /// Optional path to write bound listener addresses as JSON after bind.
    #[arg(long, env = "JARVIS_PORT_FILE")]
    pub port_file: Option<PathBuf>,

    /// Seed sample grocery items in dev profile if the list is empty.
    #[arg(long, default_value_t = false)]
    pub seed_sample: bool,

    /// Optional Home Assistant WebSocket URL (e.g. ws://homeassistant.local:8123/api/websocket).
    #[arg(long, env = "HA_URL")]
    pub ha_url: Option<String>,

    /// Optional Home Assistant long-lived access token (kept strictly on Mac, never logged).
    #[arg(long, env = "HA_TOKEN")]
    pub ha_token: Option<String>,

    /// Read-only local Ecovacs status, preferred over the Home Assistant vacuum.
    #[arg(long, env = "JARVIS_ECOVACS_STATUS_FILE")]
    pub ecovacs_status_file: Option<PathBuf>,

    /// Optional allowlisted vacuum, independent of lighting.
    #[arg(long, env = "HA_VACUUM_ENTITY")]
    pub ha_vacuum_entity: Option<String>,

    /// Optional allowlisted Home Assistant lighting scene entity ID (e.g. scene.dinner).
    #[arg(long, env = "HA_SCENE_ENTITY")]
    pub ha_scene_entity: Option<String>,

    /// Optional Home Assistant friendly scene name (for status reporting & U7).
    #[arg(long, env = "HA_SCENE_NAME")]
    pub ha_scene_name: Option<String>,

    /// Optional Anthropic model ID for live profile.
    #[arg(
        long,
        env = "JARVIS_ANTHROPIC_MODEL",
        default_value = "claude-sonnet-4-5"
    )]
    pub anthropic_model: String,

    /// Optional ElevenLabs voice ID for live TTS.
    #[arg(long, env = "ELEVENLABS_VOICE_ID")]
    pub elevenlabs_voice_id: Option<String>,
}

impl std::fmt::Debug for ServeArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServeArgs")
            .field("control_addr", &self.control_addr)
            .field("display_addr", &self.display_addr)
            .field("data_dir", &self.data_dir)
            .field("db_path", &self.db_path)
            .field("control_origin", &self.control_origin)
            .field("display_origin", &self.display_origin)
            .field("secure_cookies", &self.secure_cookies)
            .field("profile", &self.profile)
            .field("timezone", &self.timezone)
            .field("port_file", &self.port_file)
            .field("seed_sample", &self.seed_sample)
            .field("ha_url", &self.ha_url)
            .field("ha_token", &self.ha_token.as_ref().map(|_| "<redacted>"))
            .field("ha_scene_entity", &self.ha_scene_entity)
            .field("ha_scene_name", &self.ha_scene_name)
            .field("anthropic_model", &self.anthropic_model)
            .field("elevenlabs_voice_id", &self.elevenlabs_voice_id)
            .finish()
    }
}

#[derive(Debug, Clone, ClapArgs)]
pub struct AdminArgs {
    #[command(subcommand)]
    pub action: AdminAction,
}

#[derive(Debug, Clone, Subcommand)]
pub enum AdminAction {
    /// Generate a short-lived single-use controller pairing code.
    PairCode {
        #[arg(long)]
        device_name: String,
        #[arg(long, default_value_t = 300)]
        ttl_seconds: i64,
        #[arg(long, env = "JARVIS_DATA_DIR", default_value = "./data")]
        data_dir: PathBuf,
        #[arg(long, env = "JARVIS_DB_PATH")]
        db_path: Option<PathBuf>,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Generate a short-lived single-use display pairing code.
    DisplayCode {
        #[arg(long)]
        device_name: String,
        #[arg(long, default_value_t = 300)]
        ttl_seconds: i64,
        #[arg(long, env = "JARVIS_DATA_DIR", default_value = "./data")]
        data_dir: PathBuf,
        #[arg(long, env = "JARVIS_DB_PATH")]
        db_path: Option<PathBuf>,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// List all paired and revoked devices.
    ListDevices {
        #[arg(long, env = "JARVIS_DATA_DIR", default_value = "./data")]
        data_dir: PathBuf,
        #[arg(long, env = "JARVIS_DB_PATH")]
        db_path: Option<PathBuf>,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Revoke an existing device immediately.
    RevokeDevice {
        #[arg(long)]
        id: String,
        #[arg(long, env = "JARVIS_DATA_DIR", default_value = "./data")]
        data_dir: PathBuf,
        #[arg(long, env = "JARVIS_DB_PATH")]
        db_path: Option<PathBuf>,
    },
    /// Create an online SQLite backup at `--dest`.
    Backup {
        #[arg(long)]
        dest: PathBuf,
        #[arg(long, env = "JARVIS_DATA_DIR", default_value = "./data")]
        data_dir: PathBuf,
        #[arg(long, env = "JARVIS_DB_PATH")]
        db_path: Option<PathBuf>,
    },
    /// Restore a SQLite backup from `--src` and invalidate all restored sessions and pairing codes.
    Restore {
        #[arg(long)]
        src: PathBuf,
        #[arg(long, env = "JARVIS_DATA_DIR", default_value = "./data")]
        data_dir: PathBuf,
        #[arg(long, env = "JARVIS_DB_PATH")]
        db_path: Option<PathBuf>,
        /// Always invalidates restored sessions and pairing codes (kept for CLI ergonomics).
        #[arg(long, default_value_t = true)]
        invalidate_sessions: bool,
    },
    /// Invalidate all active device sessions and unused pairing codes.
    InvalidateSessions {
        #[arg(long, env = "JARVIS_DATA_DIR", default_value = "./data")]
        data_dir: PathBuf,
        #[arg(long, env = "JARVIS_DB_PATH")]
        db_path: Option<PathBuf>,
    },
}

/// Runtime service configuration derived from CLI args / tests.
#[derive(Clone)]
pub struct Config {
    pub control_addr: SocketAddr,
    pub display_addr: SocketAddr,
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    pub control_origins: Vec<String>,
    pub display_origins: Vec<String>,
    pub secure_cookies: bool,
    pub profile: Profile,
    pub timezone: String,
    pub port_file: Option<PathBuf>,
    pub seed_sample: bool,
    pub display_ack_timeout_ms: u64,
    pub agent_deadline_ms: u64,
    pub cloud_voice_enabled: bool,
    pub ha_url: Option<String>,
    pub ha_token: Option<String>,
    pub ha_scene_entity: Option<String>,
    pub ha_vacuum_entity: Option<String>,
    pub ecovacs_status_file: Option<PathBuf>,
    pub home_scene_name: Option<String>,
    pub anthropic_api_key: Option<String>,
    pub anthropic_model: String,
    pub elevenlabs_api_key: Option<String>,
    pub elevenlabs_voice_id: Option<String>,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("control_addr", &self.control_addr)
            .field("display_addr", &self.display_addr)
            .field("data_dir", &self.data_dir)
            .field("db_path", &self.db_path)
            .field("control_origins", &self.control_origins)
            .field("display_origins", &self.display_origins)
            .field("secure_cookies", &self.secure_cookies)
            .field("profile", &self.profile)
            .field("timezone", &self.timezone)
            .field("port_file", &self.port_file)
            .field("seed_sample", &self.seed_sample)
            .field("display_ack_timeout_ms", &self.display_ack_timeout_ms)
            .field("agent_deadline_ms", &self.agent_deadline_ms)
            .field("cloud_voice_enabled", &self.cloud_voice_enabled)
            .field("ha_url", &self.ha_url)
            .field("ha_token", &self.ha_token.as_ref().map(|_| "[REDACTED]"))
            .field("ha_scene_entity", &self.ha_scene_entity)
            .field("home_scene_name", &self.home_scene_name)
            .field(
                "anthropic_api_key",
                &self.anthropic_api_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("anthropic_model", &self.anthropic_model)
            .field(
                "elevenlabs_api_key",
                &self.elevenlabs_api_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("elevenlabs_voice_id", &self.elevenlabs_voice_id)
            .finish()
    }
}

impl Config {
    pub fn from_serve_args(args: ServeArgs) -> Self {
        let db_path = resolve_db_path(&args.data_dir, args.db_path.as_ref());
        let secure_cookies = args
            .secure_cookies
            .unwrap_or(matches!(args.profile, Profile::Live));
        let elevenlabs_api_key = std::env::var("ELEVENLABS_API_KEY")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        let anthropic_api_key = std::env::var("ANTHROPIC_API_KEY")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        let cloud_voice_enabled =
            matches!(args.profile, Profile::Live) && elevenlabs_api_key.is_some();
        let control_origins = args
            .control_origin
            .into_iter()
            .map(|s| normalize_origin(&s))
            .filter(|s| !s.is_empty())
            .collect();
        let display_origins = args
            .display_origin
            .into_iter()
            .map(|s| normalize_origin(&s))
            .filter(|s| !s.is_empty())
            .collect();

        let ha_url = args
            .ha_url
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let ha_token = args
            .ha_token
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let ha_scene_entity = args
            .ha_scene_entity
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let raw_scene_name = args
            .ha_scene_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        // Only advertise a home scene name when HA is actually configured.
        let home_scene_name = if ha_url.is_some() && ha_token.is_some() && ha_scene_entity.is_some()
        {
            raw_scene_name.or_else(|| ha_scene_entity.clone())
        } else {
            None
        };

        Self {
            control_addr: args.control_addr,
            display_addr: args.display_addr,
            data_dir: args.data_dir,
            db_path,
            control_origins,
            display_origins,
            secure_cookies,
            profile: args.profile,
            timezone: args.timezone,
            port_file: args.port_file,
            seed_sample: args.seed_sample,
            display_ack_timeout_ms: 3000,
            agent_deadline_ms: 15_000,
            cloud_voice_enabled,
            ha_url,
            ha_token,
            ha_scene_entity,
            ecovacs_status_file: args.ecovacs_status_file,
            ha_vacuum_entity: args.ha_vacuum_entity,
            home_scene_name,
            anthropic_api_key,
            anthropic_model: args.anthropic_model,
            elevenlabs_api_key,
            elevenlabs_voice_id: args
                .elevenlabs_voice_id
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        }
    }

    pub fn for_tests(db_path: PathBuf) -> Self {
        let data_dir = db_path
            .parent()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        Self {
            control_addr: "127.0.0.1:0".parse().expect("valid loopback addr"),
            display_addr: "127.0.0.1:0".parse().expect("valid loopback addr"),
            data_dir,
            db_path,
            control_origins: Vec::new(),
            display_origins: Vec::new(),
            secure_cookies: false,
            profile: Profile::Dev,
            timezone: "America/Los_Angeles".to_string(),
            port_file: None,
            seed_sample: false,
            display_ack_timeout_ms: 3000,
            agent_deadline_ms: 15_000,
            cloud_voice_enabled: false,
            ha_url: None,
            ha_token: None,
            ha_scene_entity: None,
            ecovacs_status_file: None,
            ha_vacuum_entity: None,
            home_scene_name: None,
            anthropic_api_key: None,
            anthropic_model: "claude-sonnet-4-5".to_string(),
            elevenlabs_api_key: None,
            elevenlabs_voice_id: None,
        }
    }

    /// Build the authoritative allowed Origin set for a listener given its actual bound address.
    pub fn build_allowed_origins(configured: &[String], bound_addr: SocketAddr) -> HashSet<String> {
        let mut set = HashSet::new();
        if configured.is_empty() {
            set.insert(format!("http://{bound_addr}"));
            if bound_addr.ip().is_loopback() {
                set.insert(format!("http://localhost:{}", bound_addr.port()));
            }
        } else {
            for origin in configured {
                let norm = normalize_origin(origin);
                if !norm.is_empty() {
                    set.insert(norm);
                }
            }
        }
        set
    }
}

pub fn resolve_db_path(data_dir: &std::path::Path, explicit: Option<&PathBuf>) -> PathBuf {
    match explicit {
        Some(path) => path.clone(),
        None => data_dir.join("jarvis.sqlite"),
    }
}

pub fn normalize_origin(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_ascii_lowercase()
}
