use crate::app::{AppResult, logging::Logging, paths::Paths};
use kira_capabilities::ai::credentials::ModelCredentials;
use chat_core::config::{Config, TEMPLATE};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use tokio::sync::watch;

pub fn digest(value: &str) -> String {
    chat_core::digest(value)
}

pub fn initialize(path: &Path) -> AppResult<()> {
    fs::create_dir_all(path.parent().ok_or("invalid configuration path")?)?;
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(mut file) => {
            let sections = ["model", "persona", "budget"];
            let defaults = TEMPLATE
                .split("\n[")
                .skip(1)
                .filter(|section| {
                    sections
                        .iter()
                        .any(|name| section.starts_with(&format!("{name}]")))
                })
                .collect::<Vec<_>>();
            writeln!(file, "config_version = 1\n# timezone = \"Asia/Shanghai\"")?;
            for section in defaults {
                writeln!(file, "\n[{section}")?;
            }
        }

        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && path.is_file() => (),
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

pub fn resolve_prompts_path(config_path: &Path, config: &Config) -> Option<PathBuf> {
    if let Some(file) = config.persona.prompts_file.as_ref() {
        return Some(if file.is_absolute() {
            file.clone()
        } else {
            config_path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join(file)
        });
    }
    std::env::var("KIRA_PROMPTS_FILE")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

pub fn apply_prompts(config_path: &Path, config: &Config) {
    let resolved = resolve_prompts_path(config_path, config);
    kira_capabilities::ai::reload_prompts(resolved.as_deref());
}

pub fn parse(path: &Path, source: &str) -> AppResult<Config> {
    Config::parse(source).map_err(|error| format!("{}: {error}", path.display()).into())
}

pub fn read(path: &Path) -> AppResult<String> {
    fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()).into())
}

// Include inode and change time so same-length edits and atomic admin saves
// are detected even when a file editor preserves the modification time.
#[cfg(unix)]
type ConfigStamp = (u64, u64, u64, i64, i64, i64, i64);

#[cfg(unix)]
fn config_stamp(path: &Path) -> Option<ConfigStamp> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::metadata(path).ok()?;
    Some((
        meta.dev(),
        meta.ino(),
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
    ))
}

pub struct ConfigWatcher {
    path: PathBuf,
    last_seen: String,
    #[cfg(unix)]
    checked: Option<ConfigStamp>,
    prompts_path: Option<PathBuf>,
    prompts_last_seen: Option<String>,
    #[cfg(unix)]
    prompts_checked: Option<ConfigStamp>,
}

impl ConfigWatcher {
    pub fn new(path: PathBuf, initial_source: String, initial_config: &Config) -> Self {
        let prompts_path = resolve_prompts_path(&path, initial_config);
        #[cfg(unix)]
        let prompts_checked = prompts_path.as_deref().and_then(config_stamp);
        let prompts_last_seen = prompts_path.as_deref().and_then(|p| fs::read_to_string(p).ok());
        Self {
            path,
            last_seen: initial_source,
            #[cfg(unix)]
            checked: None,
            prompts_path,
            prompts_last_seen,
            #[cfg(unix)]
            prompts_checked,
        }
    }

    fn poll_prompts(&mut self, config: &Config) {
        let resolved = resolve_prompts_path(&self.path, config);
        if resolved != self.prompts_path {
            self.prompts_path = resolved;
            self.prompts_last_seen = None;
            #[cfg(unix)]
            {
                self.prompts_checked = None;
            }
        }
        let Some(ref prompts_path) = self.prompts_path else {
            return;
        };
        #[cfg(unix)]
        let stamp = config_stamp(prompts_path);
        #[cfg(unix)]
        if stamp.is_some() && stamp == self.prompts_checked {
            return;
        }
        let content = match fs::read_to_string(prompts_path) {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if self.prompts_last_seen.take().is_some() {
                    #[cfg(unix)]
                    {
                        self.prompts_checked = None;
                    }
                    kira_capabilities::ai::reload_prompts(None);
                }
                return;
            }
            Err(_) => return,
        };
        #[cfg(unix)]
        {
            self.prompts_checked = stamp;
        }
        if self.prompts_last_seen.as_deref() == Some(content.as_str()) {
            return;
        }
        self.prompts_last_seen = Some(content);
        kira_capabilities::ai::reload_prompts(Some(prompts_path.as_path()));
        tracing::debug!(
            event = "prompts.reload_triggered",
            prompts_path = %prompts_path.display(),
            "prompts file changed; triggered reload"
        );
    }

    pub fn poll(
        &mut self,
        config: &mut Config,
        paths: &Paths,
        logging: &Logging,
        credentials: &ModelCredentials,
        updates: &watch::Sender<Config>,
        active_updates: &watch::Sender<(Config, String)>,
    ) -> AppResult<()> {
        let mut config_changed = false;
        #[cfg(unix)]
        let stamp = config_stamp(&self.path);
        #[cfg(unix)]
        let skip_config = stamp.is_some() && stamp == self.checked;
        #[cfg(not(unix))]
        let skip_config = false;

        if !skip_config {
            if let Ok(source) = read(&self.path) {
                #[cfg(unix)]
                {
                    self.checked = stamp;
                }
                if source != self.last_seen {
                    self.last_seen = source;
                    config_changed = true;
                }
            }
        }

        if config_changed {
            match parse(&self.path, &self.last_seen) {
                Ok(candidate) if requires_restart(config, &candidate) => {
                    tracing::warn!(
                        event = "config.pending_restart",
                        config_path = %self.path.display(),
                        model_images = config.model.images_enabled(),
                        requested_model_images = candidate.model.images_enabled(),
                        "configuration requires restart"
                    );
                }
                Ok(candidate) => {
                    logging.update_level(&candidate.logging.level)?;
                    apply_prompts(&self.path, &candidate);
                    self.prompts_path = resolve_prompts_path(&self.path, &candidate);
                    #[cfg(unix)]
                    {
                        self.prompts_checked = self.prompts_path.as_deref().and_then(config_stamp);
                    }
                    self.prompts_last_seen = self
                        .prompts_path
                        .as_deref()
                        .and_then(|p| fs::read_to_string(p).ok());
                    *config = candidate;
                    let _ = updates.send(config.clone());
                    let _ = active_updates.send((config.clone(), digest(&self.last_seen)));
                    tracing::info!(
                        event = "config.effective",
                        effective = %effective(paths, config, &self.last_seen, credentials.search().is_some())
                    );
                    tracing::info!(
                        event = "config.reloaded",
                        config_path = %self.path.display(),
                        model_images = config.model.images_enabled(),
                        "configuration reloaded"
                    );
                }
                Err(error) => {
                    tracing::warn!(event = "config.rejected", reason = %error, "configuration rejected")
                }
            }
        }

        self.poll_prompts(config);
        Ok(())
    }
}

pub fn effective(paths: &Paths, config: &Config, source: &str, search: bool) -> serde_json::Value {
    serde_json::json!({
        "config_path": paths.config,
        "config_version": config.config_version,
        "revision": &digest(source)[..12],
        "database": paths.database,
        "logs": paths.logs,
        "workspace": paths.workspace,
        "model": config.model.name,
        "provider": config.model.provider,
        "acp_thinking_level": config.model.acp_thinking_level,
        "tts": {
            "enabled": config.tts.enabled,
            "provider": config.tts.provider,
            "automatic": config.tts.automatic,
            "min_role": config.tts.min_role,
            "daily_limit": config.tts.daily_limit
        },
        "image_input": config.model.images_enabled(),
        "image_mode": format!("{:?}", config.model.image_read_mode),
        "image_generation": {
            "enabled": config.image_generation.available() && config.workspace.enabled,
            "provider": config.image_generation.provider,
            "daily_limit": config.image_generation.daily_limit,
            "min_role": config.image_generation.min_role
        },
        "custom_persona": config.persona.system_prompt != chat_core::config::DEFAULT_PERSONA,
        "max_output_tokens": config.model.max_output_tokens,
        "sampling": {
            "temperature": config.model.temperature,
            "top_p": config.model.top_p,
            "presence_penalty": config.model.presence_penalty,
            "frequency_penalty": config.model.frequency_penalty
        },
        "write_action_timeout_secs": config.server.write_action_timeout_secs,
        "history_items": config.turn.history_items,
        "history_bytes": config.turn.history_bytes,
        "cross_conversation_search": config.memory.cross_conversation_search,
        "semantic_memory_calls": config.memory.semantic_calls_per_day,
        "total_calls": config.budget.total_cloud_calls_per_day,
        "proactive_calls": config.budget.proactive_cloud_calls_per_day,
        "pace_replies": config.attention.pace_replies,
        "relationship_mode": config.social_contact.uses_relationships(),
        "timezone": config.social_contact.timezone,
        "web_search": search && config.tools.web_search_enabled,
        "web_fetch": config.tools.web_fetch_enabled,
        "parallel_conversations": config.turn.parallel_conversations,
    })
}

pub fn requires_restart(old: &Config, new: &Config) -> bool {
    old.requires_restart(new)
}
