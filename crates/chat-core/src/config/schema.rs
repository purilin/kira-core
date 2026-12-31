use serde::Deserialize;
use std::{collections::BTreeMap, net::SocketAddr, path::PathBuf};

pub const DEFAULT_PERSONA: &str = include_str!("../../../../config/persona.txt");
pub const TEMPLATE: &str = include_str!("../../../../config/default.toml");

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub config_version: u32,
    pub timezone: Option<String>,
    pub model: Model,
    pub tts: super::Tts,
    pub image_generation: super::ImageGeneration,
    pub persona: Persona,
    pub budget: Budget,
    pub memory: Memory,
    pub permissions: crate::permissions::Permissions,
    pub server: Server,
    pub admin: super::Admin,
    pub logging: Logging,
    pub storage: Storage,
    pub workspace: Workspace,
    pub tools: Tools,
    pub social_contact: super::SocialContact,
    pub attention: Attention,
    pub turn: Turn,
    pub plugins: BTreeMap<String, toml::Table>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            config_version: 1,
            timezone: None,
            model: Model::default(),
            tts: Default::default(),
            image_generation: Default::default(),
            persona: Persona::default(),
            budget: Budget::default(),
            memory: Memory::default(),
            permissions: Default::default(),
            server: Server::default(),
            admin: Default::default(),
            logging: Logging::default(),
            storage: Storage::default(),
            workspace: Workspace::default(),
            tools: Default::default(),
            social_contact: Default::default(),
            attention: Attention::default(),
            turn: Turn::default(),
            plugins: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Tools {
    pub web_search_enabled: bool,
    pub web_fetch_enabled: bool,
    pub web_browse: bool,
    pub web_download_max_mb: u64,
    pub web_download_ttl_hours: u64,
    pub web_download_allowed_extensions: Vec<String>,
    pub transcription_enabled: bool,
    pub transcription_url: String,
    pub transcription_model: String,
    pub transcription_daily_limit: u32,
    pub mcp_url: String,
    pub mcp_tools: Vec<String>,
    pub mcp_require_readonly_hint: bool,
    pub background_tasks: bool,
    pub background_min_role: crate::permissions::Role,
    pub web_fetch_min_role: crate::permissions::Role,
    pub workspace_min_role: crate::permissions::Role,
    /// Deprecated: terminal module removed; kept for backward-compatible TOML parsing.
    pub workspace_commands: bool,
    /// Deprecated: terminal organize mode removed; kept for backward-compatible TOML parsing.
    pub workspace_organize: bool,
    pub workspace_overwrite: bool,
    /// Deprecated: terminal organize role removed; kept for backward-compatible TOML parsing.
    pub organize_min_role: crate::permissions::Role,
    /// Deprecated: terminal command role removed; kept for backward-compatible TOML parsing.
    pub command_min_role: crate::permissions::Role,
}

impl Default for Tools {
    fn default() -> Self {
        use crate::permissions::Role;
        Self {
            web_search_enabled: true,
            web_fetch_enabled: false,
            web_browse: true,
            web_download_max_mb: 1024,
            web_download_ttl_hours: 72,
            web_download_allowed_extensions: [
                "png", "jpg", "jpeg", "webp", "gif", "bmp", "svg", "ico", "avif", "heic",
                "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "rtf",
                "epub", "mobi", "azw3",
                "txt", "md", "markdown", "csv", "tsv", "json", "jsonl", "yaml", "yml", "toml",
                "xml", "html", "css", "log", "srt", "vtt", "ass", "lrc",
                "mp3", "wav", "flac", "ogg", "opus", "m4a", "aac", "mp4", "webm", "mkv", "mov",
                "zip", "tar", "gz", "tgz", "bz2", "xz", "7z", "rar",
                "ttf", "otf", "woff", "woff2", "psd", "fig",
                "zst", "tif", "tiff", "heif", "jxl", "glb", "gltf", "obj", "stl",
                "tex", "bib", "parquet", "ipynb", "ics", "vcf", "ndjson", "geojson",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            transcription_enabled: false,
            transcription_url: "https://api.openai.com/v1/audio/transcriptions".into(),
            transcription_model: "whisper-1".into(),
            transcription_daily_limit: 10,
            mcp_url: String::new(),
            mcp_tools: Vec::new(),
            mcp_require_readonly_hint: true,
            background_tasks: false,
            background_min_role: Role::User,
            web_fetch_min_role: Role::User,
            workspace_min_role: Role::Guest,
            workspace_commands: false,
            workspace_organize: false,
            workspace_overwrite: false,
            organize_min_role: Role::Admin,
            command_min_role: Role::Admin,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Persona {
    pub system_prompt: String,
    /// Optional external prompt override file (.toml or .json), relative to config file dir.
    pub prompts_file: Option<PathBuf>,
}

impl Default for Persona {
    fn default() -> Self {
        Self {
            system_prompt: DEFAULT_PERSONA.to_owned(),
            prompts_file: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Model {
    pub provider: String,
    pub name: String,
    pub base_url: Option<String>,
    pub acp_reuse_process: bool,
    pub acp_thinking_level: Option<String>,
    pub input_modalities: Vec<String>,
    pub image_read_mode: ImageReadMode,
    pub max_output_tokens: u64,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub presence_penalty: Option<f64>,
    pub frequency_penalty: Option<f64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageReadMode {
    #[default]
    OnDemand,
    Inline,
}

impl Model {
    pub fn images_enabled(&self) -> bool {
        self.input_modalities.iter().any(|kind| kind == "image")
    }
}

impl Default for Model {
    fn default() -> Self {
        Self {
            provider: "openai".into(),
            name: String::new(),
            base_url: None,
            acp_reuse_process: false,
            acp_thinking_level: None,
            input_modalities: vec!["text".into()],
            image_read_mode: ImageReadMode::default(),
            max_output_tokens: 1024,
            temperature: None,
            top_p: None,
            presence_penalty: None,
            frequency_penalty: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Server {
    pub listen: SocketAddr,
    pub write_action_timeout_secs: u64,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            listen: ([127, 0, 0, 1], 4710).into(),
            write_action_timeout_secs: 5,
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

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Workspace {
    pub enabled: bool,
    pub directory: Option<PathBuf>,
}

impl Default for Workspace {
    fn default() -> Self {
        Self {
            enabled: true,
            directory: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Attention {
    pub policy: String,
    pub background_check_interval_secs: u64,
    pub direct_quiet_ms: u32,
    pub pace_replies: bool,
    pub continuation_enabled: bool,
    pub wait_minutes: u32,
    pub max_checks: u32,
    pub group_quiet_ms: u32,
    pub group_observation_calls_per_day: u32,
    pub group_sleep_minutes: u32,
    pub wake_keywords: Vec<String>,
    pub max_batch_wait_ms: u32,
    pub legacy_message_delivery: LegacyDelivery,
}

impl Default for Attention {
    fn default() -> Self {
        Self {
            policy: "attention-default".into(),
            background_check_interval_secs: 300,
            direct_quiet_ms: 1500,
            pace_replies: true,
            continuation_enabled: true,
            wait_minutes: 5,
            max_checks: 3,
            group_quiet_ms: 3000,
            group_observation_calls_per_day: 20,
            group_sleep_minutes: 15,
            wake_keywords: Vec::new(),
            max_batch_wait_ms: 6000,
            legacy_message_delivery: LegacyDelivery::AsHint,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LegacyDelivery {
    AsHint,
    Conversational,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Turn {
    pub parallel_conversations: usize,
    pub max_model_calls: usize,
    pub max_tool_calls: usize,
    pub max_visible_tools: usize,
    pub history_items: u32,
    pub history_bytes: usize,
}

pub const MAX_PARALLEL_CONVERSATIONS: usize = 4;

impl Default for Turn {
    fn default() -> Self {
        Self {
            parallel_conversations: 2,
            max_model_calls: 6,
            max_tool_calls: 8,
            max_visible_tools: 16,
            history_items: 8,
            history_bytes: 16 * 1024,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Memory {
    pub cross_conversation_search: bool,
    pub semantic_calls_per_day: u32,
}

#[test]
fn loopback_services_and_namespaced_models() {
    let local = r#"[tools]
transcription_url="http://localhost:8000"
mcp_url="http://localhost:8080/mcp"
transcription_model="openai/whisper-large-v3"
[tts]
model="fish/s1"
"#;
    assert!(Config::parse(local).is_ok());
    for bad in [
        local.replace("localhost", "localhost.example"),
        local.replace("fish/s1", "../s1"),
        local.replace("openai/", "openai//"),
    ] {
        assert!(Config::parse(&bad).is_err());
    }
}

impl Config {
    pub fn parse(source: &str) -> Result<Self, String> {
        let mut config: Self = toml::from_str(source).map_err(|error| {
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
        // A legacy drawing override used to be an extra floor, not an
        // allowlist entry. Fold it into one threshold without widening access.
        let policy = &mut config.permissions.internal;
        if policy.mode == crate::permissions::Mode::Roles
            && let Some(old) = policy.min_role.remove(crate::catalog::IMAGE_GENERATE)
        {
            config.image_generation.min_role = config.image_generation.min_role.max(old);
        }
        config.tts.validate()?;
        config.image_generation.validate()?;
        let tools = &config.tools;
        for (name, endpoint) in [
            ("transcription_url", &tools.transcription_url),
            ("mcp_url", &tools.mcp_url),
        ] {
            if name == "mcp_url" && endpoint.is_empty() {
                continue;
            }
            if endpoint.len() > 1024 || !super::valid_api_base_url(endpoint, false) {
                return Err(format!(
                    "tools.{name}: use HTTPS or loopback HTTP without credentials, query or fragment"
                ));
            }
        }
        let valid = |name: &str| {
            !name.is_empty()
                && name.len() <= 128
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        };
        if tools.mcp_tools.len() > 32 || tools.mcp_tools.iter().any(|n| !valid(n)) {
            return Err("tools.mcp_tools: up to 32 tool names (letters, digits, period, underscore, hyphen)".into());
        }
        if tools.web_download_max_mb == 0 || tools.web_download_max_mb > 10240 {
            return Err("tools.web_download_max_mb: expected 1..=10240 MiB".into());
        }
        if tools.web_download_ttl_hours == 0 || tools.web_download_ttl_hours > 8760 {
            return Err("tools.web_download_ttl_hours: expected 1..=8760 hours".into());
        }
        if tools.web_download_allowed_extensions.len() > 128
            || tools.web_download_allowed_extensions.iter().any(|ext| {
                ext.is_empty()
                    || ext.len() > 16
                    || !ext.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            })
        {
            return Err(
                "tools.web_download_allowed_extensions: up to 128 lowercase alphanumeric extensions without dots"
                    .into(),
            );
        }
        if tools.transcription_model.len() > 128
            || !tools
                .transcription_model
                .split('/')
                .all(|part| valid(part) && !matches!(part, "." | ".."))
            || tools.transcription_daily_limit > 10000
        {
            return Err(
                "tools.transcription_model or tools.transcription_daily_limit is invalid".into(),
            );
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
        if config.persona.system_prompt.trim().is_empty() {
            return Err("persona.system_prompt: expected a nonempty prompt".into());
        }
        match config.model.provider.as_str() {
            "openai" => {}
            "google_acp" => {
                if !valid_google_model_id(&config.model.name) {
                    return Err("model.name: invalid Google ACP model identifier".into());
                }
            }
            _ => return Err("model.provider: expected openai or google_acp".into()),
        }
        if config
            .model
            .base_url
            .as_deref()
            .is_some_and(|url| !super::valid_api_base_url(url, true))
        {
            return Err(
                "model.base_url: expected an HTTP(S) API base URL without credentials, query or fragment"
                    .into(),
            );
        }
        if config
            .model
            .acp_thinking_level
            .as_deref()
            .is_some_and(|level| !valid_acp_thinking_level(level))
        {
            return Err(
                "model.acp_thinking_level: expected an ACP option value of 1 to 128 bytes".into(),
            );
        }
        if !(1..=65536).contains(&config.model.max_output_tokens) {
            return Err("model.max_output_tokens: expected 1..=65536".into());
        }
        for (name, setting, min, max) in [
            ("temperature", config.model.temperature, 0.0, 2.0),
            ("top_p", config.model.top_p, 0.0, 1.0),
            ("presence_penalty", config.model.presence_penalty, -2.0, 2.0),
            (
                "frequency_penalty",
                config.model.frequency_penalty,
                -2.0,
                2.0,
            ),
        ] {
            if setting.is_some_and(|value| !(min..=max).contains(&value)) {
                return Err(format!(
                    "model.{name}: expected a finite value in {min}..={max}"
                ));
            }
        }
        if !(1..=120).contains(&config.server.write_action_timeout_secs) {
            return Err("server.write_action_timeout_secs: expected 1..=120".into());
        }
        let valid_modalities = match config.model.input_modalities.as_slice() {
            [text] => text == "text",
            [first, second] => {
                (first == "text" && second == "image") || (first == "image" && second == "text")
            }
            _ => false,
        };
        if !valid_modalities {
            return Err("model.input_modalities: expected text and optionally image".into());
        }
        if config.attention.policy != "attention-default" {
            return Err("attention.policy: expected attention-default".into());
        }
        if config.attention.background_check_interval_secs == 0 {
            return Err(
                "attention.background_check_interval_secs: expected a positive interval".into(),
            );
        }
        if config.attention.wake_keywords.len() > 64
            || config.attention.wake_keywords.iter().any(|word| {
                word.trim().is_empty() || word.len() > 128 || word.contains(['\n', '\r'])
            })
        {
            return Err("attention.wake_keywords: expected at most 64 non-empty keywords of up to 128 bytes on a single line each".into());
        }
        if !(1..=60).contains(&config.attention.wait_minutes)
            || !(1..=10).contains(&config.attention.max_checks)
        {
            return Err("attention: wait_minutes must be 1..=60, max_checks 1..=10".into());
        }
        if config.attention.max_batch_wait_ms == 0
            || config.attention.direct_quiet_ms > config.attention.max_batch_wait_ms
            || config.attention.group_quiet_ms > config.attention.max_batch_wait_ms
        {
            return Err(
                "attention: quiet windows must be within a positive max_batch_wait_ms".into(),
            );
        }
        if !(1..=MAX_PARALLEL_CONVERSATIONS).contains(&config.turn.parallel_conversations) {
            return Err("turn.parallel_conversations: expected 1..=4".into());
        }
        if config.turn.max_model_calls == 0
            || config.turn.max_tool_calls == 0
            || config.turn.max_visible_tools == 0
        {
            return Err("turn: model and tool limits must be positive".into());
        }
        if let Some(zone) = &config.timezone {
            config.social_contact.timezone.clone_from(zone);
        }
        config.social_contact.validate()?;
        config.admin.validate()?;
        if config.memory.semantic_calls_per_day > config.budget.total_cloud_calls_per_day {
            return Err("memory.semantic_calls_per_day: exceeds total cloud call limit".into());
        }
        if !(1..=64).contains(&config.turn.history_items)
            || !(1024..=65536).contains(&config.turn.history_bytes)
        {
            return Err("turn: history_items must be 1..=64 and history_bytes 1024..=65536".into());
        }
        Ok(config)
    }
}

pub fn valid_acp_thinking_level(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.trim() == value
        && !value.contains(char::is_control)
}

/// Allows CLI model slugs while keeping configuration safe to pass as one argument.
pub fn valid_google_model_id(name: &str) -> bool {
    name.is_empty()
        || (name.len() <= 128
            && name.as_bytes()[0].is_ascii_alphanumeric()
            && name.bytes().all(|c| {
                c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b':' | b'/')
            }))
}

impl Config {
    pub fn requires_restart(&self, new: &Config) -> bool {
        self.admin != new.admin
            || self.plugins != new.plugins
            || self.server.listen != new.server.listen
            || self.storage.path != new.storage.path
            || self.workspace != new.workspace
            || self.logging.directory != new.logging.directory
            || self.logging.keep_daily_files != new.logging.keep_daily_files
    }
}

#[cfg(test)]
mod tests {
    use super::Config;

    #[test]
    fn deprecated_terminal_roles_and_mcp_readonly_toggle_parse() {
        let cfg = Config::parse(
            "[tools]\norganize_min_role = 'guest'\ncommand_min_role = 'guest'\nmcp_require_readonly_hint = false\n",
        )
        .unwrap();
        assert!(!cfg.tools.mcp_require_readonly_hint);
        assert!(Config::default().tools.mcp_require_readonly_hint);
    }

    #[test]
    fn accepts_explicit_image_input() {
        Config::parse("[model]\ninput_modalities = ['text', 'image']").unwrap();
    }

    #[test]
    fn rejects_unsupported_or_ambiguous_input_modalities() {
        for modalities in ["[]", "['image']", "['text', 'audio']", "['text', 'text']"] {
            let config = format!("[model]\ninput_modalities = {modalities}");
            let error = Config::parse(&config).unwrap_err();
            assert!(error.starts_with("model.input_modalities:"), "{error}");
        }
    }
}
