mod gateway;
mod logging;
mod paths;
mod platforms;
mod plugins;
mod tool_runtime;
mod worker;
mod workspace;

use chat_core::config::{Config, TEMPLATE};
use paths::Paths;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    time::Duration,
};

type AppResult<T> = Result<T, Box<dyn std::error::Error>>;

fn digest(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}

fn initialize(path: &Path) -> AppResult<()> {
    fs::create_dir_all(path.parent().ok_or("invalid configuration path")?)?;
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(mut file) => file.write_all(TEMPLATE.as_bytes())?,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && path.is_file() => (),
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn parse(path: &Path, source: &str) -> AppResult<Config> {
    Config::parse(source).map_err(|error| format!("{}: {error}", path.display()).into())
}

fn read(path: &Path) -> AppResult<String> {
    fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()).into())
}

async fn run() -> AppResult<()> {
    let mut args = std::env::args_os().skip(1).peekable();
    let override_path = if args.peek().is_some_and(|arg| arg == "--config") {
        args.next();
        Some(PathBuf::from(
            args.next().ok_or("--config requires a path")?,
        ))
    } else {
        None
    };
    let args: Vec<_> = args.collect();
    let command: Vec<_> = args.iter().map(|arg| arg.to_str().unwrap_or("")).collect();
    let mut paths = Paths::resolve(override_path)?;
    match command.as_slice() {
        ["config", "path"] => {
            if paths.config.exists() {
                paths.apply_config(&parse(&paths.config, &read(&paths.config)?)?);
            }
            println!(
                "config={}\ndatabase={}\nlogs={}\nworkspace={}",
                paths.config.display(),
                paths.database.display(),
                paths.logs.display(),
                paths.workspace.display()
            );
        }
        ["config", "init"] => {
            initialize(&paths.config)?;
            println!("{}", paths.config.display());
        }
        ["config", "example"] => print!("{TEMPLATE}"),
        ["config", "check"] => {
            parse(&paths.config, &read(&paths.config)?)?;
            println!("configuration is valid");
        }
        ["clients", "issue", label] => {
            let inbox = open_inbox(&mut paths).await?;
            let id = uuid::Uuid::new_v4().to_string();
            let token = format!(
                "{}{}",
                uuid::Uuid::new_v4().simple(),
                uuid::Uuid::new_v4().simple()
            );
            inbox.issue(&id, label, &digest(&token)).await?;
            println!("{token}");
        }
        [
            "clients",
            operation @ ("grant" | "ungrant"),
            from,
            from_account,
            from_room,
            to,
            to_account,
            to_room,
            tool,
        ] => {
            use chat_core::catalog::Scope;
            let inbox = open_inbox(&mut paths).await?;
            let origin = Scope {
                client_id: inbox
                    .client_id(from)
                    .await?
                    .ok_or("unknown source client label")?,
                account: (*from_account).into(),
                conversation: (*from_room).into(),
            };
            let target = Scope {
                client_id: inbox
                    .client_id(to)
                    .await?
                    .ok_or("unknown target client label")?,
                account: (*to_account).into(),
                conversation: (*to_room).into(),
            };
            inbox
                .set_tool_grant(&origin, &target, tool, *operation == "grant")
                .await?;
        }
        ["clients", "revoke", label] => {
            let inbox = open_inbox(&mut paths).await?;
            if !inbox.revoke(label).await? {
                return Err("unknown client label".into());
            }
        }
        [] | ["serve"] => serve(paths).await?,
        ["--help"] | ["-h"] => println!(
            "usage: chatd [--config PATH] [serve | config path | config init | config example | config check | clients issue LABEL | clients revoke LABEL | clients grant|ungrant FROM ACCOUNT ROOM TO ACCOUNT ROOM TOOL]"
        ),
        _ => return Err("unknown command; use chatd --help".into()),
    }
    Ok(())
}

async fn open_inbox(paths: &mut Paths) -> AppResult<chat_core::inbox::Inbox> {
    if !paths.explicit && !paths.config.exists() {
        initialize(&paths.config)?;
    }
    let config = parse(&paths.config, &read(&paths.config)?)?;
    paths.apply_config(&config);
    connect_inbox(paths).await
}

async fn connect_inbox(paths: &Paths) -> AppResult<chat_core::inbox::Inbox> {
    fs::create_dir_all(paths.database.parent().ok_or("invalid database path")?)?;
    Ok(chat_core::inbox::Inbox::open(&paths.database).await?)
}

async fn serve(mut paths: Paths) -> AppResult<()> {
    if !paths.explicit && !paths.config.exists() {
        initialize(&paths.config)?;
    }
    let mut last_seen = read(&paths.config)?;
    let mut config = parse(&paths.config, &last_seen)?;
    paths.apply_config(&config);
    let inbox = connect_inbox(&paths).await?;
    inbox.recover_actions().await?;
    let workspace = config
        .workspace
        .enabled
        .then(|| workspace::Workspace::open(&paths.workspace))
        .transpose()?
        .map(Arc::new);
    let logging = logging::Logging::start(&paths.logs, &config.logging)?;
    let listener = tokio::net::TcpListener::bind(config.server.listen).await?;
    println!("listening={}", listener.local_addr()?);
    tracing::info!(
        event = "host.started",
        config_path = %paths.config.display(),
        model_images = config.model.images_enabled(),
        "chatd started"
    );
    let (updates, settings) = tokio::sync::watch::channel(config.clone());
    let platforms = platforms::PlatformSessions::default();
    let plugins = Arc::new(plugins::registry(&config)?);
    let tools = tool_runtime::ToolRuntime::new(
        inbox.clone(),
        platforms.clone(),
        plugins.clone(),
        workspace,
        settings.clone(),
    );
    let router = gateway::router(inbox.clone(), platforms, plugins);
    let worker = worker::run(inbox, tools, settings);
    tokio::pin!(worker);
    let server = async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async {
                let _ = tokio::signal::ctrl_c().await;
            })
            .await
    };
    tokio::pin!(server);
    let mut timer = tokio::time::interval(Duration::from_millis(500));
    loop {
        tokio::select! {
            result = &mut server => return Ok(result?),
            _ = &mut worker => return Err("model worker stopped".into()),
            _ = timer.tick() => {}
        }
        let Ok(source) = read(&paths.config) else {
            continue;
        };
        if source == last_seen {
            continue;
        }
        last_seen = source;
        match parse(&paths.config, &last_seen) {
            Ok(candidate) if requires_restart(&config, &candidate) => {
                tracing::warn!(
                    event = "config.pending_restart",
                    config_path = %paths.config.display(),
                    model_images = config.model.images_enabled(),
                    requested_model_images = candidate.model.images_enabled(),
                    "configuration requires restart"
                );
            }
            Ok(candidate) => {
                logging.update_level(&candidate.logging.level)?;
                config = candidate;
                let _ = updates.send(config.clone());
                tracing::info!(
                    event = "config.reloaded",
                    config_path = %paths.config.display(),
                    model_images = config.model.images_enabled(),
                    "configuration reloaded"
                );
            }
            Err(error) => {
                tracing::warn!(event = "config.rejected", reason = %error, "configuration rejected")
            }
        }
    }
}

fn requires_restart(old: &Config, new: &Config) -> bool {
    old.plugins != new.plugins
        || old.server.listen != new.server.listen
        || old.storage.path != new.storage.path
        || old.workspace != new.workspace
        || old.logging.directory != new.logging.directory
        || old.logging.keep_daily_files != new.logging.keep_daily_files
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
