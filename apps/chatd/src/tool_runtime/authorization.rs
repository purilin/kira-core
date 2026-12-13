//! Checks at discovery, dispatch and when handing results back to the model.
use super::{CatalogTool, ToolRuntime, Workspace};
use chat_core::{catalog::Scope, permissions::Role, turn::Action};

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

/// Apply the same operation and dependency checks before discovery, dispatch and result reuse.
fn local_allowed(
    config: &chat_core::config::Config,
    client: &str,
    role: Role,
    tool: &str,
    direct: bool,
) -> bool {
    let policy = &config.permissions.internal;
    let role = policy.effective_role(client, role);
    let allows = |name| policy.allows(client, role, name);
    let options = &config.tools;
    if !allows(tool) {
        return false;
    }
    if tool.starts_with("workspace.")
        && (!config.workspace.enabled || role < options.workspace_min_role)
    {
        return false;
    }
    match tool {
        "intent_manage" | "intent_read" => {
            direct && options.background_tasks && role >= options.background_min_role
        }
        "audio_transcribe" => {
            direct
                && role == Role::Admin
                && options.transcription_enabled
                && config.workspace.enabled
                && allows("workspace.read")
        }
        "mcp_list" | "mcp_call" => {
            direct
                && role == Role::Admin
                && !options.mcp_url.is_empty()
                && !options.mcp_tools.is_empty()
        }
        "runtime_status" => direct && role == Role::Admin,
        "web_search" => options.web_search_enabled,
        crate::web_fetch::TOOL => options.web_fetch_enabled && role >= options.web_fetch_min_role,
        "workspace.overwrite" => {
            direct
                && options.workspace_overwrite
                && role == Role::Admin
                && allows("workspace.write")
        }
        "workspace.document" => allows("workspace.read"),
        "workspace.image" => allows("workspace.read") && allows("workspace.write"),
        "workspace.search" => allows("workspace.read") && allows("workspace.list"),
        Workspace::COMMAND | Workspace::EXEC | Workspace::ORGANIZE => {
            direct
                && options.workspace_commands
                && role >= options.command_min_role
                && role >= Role::User
                && allows("workspace.read")
                && (tool == Workspace::COMMAND || allows("workspace.list"))
                && (tool != Workspace::ORGANIZE
                    || (options.workspace_organize
                        && role >= options.organize_min_role
                        && allows("workspace.mkdir")
                        && allows("workspace.write")))
        }
        _ => true,
    }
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
                crate::platforms::authorization::Check {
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
                    let check = || crate::platforms::authorization::Check {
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

    pub(super) fn image_allowed(&self, client: &str, role: chat_core::permissions::Role) -> bool {
        let config = self.settings.borrow();
        config.image_generation.available()
            && config.permissions.internal.effective_role(client, role)
                >= config.image_generation.min_role
    }

    pub(super) async fn authorize_action(&self, action: &mut Action) -> bool {
        use crate::platforms::authorization::Check;
        use chat_core::permissions::{ActionAuthorization, Mode, Role};
        let target = action.target();
        let origin = action.origin.as_ref().unwrap_or(&target).clone();
        let internal =
            target.client_id.starts_with("host:") || target.client_id.starts_with("plugin:");
        let policy = self.settings.borrow().permissions.internal.clone();
        let tool = action.tool.as_deref().unwrap_or("message.send");
        let drawing = target.client_id == crate::image_generation::TARGET;
        let chat_reference = drawing
            && action
                .arguments
                .as_ref()
                .is_some_and(|args| args.get("image_id").is_some());
        let transfer = if chat_reference {
            Some(("media.fetch", "image_open"))
        } else {
            transfer_permissions(&target.client_id, tool)
        };
        let actual_target = if transfer.is_some() { &origin } else { &target };
        let platform_operation = transfer.map_or(tool, |(operation, _)| operation);
        let (Ok(origin_managed), Ok(target_managed)) = (
            self.inbox.adapter_roles_required(&origin.client_id).await,
            self.inbox
                .adapter_roles_required(&actual_target.client_id)
                .await,
        ) else {
            return false;
        };
        // A queued reply may outlive its original platform connection.
        if action.tool.is_none() && (action.voice || action.sticker_id.is_some()) {
            let caps = self.platforms.reply_media(&target).await;
            action.voice &= caps.voice;
            if !caps.stickers {
                action.sticker_id = None;
            }
        }
        if action.voice && !target_managed && !self.speech_role(&target.client_id, Role::Guest) {
            action.voice = false;
        }
        if !drawing
            && !matches!(
                target.client_id.as_str(),
                Workspace::TARGET
                    | chat_core::inbox::behavior::TARGET
                    | super::integrations::TARGET
                    | crate::web_fetch::TARGET
                    | "host:search"
                    | "host:status"
            )
            && !origin_managed
            && !target_managed
            && (!internal || policy.mode == Mode::Legacy)
        {
            return true;
        }
        if !internal && origin != *actual_target {
            let granted = if origin_managed && target_managed {
                self.platforms.route_is_open(&origin, actual_target).await
            } else {
                matches!(
                    self.inbox.tool_allowed(&origin, actual_target, tool).await,
                    Ok(true)
                )
            };
            if !granted {
                return false;
            }
        }
        let Ok(actors) = self.inbox.action_actors(action.action_id).await else {
            return false;
        };
        if actors.len() > 32 {
            return false;
        }
        let query = |operation: &str| Check {
            origin: origin.clone(),
            actors: actors.clone(),
            // A host tool has no platform destination. The adapter can only
            // attest to the actors in the original platform conversation.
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
        let origin_role = if origin_managed && (internal || origin != *actual_target) {
            let operation = if internal {
                "core.role"
            } else {
                platform_operation
            };
            let Some(result) = self.platforms.check(&origin, query(operation)).await else {
                return false;
            };
            if !result.allowed {
                return false;
            }
            result.role
        } else {
            Role::Guest
        };
        if drawing {
            if tool != crate::image_generation::TOOL
                || !self.image_allowed(&origin.client_id, origin_role)
                || (action
                    .arguments
                    .as_ref()
                    .is_some_and(|args| args.get("reference_path").is_some())
                    && !self.local_allowed(&origin.client_id, origin_role, "workspace.read", false))
            {
                return false;
            }
            if !chat_reference {
                return true;
            }
            if !policy.allows(&origin.client_id, origin_role, "image_open") {
                return false;
            }
            // Continue through the adapter's media.fetch check and bind its revision.
        }
        let overwrite = target.client_id == Workspace::TARGET
            && tool == "workspace.write"
            && action
                .arguments
                .as_ref()
                .is_some_and(|v| v["create_only"] == false);
        if target.client_id == super::integrations::TARGET
            && !super::integrations::same_service(&self.settings.borrow().tools, action)
        {
            return false;
        }
        let direct = !(overwrite
            || matches!(
                tool,
                "intent_read"
                    | "intent_manage"
                    | "runtime_status"
                    | "audio_transcribe"
                    | "mcp_list"
                    | "mcp_call"
            )
            || matches!(
                tool,
                Workspace::COMMAND | Workspace::EXEC | Workspace::ORGANIZE
            ))
            || matches!(
                self.inbox.action_is_private(action.action_id).await,
                Ok(true)
            );
        if internal
            && !drawing
            && ((tool == "intent_manage"
                && action.arguments.as_ref().is_some_and(|args| {
                    if args["url"].is_string() {
                        let browse = self.settings.borrow().tools.web_browse;
                        !browse
                            || !self.local_allowed(
                                &origin.client_id,
                                origin_role,
                                "web_fetch",
                                direct,
                            )
                    } else {
                        args["kind"] == "research"
                            && (!self.search_configured()
                                || !self.local_allowed(
                                    &origin.client_id,
                                    origin_role,
                                    "web_search",
                                    direct,
                                ))
                    }
                }))
                || !self.local_allowed(&origin.client_id, origin_role, tool, direct)
                || (overwrite
                    && !self.local_allowed(
                        &origin.client_id,
                        origin_role,
                        "workspace.overwrite",
                        direct,
                    ))
                || transfer.is_some_and(|(_, permission)| {
                    !policy.allows(&origin.client_id, origin_role, permission)
                }))
        {
            return false;
        }
        if target_managed {
            let Some(min) = self
                .platforms
                .minimum(actual_target, platform_operation)
                .await
            else {
                return false;
            };
            let Some(result) = self
                .platforms
                .check(actual_target, query(platform_operation))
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
                origin,
                actors,
                revision: result.revision,
            });
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platforms::{
        PlatformSessions, Session,
        authorization::{Decision, Query},
    };
    use chat_core::{
        catalog::Catalog, config::Config, event::Event, inbox::Inbox, turn::CatalogProvider,
    };
    use serde_json::json;
    use std::sync::Arc;
    use tokio::sync::{mpsc, oneshot, watch};

    #[test]
    fn external_services_require_private_admin_and_explicit_configuration() {
        let mut c = Config::default();
        let tools = ["audio_transcribe", "mcp_list", "mcp_call"];
        for t in tools {
            assert!(!local_allowed(&c, "a", Role::Admin, t, true));
        }
        c.workspace.enabled = true;
        c.tools.transcription_enabled = true;
        c.tools.mcp_url = "https://example.org/mcp".into();
        c.tools.mcp_tools = vec!["forecast".into()];
        for t in tools {
            assert!(local_allowed(&c, "a", Role::Admin, t, true));
            assert!(!local_allowed(&c, "a", Role::Admin, t, false));
            assert!(!local_allowed(&c, "a", Role::User, t, true));
        }
        for url in [
            "http://example.org",
            "https://token@example.org",
            "https://example.org/mcp?token=x",
            "file:///tmp/test",
        ] {
            assert!(Config::parse(&format!("[tools]\nmcp_url={url:?}")).is_err());
        }
        assert!(Config::parse("[tools]\nmcp_url='http://127.0.0.1:8091/mcp'").is_ok());
    }

    #[test]
    fn local_tools_enforce_switches_roles_and_dependencies() {
        let mut c = Config::default();
        c.workspace.enabled = true;
        assert!(!local_allowed(
            &c,
            "a",
            Role::Admin,
            Workspace::COMMAND,
            true
        ));
        assert!(!local_allowed(&c, "a", Role::Admin, "web_fetch", true));
        c.tools.workspace_commands = true;
        c.tools.web_fetch_enabled = true;
        assert!(!local_allowed(&c, "a", Role::Guest, "web_fetch", true));
        assert!(local_allowed(&c, "a", Role::User, "web_fetch", true));
        assert!(!local_allowed(
            &c,
            "a",
            Role::User,
            Workspace::COMMAND,
            true
        ));
        assert!(!local_allowed(
            &c,
            "a",
            Role::Admin,
            Workspace::COMMAND,
            false
        ));
        assert!(local_allowed(
            &c,
            "a",
            Role::Admin,
            Workspace::COMMAND,
            true
        ));
        c.permissions.internal.mode = chat_core::permissions::Mode::Roles;
        for tool in [Workspace::COMMAND, "workspace.search", "workspace.list"] {
            c.permissions
                .internal
                .min_role
                .insert(tool.into(), Role::User);
        }
        c.permissions
            .internal
            .trusted_role_ceiling
            .insert("a".into(), Role::User);
        assert!(!local_allowed(
            &c,
            "a",
            Role::Admin,
            "workspace.search",
            true
        ));
        c.permissions
            .internal
            .min_role
            .insert("workspace.read".into(), Role::User);
        assert!(local_allowed(
            &c,
            "a",
            Role::Admin,
            "workspace.search",
            true
        ));
        assert!(!local_allowed(
            &c,
            "a",
            Role::Admin,
            Workspace::COMMAND,
            true
        ));
    }

    #[test]
    fn terminal_write_requires_separate_consent_and_effective_role() {
        let mut c = Config::default();
        assert!(!local_allowed(
            &c,
            "a",
            Role::Admin,
            "workspace.overwrite",
            true
        ));
        c.tools.workspace_overwrite = true;
        assert!(!local_allowed(
            &c,
            "a",
            Role::User,
            "workspace.overwrite",
            true
        ));
        assert!(!local_allowed(
            &c,
            "a",
            Role::Admin,
            "workspace.overwrite",
            false
        ));
        assert!(local_allowed(
            &c,
            "a",
            Role::Admin,
            "workspace.overwrite",
            true
        ));
        c.tools.command_min_role = Role::User;
        assert!(!local_allowed(&c, "a", Role::Admin, Workspace::EXEC, true));
        c.tools.workspace_commands = true;
        assert!(!local_allowed(&c, "a", Role::Guest, Workspace::EXEC, true));
        assert!(local_allowed(&c, "a", Role::User, Workspace::EXEC, true));
        assert!(!local_allowed(
            &c,
            "a",
            Role::Admin,
            Workspace::ORGANIZE,
            true
        ));
        c.tools.workspace_organize = true;
        assert!(!local_allowed(
            &c,
            "a",
            Role::User,
            Workspace::ORGANIZE,
            true
        ));
        assert!(!local_allowed(
            &c,
            "a",
            Role::Admin,
            Workspace::ORGANIZE,
            false
        ));
        assert!(local_allowed(
            &c,
            "a",
            Role::Admin,
            Workspace::ORGANIZE,
            true
        ));
        c.permissions.internal.mode = chat_core::permissions::Mode::Roles;
        c.permissions
            .internal
            .trusted_role_ceiling
            .insert("a".into(), Role::Admin);
        for tool in [
            Workspace::EXEC,
            Workspace::ORGANIZE,
            "workspace.read",
            "workspace.list",
            "workspace.mkdir",
        ] {
            c.permissions
                .internal
                .min_role
                .insert(tool.into(), Role::User);
        }
        assert!(local_allowed(&c, "a", Role::User, Workspace::EXEC, true));
        assert!(!local_allowed(
            &c,
            "a",
            Role::Admin,
            Workspace::ORGANIZE,
            true
        ));
        c.permissions
            .internal
            .min_role
            .insert("workspace.write".into(), Role::User);
        assert!(local_allowed(
            &c,
            "a",
            Role::Admin,
            Workspace::ORGANIZE,
            true
        ));
        assert!(Config::parse("[tools]\norganize_min_role='guest'").is_err());
    }

    fn session(label: &str) -> (Session, mpsc::Receiver<Query>) {
        let (queries, receive) = mpsc::channel(16);
        let auth = serde_json::from_value(json!({
            "version":1,"revision":"r1","standard":{"file.upload":"user","message.send":"user"}
        }))
        .unwrap();
        (
            Session {
                id: uuid::Uuid::new_v4(),
                replaced: oneshot::channel().0,
                actions: mpsc::channel(1).0,
                media: Default::default(),
                media_requests: mpsc::channel(1).0,
                file_upload: true,
                message_send: false,
                reply_media: Default::default(),
                actor_scope: Default::default(),
                turn_status: None,
                processing: None,
                label: label.into(),
                accounts: ["bot".into()].into(),
                capabilities: Default::default(),
                authorization: Some((auth, queries)),
                config: None,
                conversation_guidance: Default::default(),
            },
            receive,
        )
    }

    #[tokio::test]
    async fn terminal_round_trip_rechecks_the_authenticated_role_before_mutation() {
        use chat_core::{
            model::{ModelDriver, ModelRequest, ModelStep, RequestedCall},
            turn::{run_outbox_once, run_with_catalog},
        };
        struct Driver;
        impl ModelDriver for Driver {
            async fn step(&self, _: &Event) -> Result<ModelStep, String> {
                unreachable!()
            }
            async fn complete(&self, request: &ModelRequest<'_>) -> Result<ModelStep, String> {
                if let Some(step) = request.exchanges.last() {
                    assert_eq!(step.results[0]["data"]["stdout"], "a\nb\n");
                    assert_ne!(step.results[1]["status"], "succeeded");
                    return Ok(ModelStep::default());
                }
                let call = |id: &str, name: &str, args| {
                    assert!(
                        request.tools.iter().any(|tool| tool.name == name),
                        "missing {name}"
                    );
                    RequestedCall {
                        id: Some(id.into()),
                        name: name.into(),
                        arguments: Some(args),
                    }
                };
                Ok(ModelStep {
                    calls: vec![
                        call(
                            "read",
                            "workspace_exec",
                            json!({"command":"cat test.txt | sort | uniq"}),
                        ),
                        call(
                            "move",
                            "workspace_organize",
                            json!({"command":"mv","source":"test.txt","path":"moved.txt"}),
                        ),
                    ],
                    ..Default::default()
                })
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("state.db");
        let inbox = Inbox::open(&database).await.unwrap();
        inbox.issue("source", "source", "test").await.unwrap();
        inbox.require_adapter_roles("source").await.unwrap();
        let ws = Arc::new(Workspace::open(&dir.path().join("files")).unwrap());
        ws.stage_attachment("test.txt", b"b\na\na\n")
            .unwrap()
            .publish_new()
            .unwrap();
        let platforms = PlatformSessions::default();
        let (session, mut queries) = session("source");
        platforms.register("source".into(), session).await;
        let config = Config::parse(
            "[tools]\nworkspace_commands=true\nworkspace_organize=true\ncommand_min_role='user'",
        )
        .unwrap();
        let runtime = ToolRuntime::new(
            inbox.clone(),
            platforms,
            Default::default(),
            Some(ws.clone()),
            watch::channel(config.clone()).1,
            Arc::new(crate::model_credentials::ModelCredentials::load(&database)),
        );
        let input=serde_json::from_value(json!({
            "account":"bot","conversation":"dm","conversation_kind":"direct","actor":"speaker","external_event_id":"one",
            "kind":"message","hint":"wake","delivery":"immediate","content":{"text":"用终端排序去重并移动文件 test.txt"},
            "authz":{"role":"admin","revision":"r1"}
        })).unwrap();
        inbox.publish("source", &input).await.unwrap();
        // The event was received as admin, but live checks allow only reads.
        let respond = tokio::spawn(async move {
            while let Some(query) = queries.recv().await {
                assert_eq!(query.check.operation, "core.role");
                assert_eq!(query.check.target, query.check.origin);
                assert!(query.check.arguments.is_none());
                assert_eq!(query.check.actors, ["speaker"]);
                let _ = query.reply.send(Decision {
                    role: Role::User,
                    allowed: true,
                    revision: "r1".into(),
                });
            }
        });
        let run = || {
            run_with_catalog(
                &inbox,
                &Driver,
                &config.budget,
                (&config.turn, &config.attention),
                ("2026-12-12", false),
                &runtime,
                |a| runtime.dispatch(a),
            )
        };
        run().await.unwrap();
        for _ in 0..2 {
            assert!(
                run_outbox_once(&inbox, &runtime, &config.attention, |a| runtime.dispatch(a))
                    .await
                    .unwrap()
            );
        }
        run().await.unwrap();
        assert!(ws.open_file("test.txt").is_ok());
        assert!(ws.open_file("moved.txt").is_err());
        drop(runtime);
        respond.await.unwrap();
    }

    #[tokio::test]
    async fn visibility_checks_both_sides_of_transfers_and_batches_internal_role_lookups() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let inbox = Inbox::open(&path).await.unwrap();
        inbox.issue("source", "source", "test").await.unwrap();
        inbox.require_adapter_roles("source").await.unwrap();
        let (session, mut queries) = session("source");
        let session_id = session.id;
        let platforms = PlatformSessions::default();
        platforms.register("source".into(), session).await;
        let config = Config::parse(
            r#"
            [permissions.internal]
            mode="roles"
            [permissions.internal.trusted_role_ceiling]
            source="admin"
            [permissions.internal.min_role]
            "workspace.upload"="guest"
            "workspace.save_attachment"="guest"
            "workspace.write"="guest"
            memory_manage="user"
            contact_remember="admin"
            attention_focus="guest"
        "#,
        )
        .unwrap();
        let (update, settings) = watch::channel(config);
        let runtime = ToolRuntime::new(
            inbox,
            platforms,
            Default::default(),
            Some(Arc::new(Workspace::open(dir.path()).unwrap())),
            settings,
            Arc::new(crate::model_credentials::ModelCredentials::load(&path)),
        );
        let origin = Scope {
            client_id: "source".into(),
            account: "bot".into(),
            conversation: "dm".into(),
        };
        let event = |role| {
            serde_json::from_value::<Event>(json!({
                "account":"bot","conversation":"dm","actor":"speaker","external_event_id":"one",
                "kind":"message","content":{},"authz":{"role":role,"revision":"r1"}
            }))
            .unwrap()
        };
        let admin = [event("admin")];
        let has_upload = |catalog: Catalog| {
            catalog
                .tools
                .iter()
                .any(|tool| tool.spec.id == Workspace::UPLOAD)
        };
        assert!(
            !runtime
                .permits_builtin(&origin, &admin, "message_send")
                .await
        );
        assert!(
            !runtime
                .for_scope(&origin)
                .await
                .unwrap()
                .tools
                .iter()
                .any(|tool| tool.spec.id == Workspace::SAVE_ATTACHMENT)
        );
        runtime
            .platforms
            .current("source", session_id)
            .await
            .unwrap()
            .media
            .attachments = true;
        let local = runtime.for_scope(&origin).await.unwrap();
        let matches = local
            .find(None, None, None, None, chat_core::catalog::ATTACHMENT_SAVE)
            .collect::<Vec<_>>();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].spec.id, Workspace::SAVE_ATTACHMENT);
        let restricted = runtime.for_turn(&origin, &admin).await.unwrap();
        assert!(
            !restricted
                .tools
                .iter()
                .any(|tool| tool.spec.id == Workspace::SAVE_ATTACHMENT)
        );
        assert!(!has_upload(restricted));
        update.send_modify(|config| {
            config
                .permissions
                .internal
                .min_role
                .insert("workspace.read".into(), Role::Guest);
        });
        assert!(has_upload(runtime.for_turn(&origin, &admin).await.unwrap()));
        assert!(!has_upload(
            runtime
                .for_turn(&origin, &[event("admin"), event("guest")])
                .await
                .unwrap()
        ));
        let answer = async {
            let query = queries.recv().await.unwrap();
            assert_eq!(query.check.operation, "core.role");
            assert_eq!(query.check.target, query.check.origin);
            assert!(query.check.arguments.is_none());
            assert_eq!(query.check.actors, ["speaker"]);
            assert!(
                query
                    .reply
                    .send(Decision {
                        role: Role::User,
                        allowed: true,
                        revision: "r1".into()
                    })
                    .is_ok()
            );
        };
        let (allowed, _) = tokio::join!(
            runtime.permitted_internal(
                &origin,
                &admin,
                &["memory_manage", "contact_remember", "attention_focus"]
            ),
            answer
        );
        assert_eq!(allowed, ["memory_manage", "attention_focus"]);
        assert!(queries.try_recv().is_err());
        // A current guest claim beats any prior private-chat role. Stale claims
        // require the authenticated session to decide for the current actors.
        assert_eq!(
            runtime.reported_role(&origin, &[event("guest")]).await,
            Role::Guest
        );
        let mut stale = event("admin");
        stale.conversation_options.authz.as_mut().unwrap().revision = "expired".into();
        let refresh = async {
            let query = queries.recv().await.unwrap();
            assert_eq!(query.check.operation, "core.role");
            assert_eq!(query.check.target, query.check.origin);
            assert!(query.check.arguments.is_none());
            assert_eq!(query.check.origin, origin);
            assert_eq!(query.check.actors, ["speaker"]);
            assert!(
                query
                    .reply
                    .send(Decision {
                        role: Role::User,
                        allowed: true,
                        revision: "r1".into()
                    })
                    .is_ok()
            );
        };
        let events = [stale];
        let (role, _) = tokio::join!(runtime.reported_role(&origin, &events), refresh);
        assert_eq!(role, Role::User);
        runtime
            .platforms
            .current("source", session_id)
            .await
            .unwrap()
            .file_upload = false;
        let catalog = runtime.for_turn(&origin, &admin).await.unwrap();
        assert_eq!(catalog.blocked["workspace_upload"], "platform_unsupported");
        assert!(!has_upload(catalog));
    }

    #[tokio::test]
    async fn cross_platform_counts_require_a_visible_operation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let inbox = Inbox::open(&path).await.unwrap();
        let platforms = PlatformSessions::default();
        let origin = Scope {
            client_id: "source".into(),
            account: "bot".into(),
            conversation: "dm".into(),
        };
        let target = Scope {
            client_id: "target".into(),
            account: "bot".into(),
            conversation: "other".into(),
        };
        let (mut source, mut origin_queries) = session("source");
        source
            .authorization
            .as_mut()
            .unwrap()
            .0
            .routes
            .push(target.clone());
        let (mut dest, mut target_queries) = session("target");
        for name in ["feed.read", "poll.read"] {
            dest.capabilities.insert(name.into(),serde_json::from_value(json!({
                "id":name,"category":"read","description":"read","effect":"read","min_role":"user",
                "input_schema":{"type":"object"},"output_schema":{"type":"object"}
            })).unwrap());
        }
        for (name, session) in [("source", source), ("target", dest)] {
            inbox.issue(name, name, name).await.unwrap();
            inbox.require_adapter_roles(name).await.unwrap();
            platforms.register(name.into(), session).await;
        }
        let runtime = ToolRuntime::new(
            inbox,
            platforms,
            Default::default(),
            None,
            watch::channel(Config::default()).1,
            Arc::new(crate::model_credentials::ModelCredentials::load(&path)),
        );
        for allow in [false, true] {
            let respond = async {
                // Both queries should arrive without waiting for the other's result.
                let a = origin_queries.recv().await.unwrap();
                let b = origin_queries.recv().await.unwrap();
                for query in [b, a] {
                    assert!(
                        query
                            .reply
                            .send(Decision {
                                role: Role::User,
                                allowed: true,
                                revision: "r1".into()
                            })
                            .is_ok()
                    );
                }
                for _ in 0..2 {
                    let query = target_queries.recv().await.unwrap();
                    assert!(
                        query
                            .reply
                            .send(Decision {
                                role: Role::User,
                                allowed: allow && query.check.operation == "poll.read",
                                revision: "r1".into()
                            })
                            .is_ok()
                    );
                }
            };
            let (catalog, _) = tokio::time::timeout(std::time::Duration::from_secs(4), async {
                tokio::join!(runtime.for_turn(&origin, &[]), respond)
            })
            .await
            .unwrap();
            let catalog = catalog.unwrap();
            assert_eq!(
                catalog
                    .tools
                    .iter()
                    .filter(|tool| tool.target == target)
                    .count(),
                usize::from(allow)
            );
            assert_eq!(catalog.activity.len(), usize::from(allow));
        }
    }
}
