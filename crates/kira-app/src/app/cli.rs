use crate::app::{AppResult, bootstrap, config_watch, paths::Paths};
use kira_capabilities::ai::credentials as model_credentials;
use kira_gateway::clients;
use chat_core::config::TEMPLATE;
use std::path::{Path, PathBuf};

pub async fn run() -> AppResult<()> {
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
                paths.apply_config(&config_watch::parse(
                    &paths.config,
                    &config_watch::read(&paths.config)?,
                )?);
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
            config_watch::initialize(&paths.config)?;
            println!("{}", paths.config.display());
        }
        ["config", "example"] => print!("{TEMPLATE}"),
        ["config", "show"] => {
            let source = config_watch::read(&paths.config)?;
            let config = config_watch::parse(&paths.config, &source)?;
            paths.apply_config(&config);
            println!(
                "{}",
                serde_json::to_string_pretty(&config_watch::effective(
                    &paths,
                    &config,
                    &source,
                    model_credentials::ModelCredentials::load_search(&paths.database).is_some()
                ))?
            );
        }
        ["config", "check"] => {
            config_watch::parse(&paths.config, &config_watch::read(&paths.config)?)?;
            println!("configuration is valid");
        }
        ["clients", "issue", label] => {
            let inbox = bootstrap::open_inbox(&mut paths).await?;
            let (_, token) = clients::issue(&inbox, label)
                .await
                .map_err(|e| e.to_string())?;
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
            let inbox = bootstrap::open_inbox(&mut paths).await?;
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
            let inbox = bootstrap::open_inbox(&mut paths).await?;
            let client = inbox
                .client_id(label)
                .await?
                .ok_or("unknown client label")?;
            inbox
                .set_same_scope_read(&client, account, tool, *operation == "grant-local-read")
                .await?;
        }
        ["clients", "revoke", label] => {
            let inbox = bootstrap::open_inbox(&mut paths).await?;
            if !inbox.revoke(label).await? {
                return Err("unknown client label".into());
            }
        }
        ["memory", "labels"] => {
            let inbox = bootstrap::open_inbox(&mut paths).await?;
            println!(
                "{}",
                serde_json::to_string_pretty(&inbox.memory_labels().await?)?
            );
        }
        ["memory", "labels", operation @ ("put" | "merge"), file] => {
            let inbox = bootstrap::open_inbox(&mut paths).await?;
            let source = config_watch::read(Path::new(file))?;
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
            let inbox = bootstrap::open_inbox(&mut paths).await?;
            let source = config_watch::read(Path::new(file))?;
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
                        (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64,
                    )
                    .await
                    .map_err(|err| format!("{err:?}"))?;
                println!("{}", serde_json::to_string_pretty(&revision)?);
            }
        }
        ["inspect", "status"] => {
            let inbox = bootstrap::open_inbox(&mut paths).await?;
            let day = time::OffsetDateTime::now_utc().date().to_string();
            println!(
                "{}",
                serde_json::to_string_pretty(&inbox.admin_status(&day).await?)?
            );
        }
        ["inspect", kind @ ("turn" | "action" | "event"), id] => {
            let id = id.parse::<i64>()?;
            let inbox = bootstrap::open_inbox(&mut paths).await?;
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
        [] | ["serve"] => bootstrap::serve(paths).await?,
        ["--help"] | ["-h"] => println!(
            "usage: chatd [--config PATH] [serve | config path | config init | config example | config show | config check | inspect status | inspect turn ID | inspect action ID | inspect event ID | memory guidance get|put JSON_FILE | memory labels [put|merge JSON_FILE] | clients issue LABEL | clients revoke LABEL | clients grant|ungrant FROM ACCOUNT ROOM TO ACCOUNT ROOM TOOL | clients grant-local-read|ungrant-local-read LABEL ACCOUNT TOOL]"
        ),
        _ => return Err("unknown command; use chatd --help".into()),
    }
    Ok(())
}
