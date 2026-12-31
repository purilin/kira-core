//! Built-in protocol command registry and executors wired into `kira-gateway`.

pub mod sysinfo;

use crate::platforms::PlatformSessions;
use kira_gateway::commands::{CommandContext, CommandFuture, CommandHandler, CommandOutput};
use kira_protocol::{COMMAND_SYSINFO, CommandError, CommandSpec, Role};
use serde_json::{Value, json};
use std::{sync::Mutex, time::Instant};

/// Default host-side built-in command handler registered on [`kira_gateway::Gateway`].
pub struct HostCommands {
    started_at: Instant,
    platforms: PlatformSessions,
    cpu_sample: Mutex<Option<sysinfo::CpuSample>>,
}

impl HostCommands {
    pub fn new(started_at: Instant, platforms: PlatformSessions) -> Self {
        Self {
            started_at,
            platforms,
            cpu_sample: Mutex::new(None),
        }
    }
}

impl CommandHandler for HostCommands {
    fn specs(&self) -> Vec<CommandSpec> {
        vec![CommandSpec {
            name: COMMAND_SYSINFO.to_owned(),
            default_trigger: Some("/sysinfo".to_owned()),
            description: "获取宿主系统基本信息、性能指标与运行时长".to_owned(),
            min_role: Some(Role::Admin),
            args_schema: Some(json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            })),
        }]
    }

    fn execute<'a>(
        &'a self,
        _ctx: CommandContext,
        command: &'a str,
        _args: Value,
    ) -> CommandFuture<'a, Result<CommandOutput, CommandError>> {
        Box::pin(async move {
            match command {
                COMMAND_SYSINFO => {
                    let adapters_online = self.platforms.online_count().await;
                    let snapshot =
                        sysinfo::collect(self.started_at, &self.cpu_sample, adapters_online).await;
                    Ok(CommandOutput {
                        summary: Some(snapshot.render_summary()),
                        data: snapshot.to_json(),
                    })
                }
                _ => Err(CommandError::with_message(
                    "unknown_command",
                    format!("unsupported command: {command}"),
                )),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kira_gateway::commands::CommandContext;

    #[tokio::test]
    async fn host_commands_advertises_and_executes_sysinfo() {
        let handler = HostCommands::new(Instant::now(), PlatformSessions::default());
        let specs = handler.specs();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].name, COMMAND_SYSINFO);
        assert_eq!(specs[0].default_trigger.as_deref(), Some("/sysinfo"));
        assert_eq!(specs[0].min_role, Some(Role::Admin));

        let ctx = CommandContext {
            client_id: "qq".into(),
            account: Some("bot".into()),
            conversation: Some("room".into()),
            actor: Some("admin1".into()),
            role: Some(Role::Admin),
        };
        let out = handler
            .execute(ctx.clone(), COMMAND_SYSINFO, json!({}))
            .await
            .expect("sysinfo should succeed");
        let summary = out.summary.expect("summary should be present");
        assert!(summary.contains("[sysinfo] kira-core v"));
        assert!(out.data["system"]["os"].is_string());
        assert!(out.data["uptime"]["process_secs"].is_u64());
        assert_eq!(out.data["metrics"]["adapters_online"], 0);

        let err = handler
            .execute(ctx, "nonexistent", json!({}))
            .await
            .unwrap_err();
        assert_eq!(err.code, "unknown_command");
    }
}
