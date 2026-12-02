use std::path::{Path, PathBuf};

pub struct Paths {
    pub config: PathBuf,
    pub database: PathBuf,
    pub logs: PathBuf,
    pub workspace: PathBuf,
    pub explicit: bool,
}

fn absolute(path: PathBuf, base: &Path) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        base.join(path)
    }
}

impl Paths {
    pub fn resolve(command_line: Option<PathBuf>) -> Result<Self, Box<dyn std::error::Error>> {
        let cwd = std::env::current_dir()?;
        let explicit_path =
            command_line.or_else(|| std::env::var_os("CHATD_CONFIG").map(PathBuf::from));
        let explicit = explicit_path.is_some();
        let config = match explicit_path {
            Some(path) => absolute(path, &cwd),
            None => dirs::config_dir()
                .ok_or("could not resolve the user configuration directory")?
                .join("chatd/config.toml"),
        };
        let data = dirs::data_local_dir()
            .ok_or("could not resolve the user data directory")?
            .join("chatd");
        let logs = if cfg!(target_os = "macos") {
            dirs::home_dir()
                .ok_or("could not resolve the user home directory")?
                .join("Library/Logs/chatd")
        } else {
            dirs::state_dir()
                .map_or_else(|| data.clone(), |dir| dir.join("chatd"))
                .join("logs")
        };
        Ok(Self {
            config,
            database: data.join("core.sqlite3"),
            workspace: data.join("workspace"),
            logs,
            explicit,
        })
    }

    pub fn apply_config(&mut self, config: &chat_core::config::Config) {
        let base = self.config.parent().expect("absolute config path");
        if let Some(path) = &config.storage.path {
            self.database = absolute(path.clone(), base);
        }
        if let Some(path) = &config.workspace.directory {
            self.workspace = absolute(path.clone(), base);
        }
        if let Some(path) = &config.logging.directory {
            self.logs = absolute(path.clone(), base);
        }
    }
}
