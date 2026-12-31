//! Single-layer authorization checks at discovery, dispatch, and result reuse.
use super::{CatalogTool, ToolRuntime, Workspace, registry};
use crate::platforms::authorization::Check;
use chat_core::{
    catalog::Scope,
    permissions::{ActionAuthorization, Mode, Role},
    turn::Action,
};

#[cfg(test)]
#[path = "authorization_tests.rs"]
mod tests;

/// Both sides of a file transfer must be allowed. Use the same mapping for
/// catalog filtering and for the live permission check at dispatch.
pub(super) fn transfer_permissions(
    client: &str,
    tool: &str,
) -> Option<(&'static str, &'static str)> {
    match (client, tool) {
        (Workspace::TARGET, Workspace::UPLOAD) => {
            Some((crate::platforms::FILE_UPLOAD, "workspace.read"))
        }
        (Workspace::TARGET, Workspace::SAVE_ATTACHMENT) => Some(("media.fetch", "workspace.write")),
        _ => None,
    }
}

fn actors(events: &[chat_core::event::Event]) -> Vec<String> {
    let mut actors: Vec<_> = events.iter().map(|event| event.actor.clone()).collect();
    actors.sort_unstable();
    actors.dedup();
    actors
}

/// Apply the unified host tool policy before discovery, dispatch, and result reuse.
pub(super) fn local_allowed(
    config: &chat_core::config::Config,
    client: &str,
    role: Role,
    tool: &str,
    direct: bool,
) -> bool {
    registry::evaluate_host_policy(config, client, role, tool, direct)
}

fn is_internal_target(client_id: &str) -> bool {
    client_id.starts_with("host:") || client_id.starts_with("plugin:")
}

fn is_policy_managed_host(client_id: &str) -> bool {
    matches!(
        client_id,
        Workspace::TARGET
            | chat_core::inbox::behavior::TARGET
            | super::integrations::TARGET
            | crate::web_fetch::TARGET
            | super::SEARCH_TARGET
            | super::STATUS_TARGET
    )
}

impl ToolRuntime {
    pub(super) fn local_allowed(&self, client: &str, role: Role, tool: &str, direct: bool) -> bool {
        local_allowed(&self.settings.borrow(), client, role, tool, direct)
    }

    /// A stale stamp is not a grant. Ask the authenticated adapter for this
    /// account and these actors again, never reuse another room's privileges.
    pub(super) async fn reported_role(
        &self,
        scope: &Scope,
        events: &[chat_core::event::Event],
    ) -> Role {
        let Some(revision) = self.platforms.role_revision(scope).await else {
            return Role::Guest;
        };
        if events.is_empty() {
            return Role::Guest;
        }
        let mut role = Role::Admin;
        for event in events {
            let Some(auth) = event
                .conversation_options
                .authz
                .as_ref()
                .filter(|v| v.revision == revision)
            else {
                return self
                    .builtin_role(scope, events, true, false)
                    .await
                    .unwrap_or_default();
            };
            role = role.min(auth.role);
        }
        role
    }

    pub(super) async fn builtin_role(
        &self,
        scope: &Scope,
        events: &[chat_core::event::Event],
        managed: bool,
        image: bool,
    ) -> Option<Role> {
        if !managed {
            return Some(Role::Guest);
        }
        let operation = if image { "media.fetch" } else { "core.role" };
        if image {
            self.platforms.minimum(scope, operation).await?;
        }
        let decision = self
            .platforms
            .check(
                scope,
                Check {
                    origin: scope.clone(),
                    actors: actors(events),
                    target: scope.clone(),
                    operation: operation.into(),
                    arguments: None,
                    action_id: None,
                },
            )
            .await?;
        if !decision.allowed
            || (image && decision.role < self.platforms.minimum(scope, operation).await?)
        {
            return None;
        }
        Some(decision.role)
    }

    /// Check a bounded number of routed operations concurrently. A slow
    /// destination must not stall local chat for a timeout per capability.
    pub(super) async fn visible_routes(
        &self,
        scope: &Scope,
        events: &[chat_core::event::Event],
        managed: bool,
        tools: Vec<CatalogTool>,
    ) -> Vec<CatalogTool> {
        use futures_util::{StreamExt, stream};
        use tokio::time::{Duration, Instant, timeout_at};
        let actors = actors(events);
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut checks = stream::iter(tools)
            .map(|tool| {
                let actors = &actors;
                async move {
                    let min = tool.spec.min_role;
                    if managed
                        && min.is_some()
                        && !self.platforms.route_is_open(scope, &tool.target).await
                    {
                        return None;
                    }
                    let check = || Check {
                        origin: scope.clone(),
                        actors: actors.clone(),
                        target: tool.target.clone(),
                        operation: tool.spec.id.clone(),
                        arguments: None,
                        action_id: None,
                    };
                    if managed && !self.platforms.check(scope, check()).await?.allowed {
                        return None;
                    }
                    if let Some(min) = min {
                        let decision = self.platforms.check(&tool.target, check()).await?;
                        if !decision.allowed || decision.role < min {
                            return None;
                        }
                    }
                    Some(tool)
                }
            })
            .buffer_unordered(4);
        let mut visible = Vec::new();
        loop {
            match timeout_at(deadline, checks.next()).await {
                Ok(Some(Some(tool))) => visible.push(tool),
                Ok(Some(None)) => {}
                Ok(None) => break,
                Err(_) => {
                    tracing::warn!(
                        event = "catalog.route_check_timeout",
                        visible = visible.len()
                    );
                    break;
                }
            }
        }
        visible
    }

    pub(super) fn image_allowed(&self, client: &str, role: Role) -> bool {
        let config = self.settings.borrow();
        config.image_generation.available()
            && config.permissions.internal.effective_role(client, role)
                >= config.image_generation.min_role
    }

    /// Flat 4-phase action authorization:
    /// 1. Reply media capability degradation
    /// 2. Cross-platform route & origin role resolution
    /// 3. Single-layer host/drawing policy check (via `registry`)
    /// 4. Target platform role & revision binding
    pub(super) async fn authorize_action(&self, action: &mut Action) -> bool {
        let target = action.target();
        let origin = action.origin.as_ref().unwrap_or(&target).clone();
        let internal = is_internal_target(&target.client_id);
        let policy = self.settings.borrow().permissions.internal.clone();
        let tool = action.tool.as_deref().unwrap_or("message.send").to_owned();
        let drawing = target.client_id == crate::ai::image::TARGET;
        let chat_reference = drawing
            && action
                .arguments
                .as_ref()
                .is_some_and(crate::ai::image::has_chat_reference);
        let transfer = if chat_reference {
            Some(("media.fetch", "image_open"))
        } else {
            transfer_permissions(&target.client_id, &tool)
        };
        let actual_target = if transfer.is_some() { &origin } else { &target };
        let platform_operation = transfer.map_or(tool.as_str(), |(operation, _)| operation);

        let Ok((origin_managed, target_managed)) = self
            .inbox
            .route_roles_required(&origin.client_id, &actual_target.client_id)
            .await
        else {
            return false;
        };

        // Phase 1: degrade voice/stickers if the destination no longer supports them.
        self.degrade_reply_media(action, &target, target_managed)
            .await;

        // Fast path for legacy unmanaged non-host actions.
        if !drawing
            && !is_policy_managed_host(&target.client_id)
            && !origin_managed
            && !target_managed
            && (!internal || policy.mode == Mode::Legacy)
        {
            return true;
        }

        // Phase 2: cross-platform route gate & actor/role resolution.
        if !internal
            && origin != *actual_target
            && !self
                .route_permitted(&origin, actual_target, &tool, origin_managed, target_managed)
                .await
        {
            return false;
        }
        let Ok(actors) = self.inbox.action_actors(action.action_id).await else {
            return false;
        };
        if actors.len() > 32 {
            return false;
        }
        let make_check = |operation: &str| Check {
            origin: origin.clone(),
            actors: actors.clone(),
            target: if internal {
                origin.clone()
            } else {
                actual_target.clone()
            },
            operation: operation.into(),
            arguments: if action.tool.is_none() && (action.voice || action.sticker_id.is_some()) {
                Some(serde_json::json!({"voice":action.voice,"sticker_id":action.sticker_id}))
            } else {
                (!internal).then(|| action.arguments.clone()).flatten()
            },
            action_id: Some(action.action_id),
        };

        let Some(origin_role) = self
            .resolve_origin_role(
                &origin,
                actual_target,
                internal,
                origin_managed,
                platform_operation,
                &make_check,
            )
            .await
        else {
            return false;
        };

        // Phase 3: single-layer drawing or internal host policy check.
        if drawing {
            if !self.authorize_drawing(action, &origin, origin_role, chat_reference, &policy) {
                return false;
            }
            if !chat_reference {
                return true;
            }
        } else if internal
            && !self
                .authorize_internal_tool(action, &origin, &target, &tool, origin_role, transfer, &policy)
                .await
        {
            return false;
        }

        // Phase 4: target platform role & revision attestation.
        if target_managed {
            let target_check = make_check(platform_operation);
            return self
                .authorize_target_platform(
                    action,
                    &origin,
                    &target,
                    actual_target,
                    platform_operation,
                    chat_reference,
                    actors,
                    &policy,
                    target_check,
                )
                .await;
        }
        true
    }

    async fn degrade_reply_media(&self, action: &mut Action, target: &Scope, target_managed: bool) {
        if action.tool.is_none() && (action.voice || action.sticker_id.is_some()) {
            let caps = self.platforms.reply_media(target).await;
            action.voice &= caps.voice;
            if !caps.stickers {
                action.sticker_id = None;
            }
        }
        if action.voice && !target_managed && !self.speech_role(&target.client_id, Role::Guest) {
            action.voice = false;
        }
    }

    async fn route_permitted(
        &self,
        origin: &Scope,
        actual_target: &Scope,
        tool: &str,
        origin_managed: bool,
        target_managed: bool,
    ) -> bool {
        if origin_managed && target_managed {
            self.platforms.route_is_open(origin, actual_target).await
        } else {
            matches!(
                self.inbox.tool_allowed(origin, actual_target, tool).await,
                Ok(true)
            )
        }
    }

    async fn resolve_origin_role(
        &self,
        origin: &Scope,
        actual_target: &Scope,
        internal: bool,
        origin_managed: bool,
        platform_operation: &str,
        make_check: &impl Fn(&str) -> Check,
    ) -> Option<Role> {
        if !(origin_managed && (internal || origin != actual_target)) {
            return Some(Role::Guest);
        }
        let operation = if internal {
            "core.role"
        } else {
            platform_operation
        };
        let result = self.platforms.check(origin, make_check(operation)).await?;
        result.allowed.then_some(result.role)
    }

    fn authorize_drawing(
        &self,
        action: &Action,
        origin: &Scope,
        origin_role: Role,
        chat_reference: bool,
        policy: &chat_core::permissions::InternalPermissions,
    ) -> bool {
        let tool = action.tool.as_deref().unwrap_or_default();
        let workspace_paths = action
            .arguments
            .as_ref()
            .map(crate::ai::image::collect_reference_paths)
            .unwrap_or_default();
        if tool != crate::ai::image::TOOL
            || !self.image_allowed(&origin.client_id, origin_role)
            || workspace_paths
                .iter()
                .any(|p| Workspace::is_sessions_path(p))
            || (!workspace_paths.is_empty()
                && !self.local_allowed(&origin.client_id, origin_role, "workspace.read", false))
        {
            return false;
        }
        !chat_reference || policy.allows(&origin.client_id, origin_role, "image_open")
    }

    #[allow(clippy::too_many_arguments)]
    async fn authorize_internal_tool(
        &self,
        action: &Action,
        origin: &Scope,
        target: &Scope,
        tool: &str,
        origin_role: Role,
        transfer: Option<(&'static str, &'static str)>,
        policy: &chat_core::permissions::InternalPermissions,
    ) -> bool {
        if target.client_id == super::integrations::TARGET
            && !super::integrations::same_service(&self.settings.borrow().tools, action)
        {
            return false;
        }
        let args_ref = action.arguments.as_ref();
        let workspace_targets_sessions = target.client_id == Workspace::TARGET
            && args_ref.is_some_and(|v| {
                ["path", "from", "to", "destination"]
                    .iter()
                    .filter_map(|k| v.get(*k).and_then(serde_json::Value::as_str))
                    .any(Workspace::is_sessions_path)
            });
        if workspace_targets_sessions {
            return false;
        }
        let shared_write = target.client_id == Workspace::TARGET
            && args_ref.is_some_and(|v| match tool {
                "workspace.write"
                | "workspace.edit"
                | "workspace.archive"
                | "workspace.mkdir"
                | "workspace.save_attachment" => v["path"]
                    .as_str()
                    .is_some_and(|p| Workspace::is_shared_path(p) || Workspace::is_stickers_path(p)),
                "workspace.move" => [v["from"].as_str(), v["to"].as_str()]
                    .into_iter()
                    .flatten()
                    .any(|p| Workspace::is_shared_path(p) || Workspace::is_stickers_path(p)),
                "workspace.image" => v["destination"]
                    .as_str()
                    .is_some_and(|p| Workspace::is_shared_path(p) || Workspace::is_stickers_path(p)),
                _ => false,
            });
        let overwrite = target.client_id == Workspace::TARGET
            && tool == "workspace.write"
            && args_ref.is_some_and(|v| v["create_only"] == false);
        let needs_private = overwrite || shared_write || registry::is_direct_only(tool);
        let direct = !needs_private
            || matches!(
                self.inbox.action_is_private(action.action_id).await,
                Ok(true)
            );
        if tool == "intent_manage"
            && let Some(args) = action.arguments.as_ref()
        {
            if args["url"].is_string() {
                let browse = self.settings.borrow().tools.web_browse;
                if !browse || !self.local_allowed(&origin.client_id, origin_role, "web_fetch", direct)
                {
                    return false;
                }
            } else if args["kind"] == "research"
                && (!self.search_configured()
                    || !self.local_allowed(&origin.client_id, origin_role, "web_search", direct))
            {
                return false;
            }
        }
        if !self.local_allowed(&origin.client_id, origin_role, tool, direct) {
            return false;
        }
        if overwrite && !self.local_allowed(&origin.client_id, origin_role, "workspace.overwrite", direct)
        {
            return false;
        }
        if shared_write
            && !self.local_allowed(
                &origin.client_id,
                origin_role,
                "workspace.shared_write",
                direct,
            )
        {
            return false;
        }
        if let Some((_, permission)) = transfer
            && !policy.allows(&origin.client_id, origin_role, permission)
        {
            return false;
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    async fn authorize_target_platform(
        &self,
        action: &mut Action,
        origin: &Scope,
        target: &Scope,
        actual_target: &Scope,
        platform_operation: &str,
        chat_reference: bool,
        actors: Vec<String>,
        policy: &chat_core::permissions::InternalPermissions,
        target_check: Check,
    ) -> bool {
        let Some(min) = self
            .platforms
            .minimum(actual_target, platform_operation)
            .await
        else {
            return false;
        };
        let Some(result) = self
            .platforms
            .check(actual_target, target_check)
            .await
        else {
            return false;
        };
        if !result.allowed
            || result.role < min
            || (chat_reference && !policy.allows(&origin.client_id, result.role, "image_open"))
        {
            return false;
        }
        if action.voice && !self.speech_role(&target.client_id, result.role) {
            action.voice = false;
        }
        action.authority = Some(ActionAuthorization {
            origin: origin.clone(),
            actors,
            revision: result.revision,
        });
        true
    }
}
