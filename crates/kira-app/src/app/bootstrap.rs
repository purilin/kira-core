use crate::app::{
    AppResult,
    config_watch::{self, ConfigWatcher},
    logging::Logging,
    paths::Paths,
};
use kira_capabilities::{
    ai::credentials as model_credentials, tools as tool_runtime, workspace,
};
use kira_gateway::{self as gateway, platforms, plugins};
use kira_runtime as worker;
use kira_web as admin;
use std::{fs, sync::Arc, time::Duration};

pub async fn open_inbox(paths: &mut Paths) -> AppResult<chat_core::inbox::Inbox> {
    if !paths.explicit && !paths.config.exists() {
        config_watch::initialize(&paths.config)?;
    }
    let config = config_watch::parse(&paths.config, &config_watch::read(&paths.config)?)?;
    paths.apply_config(&config);
    connect_inbox(paths).await
}

pub async fn connect_inbox(paths: &Paths) -> AppResult<chat_core::inbox::Inbox> {
    fs::create_dir_all(paths.database.parent().ok_or("invalid database path")?)?;
    Ok(chat_core::inbox::Inbox::open(&paths.database).await?)
}

/// Assembles all runtime layers and runs the gateway, admin server, worker, and config watcher.
pub async fn serve(mut paths: Paths) -> AppResult<()> {
    let started_at = std::time::Instant::now();
    // 1. Configuration & paths
    if !paths.explicit && !paths.config.exists() {
        config_watch::initialize(&paths.config)?;
    }
    let initial_source = config_watch::read(&paths.config)?;
    let mut config = config_watch::parse(&paths.config, &initial_source)?;
    paths.apply_config(&config);
    let logging = Logging::start(&paths.logs, &config.logging)?;
    config_watch::apply_prompts(&paths.config, &config);

    // 2. Storage & safe sandboxed workspace
    let inbox = connect_inbox(&paths).await?;
    inbox.recover_actions().await?;
    let workspace = config
        .workspace
        .enabled
        .then(|| {
            let ws = workspace::Workspace::open(&paths.workspace)?;
            ws.migrate_legacy_root_to_shared()?;
            Ok::<_, std::io::Error>(ws)
        })
        .transpose()?
        .map(Arc::new);

    // 3. Network listener
    let listener = tokio::net::TcpListener::bind(config.server.listen).await?;
    println!("listening={}", listener.local_addr()?);
    tracing::info!(
        event = "host.started",
        config_path = %paths.config.display(),
        model_images = config.model.images_enabled(),
        "chatd started"
    );

    // 4. Credentials & live config channels
    let credentials = Arc::new(model_credentials::ModelCredentials::load(&paths.database));
    let (updates, settings) = tokio::sync::watch::channel(config.clone());
    let (active_updates, active) = tokio::sync::watch::channel((
        config.clone(),
        config_watch::digest(&initial_source),
    ));

    // 5. Core runtime wiring: platforms -> plugins -> tools -> gateway -> admin -> worker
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
    tracing::info!(
        event = "config.effective",
        effective = %config_watch::effective(&paths, &config, &initial_source, tools.search_configured())
    );

    let host_commands = Arc::new(kira_capabilities::commands::HostCommands::new(
        started_at,
        platforms.clone(),
    ));
    let gateway = gateway::Gateway::new(inbox.clone(), platforms, plugins, settings.clone())
        .with_commands(host_commands);
    let admin = match config.admin.listen {
        Some(address) => {
            let router = admin::router(
                gateway.clone(),
                listener.local_addr()?,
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
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let mut admin_shutdown = shutdown_rx.clone();
    let admin_server = async move {
        match admin {
            Some((listener, router)) => {
                axum::serve(listener, router)
                    .with_graceful_shutdown(async move {
                        let _ = admin_shutdown.wait_for(|&v| v).await;
                    })
                    .await
            }
            None => {
                let _ = admin_shutdown.wait_for(|&v| v).await;
                Ok(())
            }
        }
    };
    tokio::pin!(admin_server);

    let router = gateway.router();
    let worker = worker::run(inbox, tools, settings, credentials.clone());
    tokio::pin!(worker);

    let mut server_shutdown = shutdown_rx;
    let server = async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                let _ = server_shutdown.wait_for(|&v| v).await;
            })
            .await
    };
    tokio::pin!(server);

    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);

    // 6. Main supervision loop + config hot-reload watcher (1s tick for low-power hosts)
    let mut watcher = ConfigWatcher::new(paths.config.clone(), initial_source, &config);
    let mut timer = tokio::time::interval(Duration::from_secs(1));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = &mut shutdown => {
                let _ = shutdown_tx.send(true);
                drop(updates);
                let _ = tokio::time::timeout(Duration::from_secs(5), async {
                    let _ = tokio::join!(server, admin_server, worker);
                })
                .await;
                return Ok(());
            }
            result = &mut server => return Ok(result?),
            result = &mut admin_server => return Ok(result?),
            _ = &mut worker => return Err("model worker stopped".into()),
            _ = timer.tick() => {}
        }
        if let Err(error) = watcher.poll(
            &mut config,
            &paths,
            &logging,
            &credentials,
            &updates,
            &active_updates,
        ) {
            tracing::warn!(event = "config.reload_failed", %error);
        }
    }
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut terminate = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(ref mut sig) = terminate {
                    sig.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
