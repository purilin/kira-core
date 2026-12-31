//! Build the per-conversation tool catalog and route authorized actions to local or platform tools.

pub mod web_download;
pub mod web_fetch;
pub mod web_search;

pub(super) const STATUS_TARGET: &str = "host:status";
pub(super) const HISTORY_TARGET: &str = "host:history";
pub(super) const SEARCH_TARGET: &str = "host:search";
mod authorization;
mod image_cache;
mod dispatch;
pub mod registry;
pub mod integrations;
mod intents;
mod specs;
use specs::*;
mod expression;

use crate::{
    digest,
    platforms::{PlatformSessions, UPLOAD_TIMEOUT},
    workspace::Workspace,
};
use chat_core::inbox::{GLOBAL_MEMORY_TARGET, GLOBAL_MEMORY_TOOL, GlobalMemoryQuery};
use chat_core::{
    catalog::{
        Catalog, CatalogTool, EffectKind, PlatformActivity, Scope, ToolSpec, matches_schema,
    },
    context::HistoryItem,
    inbox::{HistoryQuery, Inbox},
    media::{ImageRequest, ImageStatus},
    plugin::PluginRegistry,
    turn::{Action, ActionStatus, CatalogProvider, TurnOutcome},
};
use serde_json::json;
use std::{sync::Arc, time::Duration};

pub struct ToolRuntime {
    inbox: Inbox,
    platforms: PlatformSessions,
    plugins: Arc<PluginRegistry>,
    workspace: Option<Arc<Workspace>>,
    image_cache: std::sync::Mutex<image_cache::ImageCache>,
    drawing: crate::ai::image::Drawing,
    credentials: Arc<crate::ai::credentials::ModelCredentials>,
    settings: tokio::sync::watch::Receiver<chat_core::config::Config>,
    upload_slots: Arc<tokio::sync::Semaphore>,
}

impl ToolRuntime {
    pub fn new(
        inbox: Inbox,
        platforms: PlatformSessions,
        plugins: Arc<PluginRegistry>,
        workspace: Option<Arc<Workspace>>,
        settings: tokio::sync::watch::Receiver<chat_core::config::Config>,
        credentials: Arc<crate::ai::credentials::ModelCredentials>,
    ) -> Self {
        Self {
            inbox,
            platforms,
            plugins,
            drawing: crate::ai::image::Drawing::new(credentials.clone()),
            credentials,
            settings,
            workspace,
            image_cache: Default::default(),
            upload_slots: Arc::new(tokio::sync::Semaphore::new(2)),
        }
    }

    pub async fn can_resume_chat(&self, scope: &Scope) -> bool {
        let enabled = self.settings.borrow().attention.continuation_enabled;
        enabled && self.platforms.can_send_message(scope).await
    }

    pub fn workspace(&self) -> Option<Arc<Workspace>> {
        self.workspace.clone()
    }

    pub fn search_configured(&self) -> bool {
        self.credentials.search().is_some()
    }

    fn global_memory_enabled(&self) -> bool {
        self.settings.borrow().memory.cross_conversation_search
    }
}

impl CatalogProvider for ToolRuntime {
    async fn reply_capabilities(
        &self,
        scope: &Scope,
        events: &[chat_core::event::Event],
    ) -> chat_core::turn::ReplyCapabilities {
        self.available_media(scope, events).await
    }
    async fn processing(&self, scope: &Scope, external_id: &str, active: bool) {
        self.platforms.processing(scope, external_id, active).await
    }
    async fn turn_status(&self, scope: &Scope, turn_id: i64) {
        if let Some(sender) = self.platforms.turn_status_sender(scope).await
            && let Ok(Some(frame)) = self.inbox.turn_status(scope, turn_id).await
        {
            let _ = sender.try_send(frame);
        }
    }
    fn independent_outbox(&self) -> bool {
        true
    }
    fn contact_person(&self, scope: &Scope) -> Option<String> {
        self.settings
            .borrow()
            .social_contact
            .person(scope)
            .map(str::to_owned)
    }

    fn daily_life(&self) -> bool {
        true
    }
    fn timezone(&self) -> String {
        self.settings.borrow().social_contact.timezone.clone()
    }

    fn relationship_person(&self, scope: &Scope, actor: &str) -> Option<String> {
        if !self.settings.borrow().social_contact.uses_relationships() || actor.trim().is_empty() {
            return None;
        }
        let identity = json!([scope, actor]).to_string();
        Some(format!("relationship:{}", digest(&identity)))
    }

    async fn contact_available(&self, person: &str, scope: &Scope) -> bool {
        if !matches!(self.inbox.conversation_blocked(scope).await, Ok(false)) {
            return false;
        }
        let (configured, automatic) = {
            let config = self.settings.borrow();
            let now_ms =
                chat_core::clock::now_ms();
            if config.budget.proactive_cloud_calls_per_day == 0
                || !config.social_contact.allows_time(now_ms)
            {
                return false;
            }
            (
                config.social_contact.person(scope) == Some(person),
                config.social_contact.uses_relationships(),
            )
        };
        if let Some(number) = person
            .strip_prefix("chat_wait:")
            .and_then(|s| s.parse::<u32>().ok())
        {
            let enabled = {
                let settings = self.settings.borrow();
                settings.attention.continuation_enabled
                    && (1..=settings.attention.max_checks).contains(&number)
            };
            return enabled && self.platforms.can_send_message(scope).await;
        }
        if let Some(suffix) = person.strip_prefix("followup:") {
            let now_ms =
                chat_core::clock::now_ms();
            if !matches!(
                self.inbox.follow_up_available(person, scope, now_ms).await,
                Ok(true)
            ) || !self.platforms.can_send_message(scope).await
            {
                return false;
            }
            let Ok(id) = suffix.parse() else { return false };
            return match self.inbox.follow_up_read_check(id).await {
                Ok(None) => true,
                Ok(Some(mut check)) => self.authorize_action(&mut check).await,
                Err(_) => false,
            };
        }
        if !configured
            && (!automatic
                || !matches!(
                    self.inbox.relationship_available(person, scope).await,
                    Ok(true)
                ))
        {
            return false;
        }
        self.platforms.can_send_message(scope).await
    }

    async fn fetch_image(&self, request: &ImageRequest) -> Result<Vec<u8>, ImageStatus> {
        self.platforms.fetch_image(request).await
    }

    async fn open_image(&self, request: &ImageRequest) -> Result<Vec<u8>, ImageStatus> {
        if let Some(data) = self
            .image_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(request)
        {
            return Ok(data);
        }
        let data = self.platforms.fetch_image(request).await?;
        self.image_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(request.clone(), data.clone());
        Ok(data)
    }

    async fn filter_results(&self, turn_id: i64, step: i64, results: &mut [serde_json::Value]) {
        let Ok(actions) = self.inbox.step_actions(turn_id, step).await else {
            results.fill(json!({"status":"authorization_unavailable","data":null}));
            return;
        };
        for (ordinal, mut action) in actions {
            let Some(result) = results.get_mut(ordinal) else {
                continue;
            };
            let Some(tool) = action.tool.clone() else {
                continue;
            };
            if result["data"].is_null() {
                continue;
            }
            if action.client_id == GLOBAL_MEMORY_TARGET {
                if !self.global_memory_enabled() {
                    *result = json!({"status":"memory_search_disabled","data":null});
                }
                continue;
            }
            let target = action.target();
            let managed = self
                .inbox
                .adapter_roles_required(&target.client_id)
                .await
                .unwrap_or(true);
            if !self.authorize_action(&mut action).await {
                *result = json!({"status":"permission_denied","data":null});
            } else if managed
                && !matches!(
                    self.inbox.action_is_private(action.action_id).await,
                    Ok(true)
                )
                && !self.platforms.conversation_result(&target, &tool).await
            {
                result["data"] = serde_json::Value::Null;
            }
        }
    }

    async fn permits_builtin(
        &self,
        scope: &Scope,
        events: &[chat_core::event::Event],
        tool: &str,
    ) -> bool {
        use chat_core::permissions::Mode;
        let policy = self.settings.borrow().permissions.internal.clone();
        let Ok(managed) = self.inbox.adapter_roles_required(&scope.client_id).await else {
            return false;
        };
        if tool == "message_send" {
            if !self.platforms.can_send_message(scope).await {
                return false;
            }
            if !managed {
                return true;
            }
            let Some(minimum) = self.platforms.minimum(scope, chat_core::TOOL_MESSAGE_SEND).await else {
                return false;
            };
            return self.platforms.role_revision(scope).await.is_some()
                && (minimum == chat_core::permissions::Role::Guest
                    || self.reported_role(scope, events).await >= minimum);
        }
        if policy.mode == Mode::Legacy && (tool != "image_open" || !managed) {
            return true;
        }
        self.builtin_role(scope, events, managed, tool == "image_open")
            .await
            .is_some_and(|role| policy.allows(&scope.client_id, role, tool))
    }

    async fn permitted_internal(
        &self,
        scope: &Scope,
        events: &[chat_core::event::Event],
        names: &[&str],
    ) -> Vec<String> {
        let policy = self.settings.borrow().permissions.internal.clone();
        let Ok(managed) = self.inbox.adapter_roles_required(&scope.client_id).await else {
            return Vec::new();
        };
        // Only the turn-local built-ins share this exact check. Media, cross-scope
        // operations and outbox actions retain their individual authorizations.
        let role = if policy.mode == chat_core::permissions::Mode::Legacy {
            chat_core::permissions::Role::Guest
        } else if let Some(role) = self.builtin_role(scope, events, managed, false).await {
            role
        } else {
            return Vec::new();
        };
        names
            .iter()
            .filter(|name| {
                if policy.mode == chat_core::permissions::Mode::Legacy
                    && matches!(**name, "schedule_plan" | "activity_change")
                {
                    return false;
                }
                policy.allows(&scope.client_id, role, name)
            })
            .map(|name| (*name).to_owned())
            .collect()
    }

    async fn for_turn(
        &self,
        scope: &Scope,
        events: &[chat_core::event::Event],
    ) -> Result<Catalog, String> {
        let mut catalog = self.for_scope(scope).await?;
        let revision = self.platforms.role_revision(scope).await;
        let managed = self
            .inbox
            .adapter_roles_required(&scope.client_id)
            .await
            .map_err(|err| err.to_string())?;
        let role = self.reported_role(scope, events).await;
        let policy = self.settings.borrow().permissions.internal.clone();
        let direct = !events.is_empty()
            && events.iter().all(|e| {
                e.conversation_options.conversation_kind
                    == Some(chat_core::event::ConversationKind::Direct)
            });
        let mut visible = Vec::new();
        let mut routed = Vec::new();
        for mut tool in catalog.tools {
            let allowed = if tool.target.client_id == GLOBAL_MEMORY_TARGET {
                self.global_memory_enabled()
            } else if tool.target.client_id == crate::ai::image::TARGET {
                let chat = policy.allows(&scope.client_id, role, "image_open")
                    && self.platforms.supports_attachment_fetch(scope).await
                    && (!managed
                        || (revision.is_some()
                            && self
                                .platforms
                                .minimum(scope, chat_core::TOOL_MEDIA_FETCH)
                                .await
                                .is_some_and(|min| role >= min)));
                let files = self.local_allowed(&scope.client_id, role, "workspace.read", direct);
                crate::ai::image::limit_references(&mut tool.spec, chat, files);
                self.image_allowed(&scope.client_id, role)
            } else if tool.target.client_id.starts_with("host:")
                || tool.target.client_id.starts_with("plugin:")
            {
                let transfer_allowed = match authorization::transfer_permissions(
                    &tool.target.client_id,
                    &tool.spec.id,
                ) {
                    Some((operation, permission)) => {
                        policy.allows(&scope.client_id, role, permission)
                            && (!managed
                                || self
                                    .platforms
                                    .minimum(scope, operation)
                                    .await
                                    .is_some_and(|minimum| revision.is_some() && role >= minimum))
                    }
                    None => true,
                };
                transfer_allowed
                    && self.local_allowed(&scope.client_id, role, &tool.spec.id, direct)
            } else if &tool.target == scope && managed {
                revision.is_some() && tool.spec.min_role.is_some_and(|minimum| role >= minimum)
            } else if &tool.target != scope && (managed || tool.spec.min_role.is_some()) {
                routed.push(tool);
                continue;
            } else {
                true
            };
            if allowed {
                visible.push(tool);
            } else if tool.target.client_id.starts_with("host:") {
                let reason = if !direct
                    && matches!(
                        tool.spec.id.as_str(),
                        "runtime_status"
                            | "intent_read"
                            | "audio_transcribe"
                            | "mcp_list"
                            | "mcp_call"
                            | "intent_manage"

                    ) {
                    "private_only"
                } else if policy.effective_role(&scope.client_id, role) < role {
                    "adapter_role_ceiling"
                } else {
                    "permission_denied"
                };
                catalog.blocked.insert(tool.model_name, reason);
            }
        }
        if !routed.is_empty() {
            visible.extend(self.visible_routes(scope, events, managed, routed).await);
        }
        // Only query and disclose unread counts for routes that survived filtering.
        let mut targets = Vec::new();
        for tool in &visible {
            let target = &tool.target;
            if target.client_id == scope.client_id
                || target.client_id.starts_with("host:")
                || target.client_id.starts_with("plugin:")
                || targets.contains(&target)
            {
                continue;
            }
            targets.push(target);
            catalog.activity.push(PlatformActivity {
                platform: tool.platform.clone(),
                account: target.account.clone(),
                conversation: target.conversation.clone(),
                unread: self
                    .inbox
                    .unread_count(target)
                    .await
                    .map_err(|e| e.to_string())?,
            });
            if catalog.activity.len() == 8 {
                break;
            }
        }
        catalog.tools = visible;
        Ok(catalog)
    }

    async fn for_scope(&self, scope: &Scope) -> Result<Catalog, String> {
        let grants = self
            .inbox
            .tool_grants(scope)
            .await
            .map_err(|error| error.to_string())?;
        let local_reads = self
            .inbox
            .same_scope_reads(scope)
            .await
            .map_err(|err| err.to_string())?;
        let (platforms, capabilities) = self.platforms.available(grants, scope, local_reads).await;
        let mut tools: Vec<_> = capabilities
            .into_iter()
            .map(|cap| CatalogTool {
                model_name: tool_name("platform", &cap.target, &cap.spec.id),
                platform: cap.platform,
                target: cap.target,
                spec: cap.spec,
            })
            .collect();
        tools.push(CatalogTool {
            model_name: "runtime_status".into(),
            platform: "core".into(),
            target: Scope {
                client_id: STATUS_TARGET.into(),
                ..scope.clone()
            },
            spec: ToolSpec {
                id: "runtime_status".into(),
                category: "status".into(),
                effect: EffectKind::Read,
                min_role: None,
                activity_kind: None,
                description: "查询今日预算、剩余绘图次数、搜索和模型服务状态".into(),
                usage: "Core 本地额度，按 UTC 重置。供应商实时余额未知。".into(),
                input_schema: json!({"type":"object","properties":{},"additionalProperties":false}),
                output_schema: json!({"type":"object"}),
            },
        });
        tools.push(CatalogTool {
            model_name: "history_search".into(),
            platform: "history".into(),
            target: Scope {
                client_id: HISTORY_TARGET.into(),
                ..scope.clone()
            },
            spec: history_spec(),
        });
        if self.global_memory_enabled() {
            tools.push(CatalogTool {
                model_name: GLOBAL_MEMORY_TOOL.into(),
                platform: "memory".into(),
                target: Scope {
                    client_id: GLOBAL_MEMORY_TARGET.into(),
                    ..scope.clone()
                },
                spec: global_memory_spec(),
            });
        }
        if self.settings.borrow().tools.web_fetch_enabled {
            let tools_cfg = self.settings.borrow().tools.clone();
            tools.push(CatalogTool {
                model_name: crate::web_fetch::TOOL.into(),
                platform: "web".into(),
                target: Scope {
                    client_id: crate::web_fetch::TARGET.into(),
                    ..scope.clone()
                },
                spec: crate::web_fetch::spec(tools_cfg.web_browse),
            });
            if self.workspace.is_some() {
                tools.push(CatalogTool {
                    model_name: crate::web_download::TOOL.into(),
                    platform: "web".into(),
                    target: Scope {
                        client_id: crate::web_fetch::TARGET.into(),
                        ..scope.clone()
                    },
                    spec: crate::web_download::spec(
                        tools_cfg.web_browse,
                        tools_cfg.web_download_max_mb,
                        tools_cfg.web_download_ttl_hours,
                    ),
                });
            }
        }
        if self.search_configured() && self.settings.borrow().tools.web_search_enabled {
            tools.push(CatalogTool {
                model_name: "web_search".into(),
                platform: "web".into(),
                target: Scope {
                    client_id: SEARCH_TARGET.into(),
                    ..scope.clone()
                },
                spec: search_spec(),
            });
        }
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
        let mut blocked = std::collections::BTreeMap::new();
        integrations::append(
            &self.settings.borrow().tools,
            scope,
            self.workspace.is_some(),
            &mut tools,
            &mut blocked,
        );
        for spec in intents::specs() {
            if self.settings.borrow().tools.background_tasks {
                tools.push(CatalogTool {
                    model_name: spec.id.clone(),
                    spec,
                    platform: "life".into(),
                    target: Scope {
                        client_id: chat_core::inbox::behavior::TARGET.into(),
                        ..scope.clone()
                    },
                });
            } else {
                blocked.insert(spec.id, "disabled");
            }
        }
        if self.workspace.is_some() {
            let drawing = self.settings.borrow().image_generation.clone();
            if drawing.available() {
                use crate::ai::image::{TARGET, TOOL, spec};
                tools.push(CatalogTool {
                    model_name: TOOL.into(),
                    platform: "images".into(),
                    target: Scope {
                        client_id: TARGET.into(),
                        ..scope.clone()
                    },
                    spec: spec(drawing.provider),
                });
            }
            let target = Scope {
                client_id: Workspace::TARGET.into(),
                ..scope.clone()
            };
            let mut specs = Workspace::specs();
            let supports_stickers = self.platforms.reply_media(scope).await.stickers;
            if self.platforms.supports_attachment_fetch(scope).await {
                specs.push(if supports_stickers {
                    Workspace::sticker_save_spec()
                } else {
                    Workspace::save_attachment_spec()
                });
            } else {
                blocked.insert(
                    chat_core::catalog::ATTACHMENT_SAVE.into(),
                    "platform_unsupported",
                );
            }
            if supports_stickers {
                specs.push(Workspace::save_workspace_sticker_spec());
            } else {
                blocked.insert("workspace_save_sticker".into(), "platform_unsupported");
            }
            if self.platforms.supports_upload(scope).await {
                specs.push(Workspace::upload_spec());
            } else {
                blocked.insert("workspace_upload".into(), "platform_unsupported");
            }
            tools.extend(specs.into_iter().map(|spec| CatalogTool {
                model_name: if spec.id == Workspace::SAVE_ATTACHMENT {
                    chat_core::catalog::ATTACHMENT_SAVE.into()
                } else {
                    spec.id.replace('.', "_")
                },
                platform: "workspace".into(),
                target: target.clone(),
                spec,
            }));
        }
        tools.retain(|tool| {
            tool.target.client_id == GLOBAL_MEMORY_TARGET
                || self
                    .plugins
                    .iter()
                    .all(|plugin| plugin.tools_filter(scope, tool))
        });
        let settings = self.settings.borrow();
        if self.workspace.is_none() {
            for spec in Workspace::specs() {
                blocked.insert(spec.id.replace('.', "_"), "workspace_disabled");
            }
            blocked.insert(
                chat_core::catalog::ATTACHMENT_SAVE.into(),
                "workspace_disabled",
            );
            blocked.insert("workspace_save_sticker".into(), "workspace_disabled");
            blocked.insert("workspace_upload".into(), "workspace_disabled");
        }
        if !settings.tools.web_fetch_enabled {
            blocked.insert("web_fetch".into(), "disabled");
            blocked.insert("web_download".into(), "disabled");
        } else if self.workspace.is_none() {
            blocked.insert("web_download".into(), "workspace_disabled");
        }
        if !settings.tools.web_search_enabled || !self.search_configured() {
            blocked.insert(
                "web_search".into(),
                if settings.tools.web_search_enabled {
                    "not_configured"
                } else {
                    "disabled"
                },
            );
        }
        if !settings.image_generation.available() || self.workspace.is_none() {
            blocked.insert(
                crate::ai::image::TOOL.into(),
                if !settings.image_generation.enabled {
                    "disabled"
                } else if self.workspace.is_none() {
                    "workspace_disabled"
                } else {
                    "daily_limit"
                },
            );
        }
        Ok(Catalog {
            platforms,
            tools,
            blocked,
            web_browse: settings.tools.web_browse,
            activity: Vec::new(),
        })
    }

    async fn platform_context(
        &self,
        scope: &Scope,
        kind: Option<chat_core::event::ConversationKind>,
    ) -> Option<HistoryItem> {
        self.platforms.conversation_guidance(scope, kind).await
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

#[cfg(test)]
mod drawing_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use chat_core::config::Config;

    #[tokio::test]
    async fn search_key_rotation_updates_live_catalog_and_resets_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("state.db");
        let mut config = Config::default();
        config.tools.web_search_enabled = true;
        let credentials = Arc::new(crate::ai::credentials::ModelCredentials::load(&db));
        let plugins = Arc::new(kira_gateway::plugins::registry(&config).unwrap());
        let (changes, settings) = tokio::sync::watch::channel(config);
        let runtime = ToolRuntime::new(
            Inbox::open(&db).await.unwrap(),
            PlatformSessions::default(),
            plugins,
            None,
            settings,
            credentials.clone(),
        );
        let origin = Scope {
            client_id: "web".into(),
            account: "a".into(),
            conversation: "room".into(),
        };
        let visible = async || {
            runtime
                .for_scope(&origin)
                .await
                .unwrap()
                .tools
                .iter()
                .any(|tool| tool.spec.id == "web_search")
        };
        let fallback = runtime.search_configured();
        credentials.save_search_key("brave-one").await.unwrap();
        assert!(visible().await);
        let old = credentials.search().unwrap();
        credentials.save_search_key("brave-two").await.unwrap();
        assert!(!Arc::ptr_eq(&old, &credentials.search().unwrap()));
        assert!(
            crate::ai::credentials::ModelCredentials::load_search(&db)
                .unwrap()
                .is_stored()
        );
        changes.send_modify(|cfg| cfg.tools.web_search_enabled = false);
        assert!(!visible().await);
        credentials.save_search_key("").await.unwrap();
        changes.send_modify(|cfg| cfg.tools.web_search_enabled = true);
        assert_eq!(visible().await, fallback);
    }

    #[tokio::test]
    async fn global_memory_is_discoverable_only_while_the_host_switch_is_on() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = Inbox::open(&dir.path().join("state.sqlite3"))
            .await
            .unwrap();
        let config = Config::default();
        let plugins = Arc::new(kira_gateway::plugins::registry(&config).unwrap());
        let (updates, settings) = tokio::sync::watch::channel(config);
        let runtime = ToolRuntime::new(
            inbox,
            PlatformSessions::default(),
            plugins,
            None,
            settings,
            Arc::new(crate::ai::credentials::ModelCredentials::load(
                &dir.path().join("state.sqlite3"),
            )),
        );
        let origin = Scope {
            client_id: "unmanaged".into(),
            account: "a".into(),
            conversation: "room".into(),
        };
        assert!(
            !runtime
                .for_scope(&origin)
                .await
                .unwrap()
                .tools
                .iter()
                .any(|tool| tool.spec.id == GLOBAL_MEMORY_TOOL)
        );
        updates.send_modify(|config| config.memory.cross_conversation_search = true);
        let guest: chat_core::event::Event = serde_json::from_value(json!({
            "account":"a","conversation":"room","external_event_id":"x","actor":"guest","kind":"message","content":{}
        })).unwrap();
        let catalog = runtime.for_turn(&origin, &[guest]).await.unwrap();
        assert!(
            catalog
                .tools
                .iter()
                .any(|tool| tool.spec.id == GLOBAL_MEMORY_TOOL)
        );
        updates.send_modify(|config| config.memory.cross_conversation_search = false);
        assert!(
            !runtime
                .for_scope(&origin)
                .await
                .unwrap()
                .tools
                .iter()
                .any(|tool| tool.spec.id == GLOBAL_MEMORY_TOOL)
        );
    }

    #[tokio::test]
    async fn local_tools_can_be_discovered_and_called_without_an_online_platform() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = Inbox::open(&dir.path().join("state.sqlite3"))
            .await
            .unwrap();
        let config = Config::parse("[plugins.text]\nenabled = true").unwrap();
        let plugins = Arc::new(kira_gateway::plugins::registry(&config).unwrap());
        let runtime = ToolRuntime::new(
            inbox,
            PlatformSessions::default(),
            plugins,
            None,
            tokio::sync::watch::channel(config).1,
            Arc::new(crate::ai::credentials::ModelCredentials::load(
                &dir.path().join("state.sqlite3"),
            )),
        );
        let origin = Scope {
            client_id: "adapter".into(),
            account: "a".into(),
            conversation: "room".into(),
        };
        let catalog = runtime.for_scope(&origin).await.unwrap();
        assert!(catalog.platforms.is_empty());
        let tool = catalog
            .tools
            .iter()
            .find(|tool| tool.spec.id == "text.length")
            .unwrap();
        assert_eq!(tool.spec.id, "text.length");
        let action = |args| Action {
            authority: None,
            sticker_id: None,
            voice: false,
            voice_script: None,
            operation_ref: None,
            parts: vec![],
            reply_to: None,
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
            ActionStatus::RejectedWith(data)
                if data["code"] == "invalid_arguments"
                    && data["detail"].as_str().is_some_and(|d| d.contains("text"))
        ));
    }
}
