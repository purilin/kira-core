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
    let mcp_tools = ["mcp_list", "mcp_call"];
    for t in ["audio_transcribe", "mcp_list", "mcp_call"] {
        assert!(!local_allowed(&c, "a", Role::Admin, t, true));
    }
    c.workspace.enabled = true;
    c.tools.transcription_enabled = true;
    c.tools.mcp_url = "https://example.org/mcp".into();
    c.tools.mcp_tools = vec!["forecast".into()];
    for t in mcp_tools {
        assert!(local_allowed(&c, "a", Role::Admin, t, true));
        assert!(!local_allowed(&c, "a", Role::Admin, t, false));
        assert!(!local_allowed(&c, "a", Role::User, t, true));
    }
    assert!(local_allowed(&c, "a", Role::Admin, "audio_transcribe", true));
    assert!(local_allowed(&c, "a", Role::Admin, "audio_transcribe", false));
    assert!(local_allowed(&c, "a", Role::User, "audio_transcribe", false));
    assert!(local_allowed(&c, "a", Role::Admin, "runtime_status", false));
    assert!(!local_allowed(&c, "a", Role::User, "runtime_status", true));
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
    assert!(!local_allowed(&c, "a", Role::Admin, "web_fetch", true));
    c.tools.web_fetch_enabled = true;
    assert!(!local_allowed(&c, "a", Role::Guest, "web_fetch", true));
    assert!(local_allowed(&c, "a", Role::User, "web_fetch", true));
    c.permissions.internal.mode = chat_core::permissions::Mode::Roles;
    for tool in ["workspace.search", "workspace.list"] {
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
        Arc::new(crate::ai::credentials::ModelCredentials::load(&path)),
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
        dest.capabilities.insert(
            name.into(),
            serde_json::from_value(json!({
                "id":name,"category":"read","description":"read","effect":"read","min_role":"user",
                "input_schema":{"type":"object"},"output_schema":{"type":"object"}
            }))
            .unwrap(),
        );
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
        Arc::new(crate::ai::credentials::ModelCredentials::load(&path)),
    );
    for allow in [false, true] {
        let respond = async {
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
