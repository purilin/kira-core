mod admin;
mod gateway;
mod image_generation;
mod logging;
mod model_credentials;
mod paths;
mod platforms;
mod plugins;
mod speech;
mod stickers;
mod tool_runtime;
mod web_fetch;
mod web_search;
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

fn parse(path: &Path, source: &str) -> AppResult<Config> {
    Config::parse(source).map_err(|error| format!("{}: {error}", path.display()).into())
}

fn read(path: &Path) -> AppResult<String> {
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
        ["config", "show"] => {
            let source = read(&paths.config)?;
            let config = parse(&paths.config, &source)?;
            paths.apply_config(&config);
            println!(
                "{}",
                serde_json::to_string_pretty(&effective(
                    &paths,
                    &config,
                    &source,
                    web_search::WebSearch::key().is_some()
                ))?
            );
        }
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
        [
            "clients",
            operation @ ("grant-local-read" | "ungrant-local-read"),
            label,
            account,
            tool,
        ] => {
            let inbox = open_inbox(&mut paths).await?;
            let client = inbox
                .client_id(label)
                .await?
                .ok_or("unknown client label")?;
            inbox
                .set_same_scope_read(&client, account, tool, *operation == "grant-local-read")
                .await?;
        }
        ["clients", "revoke", label] => {
            let inbox = open_inbox(&mut paths).await?;
            if !inbox.revoke(label).await? {
                return Err("unknown client label".into());
            }
        }
        ["memory", "labels"] => {
            let inbox = open_inbox(&mut paths).await?;
            println!(
                "{}",
                serde_json::to_string_pretty(&inbox.memory_labels().await?)?
            );
        }
        ["memory", "labels", operation @ ("put" | "merge"), file] => {
            let inbox = open_inbox(&mut paths).await?;
            let source = read(Path::new(file))?;
            let changed = if *operation == "put" {
                inbox
                    .set_memory_label(&serde_json::from_str(&source)?)
                    .await?
            } else {
                inbox
                    .merge_memory_labels(&serde_json::from_str(&source)?)
                    .await?
            };
            if !changed {
                return Err("invalid label, merge or alias conflict".into());
            }
        }
        ["memory", "guidance", operation @ ("get" | "put"), file] => {
            let inbox = open_inbox(&mut paths).await?;
            let source = read(Path::new(file))?;
            if *operation == "get" {
                let identity = serde_json::from_str(&source)?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&inbox.guidance_history(&identity).await?)?
                );
            } else {
                let update = serde_json::from_str(&source)?;
                let revision = inbox
                    .update_guidance(
                        &update,
                        time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64 / 1_000_000,
                    )
                    .await
                    .map_err(|err| format!("{err:?}"))?;
                println!("{}", serde_json::to_string_pretty(&revision)?);
            }
        }
        ["inspect", "status"] => {
            let inbox = open_inbox(&mut paths).await?;
            let day = time::OffsetDateTime::now_utc().date().to_string();
            println!(
                "{}",
                serde_json::to_string_pretty(&inbox.admin_status(&day).await?)?
            );
        }
        ["inspect", kind @ ("turn" | "action" | "event"), id] => {
            let id = id.parse::<i64>()?;
            let inbox = open_inbox(&mut paths).await?;
            let item = match *kind {
                "turn" => inbox.admin_turn(id).await?,
                "action" => inbox.admin_action(id).await?,
                _ => inbox.admin_event(id).await?,
            };
            println!(
                "{}",
                serde_json::to_string_pretty(&item.ok_or("not found")?)?
            );
        }
        [] | ["serve"] => serve(paths).await?,
        ["--help"] | ["-h"] => println!(
            "usage: chatd [--config PATH] [serve | config path | config init | config example | config show | config check | inspect status | inspect turn ID | inspect action ID | inspect event ID | memory guidance get|put JSON_FILE | memory labels [put|merge JSON_FILE] | clients issue LABEL | clients revoke LABEL | clients grant|ungrant FROM ACCOUNT ROOM TO ACCOUNT ROOM TOOL | clients grant-local-read|ungrant-local-read LABEL ACCOUNT TOOL]"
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
    let credentials = Arc::new(model_credentials::ModelCredentials::load(&paths.database));
    let (updates, settings) = tokio::sync::watch::channel(config.clone());
    let (active_updates, active) =
        tokio::sync::watch::channel((config.clone(), digest(&last_seen)));
    let platforms = platforms::PlatformSessions::default();
    let plugins = Arc::new(plugins::registry(&config)?);
    let tools = tool_runtime::ToolRuntime::new(
        inbox.clone(),
        platforms.clone(),
        plugins.clone(),
        workspace.clone(),
        settings.clone(),
        credentials.clone(),
    );
    tracing::info!(event = "config.effective", effective = %effective(&paths, &config, &last_seen, tools.search_configured()));
    let gateway = gateway::Gateway::new(inbox.clone(), platforms, plugins, settings.clone());
    let admin = match config.admin.listen {
        Some(address) => {
            let router = admin::router(
                gateway.clone(),
                workspace.clone(),
                paths.config.clone(),
                paths.logs.clone(),
                credentials.clone(),
                active,
            )?;
            let listener = tokio::net::TcpListener::bind(address).await?;
            println!("admin_listening={}", listener.local_addr()?);
            Some((listener, router))
        }
        None => None,
    };
    let admin_server = async move {
        match admin {
            Some((listener, router)) => axum::serve(listener, router).await,
            None => std::future::pending().await,
        }
    };
    tokio::pin!(admin_server);
    let router = gateway.router();
    let tools_search_configured = tools.search_configured();
    let worker = worker::run(inbox, tools, settings, credentials.subscribe());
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
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    #[cfg(unix)]
    let mut checked = None;
    loop {
        tokio::select! {
            result = &mut server => return Ok(result?),
            result = &mut admin_server => return Ok(result?),
            _ = &mut worker => return Err("model worker stopped".into()),
            _ = timer.tick() => {}
        }
        #[cfg(unix)]
        let stamp = config_stamp(&paths.config);
        #[cfg(unix)]
        if stamp.is_some() && stamp == checked {
            continue;
        }
        let Ok(source) = read(&paths.config) else {
            continue;
        };
        #[cfg(unix)]
        {
            checked = stamp;
        }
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
                let _ = active_updates.send((config.clone(), digest(&last_seen)));
                tracing::info!(event = "config.effective", effective = %effective(&paths, &config, &last_seen, tools_search_configured));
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

fn effective(paths: &Paths, config: &Config, source: &str, search: bool) -> serde_json::Value {
    serde_json::json!({
        "config_path": paths.config, "config_version": config.config_version,
        "revision": &digest(source)[..12],
        "database": paths.database, "logs": paths.logs, "workspace": paths.workspace,
        "model": config.model.name, "provider": config.model.provider,
        "acp_thinking_level": config.model.acp_thinking_level,
        "tts":{"enabled":config.tts.enabled,"provider":config.tts.provider,
               "automatic":config.tts.automatic,"min_role":config.tts.min_role,"daily_limit":config.tts.daily_limit},
        "image_input": config.model.images_enabled(), "image_mode": format!("{:?}", config.model.image_read_mode),
        "image_generation": {
            "enabled":config.image_generation.available() && config.workspace.enabled,
            "provider":config.image_generation.provider,
            "daily_limit":config.image_generation.daily_limit,
            "min_role":config.image_generation.min_role
        },
        "custom_persona": config.persona.system_prompt != chat_core::config::DEFAULT_PERSONA,
        "max_output_tokens":config.model.max_output_tokens,
        "sampling":{
            "temperature":config.model.temperature, "top_p":config.model.top_p,
            "presence_penalty":config.model.presence_penalty,
            "frequency_penalty":config.model.frequency_penalty
        },
        "write_action_timeout_secs": config.server.write_action_timeout_secs,
        "history_items":config.turn.history_items,"history_bytes":config.turn.history_bytes,
        "cross_conversation_search":config.memory.cross_conversation_search,
        "semantic_memory_calls":config.memory.semantic_calls_per_day,
        "total_calls":config.budget.total_cloud_calls_per_day,
        "proactive_calls":config.budget.proactive_cloud_calls_per_day,
        "pace_replies":config.attention.pace_replies,
        "relationship_mode":config.social_contact.uses_relationships(),
        "timezone":config.social_contact.timezone,
        "web_search":search && config.tools.web_search_enabled,
        "web_fetch":config.tools.web_fetch_enabled, "workspace_commands":config.workspace.enabled && config.tools.workspace_commands, "parallel_conversations":config.turn.parallel_conversations,
        "workspace_organize":config.workspace.enabled && config.tools.workspace_commands && config.tools.workspace_organize,
    })
}

fn requires_restart(old: &Config, new: &Config) -> bool {
    old.admin != new.admin
        || old.plugins != new.plugins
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
