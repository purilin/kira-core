use chat_core::{
    catalog::{Catalog, Scope},
    config::{Attention, Budget, Turn},
    event::{ConversationKind, Event, Hint},
    inbox::Inbox,
    model::{ModelDriver, ModelRequest, ModelStep, RequestedCall},
    turn::{ActionStatus, CatalogProvider, TurnOutcome, run_with_catalog},
};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Allowed;

impl CatalogProvider for Allowed {
    async fn for_scope(&self, _: &Scope) -> Result<Catalog, String> {
        Ok(Catalog::default())
    }

    fn contact_person(&self, scope: &Scope) -> Option<String> {
        (scope.conversation == "original").then(|| "a".into())
    }
}

#[derive(Default)]
struct Script(AtomicUsize);

impl ModelDriver for Script {
    async fn step(&self, _: &Event) -> Result<ModelStep, String> {
        unreachable!()
    }

    async fn complete(&self, request: &ModelRequest<'_>) -> Result<ModelStep, String> {
        self.0.fetch_add(1, Ordering::Relaxed);
        let id = request.context.trigger.external_event_id.as_str();
        let allowed = !matches!(id, "group" | "unknown" | "elsewhere");
        for name in ["contact_remember", "contact_preference"] {
            assert_eq!(request.tools.iter().any(|t| t.name == name), allowed);
        }
        let thoughts: Vec<_> = request
            .context
            .history
            .iter()
            .filter(|item| item.role == "private_thought")
            .collect();
        if matches!(id, "return" | "later") {
            assert_eq!(thoughts.len(), 1);
            assert_eq!(thoughts[0].content["thought"], "Ask how the pottery went");
        } else {
            assert!(thoughts.is_empty());
        }
        let calls = if id == "first" {
            vec![
                (
                    "contact_relationship",
                    json!({"reason":"Explicitly asked me to check in","invited":true}),
                ),
                (
                    "contact_remember",
                    json!({"thought":"Ask how the pottery went","expires_in_hours":24}),
                ),
                ("contact_preference", json!({"action":"less_often"})),
                ("contact_preference", json!({"action":"snooze","hours":3})),
            ]
        } else if id == "group" {
            vec![("contact_preference", json!({"action":"mute"}))]
        } else {
            Vec::new()
        };
        Ok(ModelStep {
            calls: calls
                .into_iter()
                .enumerate()
                .map(|(n, (name, args))| RequestedCall {
                    id: Some(n.to_string()),
                    name: name.into(),
                    arguments: Some(args),
                })
                .collect(),
            ..Default::default()
        })
    }
}

#[tokio::test]
async fn silent_turn_preserves_thought_for_next_private_reply() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.sqlite");
    let inbox = Inbox::open(&path).await.unwrap();
    let script = Script::default();
    let direct = Some(ConversationKind::Direct);
    for (id, room, kind) in [
        ("first", "original", direct),
        ("group", "original", Some(ConversationKind::Group)),
        ("unknown", "original", None),
        ("elsewhere", "another", direct),
        ("return", "original", direct),
        ("later", "original", direct),
    ] {
        let mut event: Event = serde_json::from_value(json!({
            "account":"account", "conversation":room, "actor":"user", "kind":"message",
            "external_event_id":id, "content":{"text":id}
        }))
        .unwrap();
        event.hint = Hint::Wake;
        event.conversation_options.conversation_kind = kind;
        inbox.publish("client", &event).await.unwrap();
        let outcome = run_with_catalog(
            &inbox,
            &script,
            &Budget::default(),
            (&Turn::default(), &Attention::default()),
            ("day", false),
            &Allowed,
            |_| async { ActionStatus::Rejected },
        )
        .await
        .unwrap();
        assert_eq!(outcome, TurnOutcome::Silent);
    }
    assert_eq!(script.0.load(Ordering::Relaxed), 6);
    let db =
        sqlx::SqlitePool::connect_with(sqlx::sqlite::SqliteConnectOptions::new().filename(&path))
            .await
            .unwrap();
    let (muted, snooze, multiplier): (bool, i64, i64) = sqlx::query_as(
        "SELECT muted,snooze_until_ms,interval_multiplier FROM contact_preferences WHERE person_key = 'a'"
    ).fetch_one(&db).await.unwrap();
    assert!(!muted);
    assert!(snooze > jiff::Timestamp::now().as_millisecond());
    assert_eq!(multiplier, 2);
    assert!(
        inbox.relationship_routes().await.unwrap().is_empty(),
        "snoozed"
    );
    sqlx::query("UPDATE contact_preferences SET snooze_until_ms = 0")
        .execute(&db)
        .await
        .unwrap();
    let routes = inbox.relationship_routes().await.unwrap();
    assert_eq!(routes.len(), 1);
    assert_eq!(routes[0].scope.conversation, "original");
    assert!(
        inbox
            .relationship_available("a", &routes[0].scope)
            .await
            .unwrap()
    );
}

struct Connected;

impl CatalogProvider for Connected {
    async fn for_scope(&self, scope: &Scope) -> Result<Catalog, String> {
        let tool = |client: &str, name: &str| chat_core::catalog::CatalogTool {
            model_name: name.into(),
            platform: client.into(),
            target: Scope {
                client_id: client.into(),
                ..scope.clone()
            },
            spec: serde_json::from_value(json!({
                "id":name,"category":"info","description":name,"effect":"read",
                "input_schema":{"type":"object"},"output_schema":{"type":"object"}
            }))
            .unwrap(),
        };
        Ok(Catalog {
            tools: vec![
                tool("host:history", "history_search"),
                tool("client", "platform_poll"),
            ],
            ..Default::default()
        })
    }

    fn contact_person(&self, _: &Scope) -> Option<String> {
        Some("contact".into())
    }

    async fn permits_builtin(&self, _: &Scope, events: &[Event], tool: &str) -> bool {
        events[0].external_event_id != "denied" || tool != "contact_relationship"
    }
}

struct Discover;

impl ModelDriver for Discover {
    async fn step(&self, _: &Event) -> Result<ModelStep, String> {
        unreachable!()
    }

    async fn complete(&self, request: &ModelRequest<'_>) -> Result<ModelStep, String> {
        let names = request
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>();
        assert!(names.len() <= 7);
        assert!(names.contains(&"message_send"));
        let id = request.context.trigger.external_event_id.as_str();
        let (name, args) = if id == "mute" {
            assert!(names.contains(&"contact_preference"), "{names:?}");
            ("contact_preference", json!({"action":"mute"}))
        } else if request.exchanges.is_empty() {
            assert!(names.contains(&"platform_docs"));
            if id == "group" && !names.contains(&"tools_find") {
                assert!(names.contains(&"history_search"));
                assert!(!names.contains(&"contact_relationship"));
                return Ok(ModelStep::default());
            }
            assert!(names.contains(&"tools_find"));
            ("tools_find", json!({"query":"contact_relationship"}))
        } else {
            let data = &request.exchanges[0].results[0]["data"];
            if id != "invite" {
                if id == "denied" {
                    assert_eq!(data["matches"], json!([]));
                    assert_eq!(
                        data["blocked"],
                        json!([{
                            "tool":"contact_relationship", "reason":"permission_denied"
                        }])
                    );
                } else {
                    assert_eq!(*data, json!([]));
                }
                assert!(!names.contains(&"contact_relationship"));
                return Ok(ModelStep::default());
            }
            assert_eq!(data[0]["tool"], "contact_relationship");
            assert!(names.contains(&"contact_relationship"));
            (
                "contact_relationship",
                json!({"reason":"invited","invited":true}),
            )
        };
        Ok(ModelStep {
            calls: vec![RequestedCall {
                id: Some(name.into()),
                name: name.into(),
                arguments: Some(args),
            }],
            ..Default::default()
        })
    }
}

#[tokio::test]
async fn private_tools_remain_reachable_with_a_full_platform_menu() {
    let dir = tempfile::tempdir().unwrap();
    let inbox = Inbox::open(&dir.path().join("state.sqlite")).await.unwrap();
    for (id, kind, text) in [
        ("denied", "direct", "hello"),
        ("group", "group", "hello"),
        ("invite", "direct", "有空来聊天呀"),
        ("mute", "direct", "以后别主动找我了"),
    ] {
        let event = serde_json::from_value(json!({
            "account":"a","conversation":if kind == "group" {"group"} else {"dm"},"actor":"u",
            "kind":"message","conversation_kind":kind,"hint":"wake","external_event_id":id,"content":{"text":text}
        })).unwrap();
        inbox.publish("client", &event).await.unwrap();
        run_with_catalog(
            &inbox,
            &Discover,
            &Budget::default(),
            (&Turn { max_visible_tools: 7, ..Turn::default() }, &Attention::default()),
            ("day", false),
            &Connected,
            |_| async { panic!("builtins must never enter the outbox") },
        )
        .await
        .unwrap();
        assert_eq!(
            inbox.relationship_routes().await.unwrap().len(),
            usize::from(id == "invite")
        );
    }
}
