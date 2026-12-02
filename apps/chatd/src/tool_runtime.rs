//! Build the per-conversation tool catalog and route authorized actions to local or platform tools.

use crate::{digest, platforms::PlatformSessions, workspace::Workspace};
use chat_core::{
    catalog::{Catalog, CatalogTool, PlatformActivity, Scope, matches_schema},
    context::HistoryItem,
    inbox::Inbox,
    media::{ImageRequest, ImageStatus},
    plugin::PluginRegistry,
    turn::{Action, ActionStatus, CatalogProvider, TurnOutcome},
};
use serde_json::json;
use std::sync::Arc;

pub(crate) struct ToolRuntime {
    inbox: Inbox,
    platforms: PlatformSessions,
    plugins: Arc<PluginRegistry>,
    workspace: Option<Arc<Workspace>>,
}

impl ToolRuntime {
    pub(crate) fn new(
        inbox: Inbox,
        platforms: PlatformSessions,
        plugins: Arc<PluginRegistry>,
        workspace: Option<Arc<Workspace>>,
    ) -> Self {
        Self {
            inbox,
            platforms,
            plugins,
            workspace,
        }
    }

    pub(crate) async fn dispatch(&self, mut action: Action) -> ActionStatus {
        if !self
            .plugins
            .iter()
            .all(|plugin| plugin.before_tool(&action))
        {
            ActionStatus::Rejected
        } else if action.client_id == Workspace::TARGET {
            let Some(workspace) = self.workspace.clone() else {
                return ActionStatus::Rejected;
            };
            if action.tool.as_deref() == Some(Workspace::UPLOAD) {
                let Some(origin) = action.origin.as_ref() else {
                    return ActionStatus::Rejected;
                };
                let spec = Workspace::upload_spec();
                let Some(args) = action
                    .arguments
                    .as_ref()
                    .filter(|args| matches_schema(args, &spec.input_schema))
                else {
                    return ActionStatus::Rejected;
                };
                if action.effect != Some(spec.effect)
                    || !self.platforms.supports_upload(origin).await
                {
                    return ActionStatus::Rejected;
                }
                let path = args["path"].as_str().expect("validated path").to_owned();
                let upload =
                    match tokio::task::spawn_blocking(move || workspace.snapshot(&path)).await {
                        Ok(Ok(upload)) => upload,
                        Ok(Err(error)) if error.kind() == std::io::ErrorKind::FileTooLarge => {
                            return ActionStatus::RejectedWith(json!({"code":"too_large"}));
                        }
                        _ => return ActionStatus::RejectedWith(json!({"code":"file_unavailable"})),
                    };
                action.client_id.clone_from(&origin.client_id);
                action.account.clone_from(&origin.account);
                action.conversation.clone_from(&origin.conversation);
                return self.platforms.dispatch(action, Some(upload)).await;
            }
            tokio::task::spawn_blocking(move || workspace.execute(&action))
                .await
                .unwrap_or(ActionStatus::Rejected)
        } else if let Some(plugin_id) = action.client_id.strip_prefix("plugin:") {
            self.call_plugin(plugin_id, &action)
                .unwrap_or(ActionStatus::Rejected)
        } else {
            self.platforms.dispatch(action, None).await
        }
    }

    fn call_plugin(&self, id: &str, action: &Action) -> Option<ActionStatus> {
        let plugin = self.plugins.iter().find(|plugin| plugin.id() == id)?;
        let spec = plugin
            .tools()
            .into_iter()
            .find(|spec| Some(spec.id.as_str()) == action.tool.as_deref())?;
        let args = action.arguments.as_ref()?;
        if Some(spec.effect) != action.effect || !matches_schema(args, &spec.input_schema) {
            return None;
        }
        Some(match plugin.tool(&spec.id, args)? {
            ActionStatus::SucceededWith(data) => {
                ActionStatus::checked_output(data, &spec.output_schema)
            }
            result => result,
        })
    }
}

impl CatalogProvider for ToolRuntime {
    async fn fetch_image(&self, request: &ImageRequest) -> Result<Vec<u8>, ImageStatus> {
        self.platforms.fetch_image(request).await
    }

    async fn for_scope(&self, scope: &Scope) -> Result<Catalog, String> {
        let grants = self
            .inbox
            .tool_grants(scope)
            .await
            .map_err(|error| error.to_string())?;
        let (platforms, capabilities) = self.platforms.available(grants).await;
        let mut tools: Vec<_> = capabilities
            .into_iter()
            .map(|cap| CatalogTool {
                model_name: tool_name("platform", &cap.target, &cap.spec.id),
                platform: cap.platform,
                target: cap.target,
                spec: cap.spec,
            })
            .collect();
        for plugin in self.plugins.iter() {
            for spec in plugin.tools() {
                let target = Scope {
                    client_id: format!("plugin:{}", plugin.id()),
                    ..scope.clone()
                };
                tools.push(CatalogTool {
                    model_name: tool_name("local", &target, &spec.id),
                    platform: plugin.id().to_owned(),
                    target,
                    spec,
                });
            }
        }
        if self.workspace.is_some() {
            let target = Scope {
                client_id: Workspace::TARGET.into(),
                ..scope.clone()
            };
            let mut specs = Workspace::specs();
            if self.platforms.supports_upload(scope).await {
                specs.push(Workspace::upload_spec());
            }
            tools.extend(specs.into_iter().map(|spec| CatalogTool {
                model_name: tool_name("local", &target, &spec.id),
                platform: "workspace".into(),
                target: target.clone(),
                spec,
            }));
        }
        tools.retain(|tool| {
            self.plugins
                .iter()
                .all(|plugin| plugin.tools_filter(scope, tool))
        });
        let mut targets = Vec::new();
        let mut activity = Vec::new();
        for tool in &tools {
            let target = &tool.target;
            if target.client_id == scope.client_id
                || target.client_id.starts_with("plugin:")
                || target.client_id == Workspace::TARGET
                || targets.contains(&target)
            {
                continue;
            }
            targets.push(target);
            let unread = self
                .inbox
                .unread_count(target)
                .await
                .map_err(|error| error.to_string())?;
            activity.push(PlatformActivity {
                platform: tool.platform.clone(),
                account: target.account.clone(),
                conversation: target.conversation.clone(),
                unread,
            });
            if activity.len() == 8 {
                break;
            }
        }
        Ok(Catalog {
            platforms,
            tools,
            activity,
        })
    }

    fn extend_context(&self, scope: &Scope) -> Vec<HistoryItem> {
        self.plugins
            .iter()
            .flat_map(|plugin| plugin.context_extend(scope))
            .map(|item| HistoryItem {
                role: "plugin",
                content: item.content,
            })
            .collect()
    }

    fn after_tool(&self, id: i64, result: &ActionStatus) {
        for plugin in self.plugins.iter() {
            self.plugins
                .observe(plugin, || plugin.after_tool(id, result));
        }
    }

    fn finished(&self, scope: &Scope, turn_id: i64, outcome: &TurnOutcome) {
        for plugin in self.plugins.iter() {
            self.plugins
                .observe(plugin, || plugin.turn_finished(scope, turn_id, outcome));
        }
    }
}

fn tool_name(namespace: &str, scope: &Scope, id: &str) -> String {
    let key = json!([scope.client_id, scope.account, scope.conversation, id]).to_string();
    format!("{namespace}_{}", &digest(&key)[..24])
}

#[cfg(test)]
mod tests {
    use super::*;
    use chat_core::config::Config;

    #[tokio::test]
    async fn local_tools_can_be_discovered_and_called_without_an_online_platform() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = Inbox::open(&dir.path().join("state.sqlite3"))
            .await
            .unwrap();
        let config = Config::parse("[plugins.text]\nenabled = true").unwrap();
        let plugins = Arc::new(crate::plugins::registry(&config).unwrap());
        let runtime = ToolRuntime::new(inbox, PlatformSessions::default(), plugins, None);
        let origin = Scope {
            client_id: "adapter".into(),
            account: "a".into(),
            conversation: "room".into(),
        };
        let catalog = runtime.for_scope(&origin).await.unwrap();
        assert!(catalog.platforms.is_empty());
        let [tool] = catalog.tools.as_slice() else {
            panic!("expected the text tool")
        };
        assert_eq!(tool.spec.id, "text.length");
        let action = |args| Action {
            action_id: 1,
            client_id: tool.target.client_id.clone(),
            account: tool.target.account.clone(),
            conversation: tool.target.conversation.clone(),
            text: String::new(),
            tool: Some(tool.spec.id.clone()),
            arguments: Some(args),
            origin: Some(origin.clone()),
            effect: Some(tool.spec.effect),
        };
        assert!(matches!(
            runtime.dispatch(action(json!({"text":"会话"}))).await,
            ActionStatus::SucceededWith(data) if data == json!({"length":2})
        ));
        assert!(matches!(
            runtime.dispatch(action(json!({"text":2}))).await,
            ActionStatus::Rejected
        ));
    }
}
