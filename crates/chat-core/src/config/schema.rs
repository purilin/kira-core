use serde::Deserialize;
use std::{collections::BTreeMap, net::SocketAddr, path::PathBuf};

pub const TEMPLATE: &str = include_str!("../../../../config/default.toml");

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub config_version: u32,
    pub model: Model,
    pub budget: Budget,
    pub server: Server,
    pub logging: Logging,
    pub storage: Storage,
    pub attention: Attention,
    pub turn: Turn,
    pub plugins: BTreeMap<String, toml::Table>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            config_version: 1,
            model: Model::default(),
            budget: Budget::default(),
            server: Server::default(),
            logging: Logging::default(),
            storage: Storage::default(),
            attention: Attention::default(),
            turn: Turn::default(),
            plugins: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Model {
    pub provider: String,
    pub name: String,
    pub base_url: Option<String>,
}

impl Default for Model {
    fn default() -> Self {
        Self {
            provider: "openai".into(),
            name: String::new(),
            base_url: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Server {
    pub listen: SocketAddr,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            listen: ([127, 0, 0, 1], 4710).into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Budget {
    pub total_cloud_calls_per_day: u32,
    pub proactive_cloud_calls_per_day: u32,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            total_cloud_calls_per_day: 20,
            proactive_cloud_calls_per_day: 0,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Logging {
    pub level: String,
    pub content: String,
    pub keep_daily_files: usize,
    pub directory: Option<PathBuf>,
}

impl Default for Logging {
    fn default() -> Self {
        Self {
            level: "info".into(),
            content: "metadata".into(),
            keep_daily_files: 7,
            directory: None,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Storage {
    pub path: Option<PathBuf>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Attention {
    pub policy: String,
    pub background_check_interval_secs: u64,
}

impl Default for Attention {
    fn default() -> Self {
        Self {
            policy: "attention-default".into(),
            background_check_interval_secs: 300,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Turn {
    pub max_model_calls: usize,
    pub max_tool_calls: usize,
    pub max_visible_tools: usize,
}

impl Default for Turn {
    fn default() -> Self {
        Self {
            max_model_calls: 4,
            max_tool_calls: 8,
            max_visible_tools: 6,
        }
    }
}

impl Config {
    pub fn parse(source: &str) -> Result<Self, String> {
        let config: Self = toml::from_str(source).map_err(|error| {
            let line = error.span().map_or(1, |span| {
                1 + source.as_bytes()[..span.start.min(source.len())]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count()
            });
            format!("invalid TOML configuration at line {line}")
        })?;
        if config.config_version != 1 {
            return Err("config_version: supported version is 1".into());
        }
        if config.budget.proactive_cloud_calls_per_day > config.budget.total_cloud_calls_per_day {
            return Err(
                "budget.proactive_cloud_calls_per_day: exceeds the total cloud call limit".into(),
            );
        }
        if !matches!(
            config.logging.level.as_str(),
            "trace" | "debug" | "info" | "warn" | "error" | "off"
        ) {
            return Err("logging.level: expected trace, debug, info, warn, error, or off".into());
        }
        if config.logging.content != "metadata" {
            return Err("logging.content: expected metadata".into());
        }
        if config.logging.keep_daily_files == 0 {
            return Err("logging.keep_daily_files: expected a positive file count".into());
        }
        if config.model.provider.trim().is_empty() {
            return Err("model.provider: expected a provider name".into());
        }
        if config.attention.background_check_interval_secs == 0 {
            return Err(
                "attention.background_check_interval_secs: expected a positive interval".into(),
            );
        }
        if config.turn.max_model_calls == 0
            || config.turn.max_tool_calls == 0
            || config.turn.max_visible_tools == 0
        {
            return Err("turn: model and tool limits must be positive".into());
        }
        Ok(config)
    }
}
