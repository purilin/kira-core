use chat_core::{
    attention::{Candidate, Decision, DefaultAttention},
    config::Budget,
    inbox::{Hint, Inbox},
};

#[test]
fn tool_discovery_leaves_room_for_the_send_tool_and_the_requested_tool() {
    use chat_core::catalog::{CatalogTool, EffectKind, Scope, ToolSpec, offer_tools};
    let selected = CatalogTool {
        model_name: "lookup".into(),
        platform: "example".into(),
        target: Scope {
            client_id: "client".into(),
            account: "bot".into(),
            conversation: "room".into(),
        },
        spec: ToolSpec {
            activity_kind: None,
            id: "lookup".into(),
            category: "info".into(),
            description: "Lookup".into(),
            min_role: None,
            effect: EffectKind::Read,
            usage: String::new(),
            input_schema: serde_json::json!({"type":"object"}),
            output_schema: serde_json::json!({"type":"string"}),
        },
    };
    let names = |selected: &[CatalogTool], limit| {
        offer_tools(selected, limit, true)
            .into_iter()
            .map(|tool| tool.name)
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&[], 1), ["message_send"]);
    assert_eq!(names(&[], 2), ["tools_find", "message_send"]);
    assert_eq!(names(&[selected], 2), ["lookup", "message_send"]);
}

#[tokio::test]
async fn background_budget_zero_leaves_interactive_capacity_and_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.sqlite3");
    let budget = Budget {
        total_cloud_calls_per_day: 2,
        proactive_cloud_calls_per_day: 0,
    };
    let inbox = Inbox::open(&path).await.unwrap();
    for _ in 0..100 {
        assert!(
            !inbox
                .reserve_cloud_call("2026-12-02", true, &budget)
                .await
                .unwrap()
        );
    }
    let candidate = Candidate {
        hint: Hint::Background,
        watched: false,
        focused: false,
    };
    assert_eq!(DefaultAttention::decide(candidate, false), Decision::Wait);
    assert_eq!(
        DefaultAttention::decide(
            Candidate {
                hint: Hint::Wake,
                ..candidate
            },
            false
        ),
        Decision::Direct
    );
    assert!(
        inbox
            .reserve_cloud_call("2026-12-02", false, &budget)
            .await
            .unwrap()
    );
    inbox.close().await;
    let inbox = Inbox::open(&path).await.unwrap();
    assert!(
        inbox
            .reserve_cloud_call("2026-12-02", false, &budget)
            .await
            .unwrap()
    );
    assert!(
        !inbox
            .reserve_cloud_call("2026-12-02", false, &budget)
            .await
            .unwrap()
    );
    assert!(
        inbox
            .reserve_cloud_call("2026-12-03", false, &budget)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn runner_prioritizes_explicit_wake_and_finishes_without_sending() {
    use chat_core::{
        inbox::Event,
        turn::{ModelDriver, ModelStep, TurnOutcome, run_once},
    };
    struct Script;
    impl ModelDriver for Script {
        async fn step(&self, request: &Event) -> Result<ModelStep, String> {
            assert_eq!(request.hint, Hint::Wake);
            Ok(ModelStep {
                text: "silent".into(),
                input_tokens: Some(3),
                output_tokens: Some(1),
                ..Default::default()
            })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let inbox = Inbox::open(&dir.path().join("state.sqlite3"))
        .await
        .unwrap();
    for (id, hint) in [("background", Hint::Background), ("wake", Hint::Wake)] {
        inbox
            .publish(
                "a",
                &Event {
                    account: "account".into(),
                    conversation: "room".into(),
                    external_event_id: id.into(),
                    kind: "message".into(),
                    actor: "speaker".into(),
                    content: serde_json::json!({"text":"hello"}),
                    conversation_options: Default::default(),
                    hint,
                },
            )
            .await
            .unwrap();
    }
    assert_eq!(
        run_once(&inbox, &Script, &Budget::default(), "2026-12-02", false)
            .await
            .unwrap(),
        TurnOutcome::Silent
    );
    assert_eq!(inbox.pending(10).await.unwrap().len(), 1);
    assert_eq!(
        run_once(&inbox, &Script, &Budget::default(), "2026-12-02", false)
            .await
            .unwrap(),
        TurnOutcome::Idle
    );
}

#[tokio::test]
async fn explicit_reply_is_routed_to_the_event_origin() {
    use chat_core::{
        inbox::Event,
        turn::{Action, ModelDriver, ModelStep, TurnOutcome, run_with_dispatch},
    };
    struct Script;
    impl ModelDriver for Script {
        async fn step(&self, _: &Event) -> Result<ModelStep, String> {
            Ok(ModelStep {
                calls: vec![chat_core::turn::RequestedCall {
                    id: Some("test-send".into()),
                    name: "message_send".into(),
                    arguments: Some(serde_json::json!({"text":"confirmed"})),
                }],
                ..Default::default()
            })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let inbox = Inbox::open(&dir.path().join("state.sqlite3"))
        .await
        .unwrap();
    let event = Event {
        account: "account".into(),
        conversation: "room".into(),
        external_event_id: "1".into(),
        kind: "message".into(),
        actor: "speaker".into(),
        content: serde_json::json!({}),
        conversation_options: Default::default(),
        hint: Hint::Wake,
    };
    inbox.publish("origin", &event).await.unwrap();
    let outcome = run_with_dispatch(
        &inbox,
        &Script,
        &Budget::default(),
        "2026-12-02",
        false,
        |action: Action| async move {
            assert_eq!(action.client_id, "origin");
            assert_eq!(action.account, "account");
            assert_eq!(action.conversation, "room");
            assert_eq!(action.text, "confirmed");
            chat_core::turn::ActionStatus::Succeeded
        },
    )
    .await
    .unwrap();
    assert_eq!(outcome, TurnOutcome::ActionRecorded);
    assert!(inbox.pending(10).await.unwrap().is_empty());
}

#[tokio::test]
async fn only_user_facing_private_text_becomes_a_reply() {
    use chat_core::{
        inbox::Event,
        turn::{ActionStatus, ModelDriver, ModelStep, RequestedCall, run_with_dispatch},
    };
    use serde_json::json;

    struct Script;
    impl ModelDriver for Script {
        async fn step(&self, event: &Event) -> Result<ModelStep, String> {
            let case = event.external_event_id.as_str();
            let calls = match case {
                "with-send" => Some(("message_send", json!({"text":"explicit reply"}))),
                "wait" => Some(("attention_watch", json!({"actor":"friend","seconds":60}))),
                _ => None,
            };
            Ok(ModelStep {
                text: if case == "silence" {
                    "   "
                } else {
                    "final text"
                }
                .into(),
                incomplete: case == "truncated",
                calls: calls
                    .into_iter()
                    .map(|(name, args)| RequestedCall {
                        id: Some("call".into()),
                        name: name.into(),
                        arguments: Some(args),
                    })
                    .collect(),
                ..Default::default()
            })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let inbox = Inbox::open(&dir.path().join("chat.sqlite3")).await.unwrap();
    for (id, kind, content, expected) in [
        (
            "quoted",
            "direct",
            "你刚才说的“算了”是什么意思？",
            Some("final text"),
        ),
        (
            "negated",
            "direct",
            "我不是说不用回，你怎么又不理我了？",
            Some("final text"),
        ),
        (
            "quoted-request",
            "direct",
            "‘不用回复’这个词是什么意思？",
            Some("final text"),
        ),
        ("opt-out", "direct", "收到，不用回复。", None),
        ("silence", "direct", "你好", None),
        ("truncated", "direct", "你好", None),
        ("wait", "direct", "我再找找", None),
        ("with-send", "direct", "你好", Some("explicit reply")),
        ("group", "group", "大家好", None),
    ] {
        let event = serde_json::from_value(json!({"account":"bot","actor":"friend",
            "conversation":id,"external_event_id":id,"kind":"message","hint":"wake",
            "delivery":"immediate","conversation_kind":kind,"content":{"text":content}}))
        .unwrap();
        inbox.publish("client", &event).await.unwrap();
        let mut sent = vec![];
        run_with_dispatch(
            &inbox,
            &Script,
            &Budget::default(),
            "2026-12-03",
            false,
            |action| {
                sent.push(action.text);
                std::future::ready(ActionStatus::Succeeded)
            },
        )
        .await
        .unwrap();
        assert_eq!(sent, expected.into_iter().collect::<Vec<_>>(), "{id}");
    }
}

#[tokio::test]
async fn a_focused_room_reads_followups_before_other_background_rooms() {
    use chat_core::{
        inbox::Event,
        turn::{ModelDriver, ModelStep, TurnOutcome, run_once},
    };
    struct Script;
    impl ModelDriver for Script {
        async fn step(&self, event: &Event) -> Result<ModelStep, String> {
            assert_eq!(event.conversation, "focused");
            Ok(ModelStep::default())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let inbox = Inbox::open(&dir.path().join("state.sqlite3"))
        .await
        .unwrap();
    for (id, conversation, hint) in [
        ("1", "focused", Hint::Interactive),
        ("2", "other", Hint::Background),
        ("3", "focused", Hint::Background),
    ] {
        inbox
            .publish(
                "a",
                &Event {
                    account: "account".into(),
                    conversation: conversation.into(),
                    external_event_id: id.into(),
                    kind: "message".into(),
                    actor: "person".into(),
                    hint,
                    content: serde_json::json!({}),
                    conversation_options: Default::default(),
                },
            )
            .await
            .unwrap();
    }
    for _ in 0..2 {
        assert_eq!(
            run_once(&inbox, &Script, &Budget::default(), "2026-12-02", false)
                .await
                .unwrap(),
            TurnOutcome::Silent
        );
    }
    let pending = inbox.pending(5).await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].event.conversation, "other");
}

#[tokio::test]
async fn watch_is_matched_after_restart_without_proactive_budget() {
    use chat_core::{
        inbox::Event,
        turn::{ModelDriver, ModelStep, RequestedCall, TurnOutcome, run_once},
    };
    struct Script;
    impl ModelDriver for Script {
        async fn step(&self, event: &Event) -> Result<ModelStep, String> {
            if event.hint != Hint::Wake {
                assert_eq!(event.kind, "attachment");
                assert_eq!(event.actor, "person");
            }
            Ok(ModelStep {
                calls: (event.hint == Hint::Wake)
                    .then(|| RequestedCall {
                        id: Some("watch".into()),
                        name: "attention_watch".into(),
                        arguments: Some(serde_json::json!({"actor":"person","seconds":300,"event_kind":"attachment"})),
                    })
                    .into_iter()
                    .collect(),
                ..Default::default()
            })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.sqlite3");
    let inbox = Inbox::open(&path).await.unwrap();
    let event = |id: &str, actor: &str, hint| Event {
        account: "a".into(),
        conversation: "room".into(),
        external_event_id: id.into(),
        kind: "message".into(),
        actor: actor.into(),
        hint,
        content: serde_json::json!({}),
        conversation_options: Default::default(),
    };
    inbox
        .publish("a", &event("1", "operator", Hint::Wake))
        .await
        .unwrap();
    assert_eq!(
        run_once(&inbox, &Script, &Budget::default(), "2026-12-02", false)
            .await
            .unwrap(),
        TurnOutcome::Silent
    );
    inbox.close().await;
    let inbox = Inbox::open(&path).await.unwrap();
    inbox
        .publish("a", &event("2", "unrelated", Hint::Background))
        .await
        .unwrap();
    inbox
        .publish("a", &event("3", "person", Hint::Background))
        .await
        .unwrap();
    assert_eq!(
        run_once(&inbox, &Script, &Budget::default(), "2026-12-02", false)
            .await
            .unwrap(),
        TurnOutcome::Idle
    );
    let mut attachment = event("4", "person", Hint::Background);
    attachment.kind = "attachment".into();
    inbox.publish("a", &attachment).await.unwrap();
    assert_eq!(
        run_once(&inbox, &Script, &Budget::default(), "2026-12-02", false)
            .await
            .unwrap(),
        TurnOutcome::Silent
    );
    let still_pending = inbox.pending(10).await.unwrap();
    assert_eq!(still_pending.len(), 2);
    assert_eq!(still_pending[0].event.actor, "unrelated");
    assert_eq!(still_pending[1].event.external_event_id, "3");
}

#[tokio::test]
async fn conversational_batch_reads_three_events_and_suppresses_retracted_reply() {
    use chat_core::{
        context::TurnContext,
        inbox::{ConversationKind, Delivery, Event},
        turn::{ActionStatus, ModelDriver, ModelStep, RequestedCall, run_with_dispatch},
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Script<'a> {
        inbox: &'a Inbox,
        requests: AtomicUsize,
    }

    impl ModelDriver for Script<'_> {
        async fn step(&self, _: &Event) -> Result<ModelStep, String> {
            panic!("the driver needs the batch")
        }

        async fn step_with_context(&self, context: &TurnContext<'_>) -> Result<ModelStep, String> {
            self.requests.fetch_add(1, Ordering::Relaxed);
            assert_eq!(context.unread.len(), 3);
            let mut retraction = context.unread[2].clone();
            retraction.kind = "message.retract".into();
            retraction.external_event_id = "cancel".into();
            retraction.conversation_options.relates_to = Some("3".into());
            self.inbox.publish("platform", &retraction).await.unwrap();
            Ok(ModelStep {
                calls: vec![RequestedCall {
                    id: Some("send".into()),
                    name: "message_send".into(),
                    arguments: Some(serde_json::json!({"text": "obsolete"})),
                }],
                ..Default::default()
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.sqlite3");
    let inbox = Inbox::open(&path).await.unwrap();
    let driver = Script {
        inbox: &inbox,
        requests: AtomicUsize::new(0),
    };
    for part in 1..=3 {
        inbox
            .publish(
                "platform",
                &Event {
                    account: "account".into(),
                    conversation: "room".into(),
                    actor: "person".into(),
                    external_event_id: part.to_string(),
                    hint: Hint::Interactive,
                    kind: "message".into(),
                    content: serde_json::json!({"text": format!("part-{part}")}),
                    conversation_options: chat_core::inbox::ConversationOptions {
                        conversation_kind: Some(ConversationKind::Direct),
                        delivery: Some(Delivery::Conversational),
                        ..Default::default()
                    },
                },
            )
            .await
            .unwrap();
    }
    let budget = Budget::default();
    let run = || {
        run_with_dispatch(&inbox, &driver, &budget, "2026-12-02", false, |_| async {
            panic!("the retracted draft was dispatched");
            #[allow(unreachable_code)]
            ActionStatus::Rejected
        })
    };
    // Use an owned budget in each future so it lives throughout the call.
    assert_eq!(driver.requests.load(Ordering::Relaxed), 0);
    run().await.unwrap();
    assert_eq!(driver.requests.load(Ordering::Relaxed), 0);
    let db = sqlx::SqlitePool::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    sqlx::query("UPDATE events SET received_ms = 1")
        .execute(&db)
        .await
        .unwrap();
    run().await.unwrap();
    assert_eq!(driver.requests.load(Ordering::Relaxed), 1);
    assert_eq!(
        inbox.pending(10).await.unwrap()[0].event.external_event_id,
        "cancel"
    );
    let status: String = sqlx::query_scalar("SELECT status FROM actions")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(status, "superseded");
}

#[tokio::test]
async fn followups_arriving_during_generation_replace_the_stale_draft() {
    use chat_core::{
        config::{Attention, Turn},
        context::TurnContext,
        inbox::Event,
        turn::{ActionStatus, ModelDriver, ModelStep, TurnOutcome, run_configured},
    };
    use serde_json::json;

    struct Script(Inbox);
    impl ModelDriver for Script {
        async fn step(&self, _: &Event) -> Result<ModelStep, String> {
            unreachable!()
        }
        async fn step_with_context(&self, ctx: &TurnContext<'_>) -> Result<ModelStep, String> {
            let ids: Vec<_> = ctx
                .unread
                .iter()
                .map(|e| e.external_event_id.as_str())
                .collect();
            let text = match ids.as_slice() {
                ["first"] => {
                    for id in ["second", "third"] {
                        let mut next = ctx.trigger.clone();
                        next.external_event_id = id.into();
                        if id == "third" {
                            next.kind = "interaction".into();
                            next.content = json!({"type":"reaction","summary":"Sent a thumbs up"});
                        }
                        self.0.publish("ws", &next).await.unwrap();
                    }
                    "stale"
                }
                ["first", "second", "third"] => "combined",
                _ => panic!("unexpected input {ids:?}"),
            };
            Ok(ModelStep {
                text: text.into(),
                ..Default::default()
            })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let inbox = Inbox::open(&dir.path().join("state")).await.unwrap();
    let first: Event = serde_json::from_value(json!({
        "account":"bot","conversation":"dm","actor":"person","external_event_id":"first",
        "kind":"message","conversation_kind":"direct","delivery":"conversational","content":{"text":"first"}
    })).unwrap();
    inbox.publish("ws", &first).await.unwrap();
    let attention = Attention {
        direct_quiet_ms: 0,
        pace_replies: false,
        ..Default::default()
    };
    let mut sent = Vec::new();
    let outcome = run_configured(
        &inbox,
        &Script(inbox.clone()),
        &Budget::default(),
        (&Turn::default(), &attention),
        "day",
        false,
        |action| {
            sent.push(action.text);
            std::future::ready(ActionStatus::Succeeded)
        },
    )
    .await
    .unwrap();
    assert_eq!(outcome, TurnOutcome::ActionRecorded);
    assert_eq!(sent, ["combined"]);
    assert!(inbox.pending(5).await.unwrap().is_empty());
}

#[tokio::test]
async fn continuous_input_sends_after_one_refresh_and_keeps_unseen_messages() {
    use chat_core::{
        config::{Attention, Turn},
        context::TurnContext,
        inbox::Event,
        turn::{ActionStatus, ModelDriver, ModelStep, TurnOutcome, run_configured},
    };
    use serde_json::json;
    struct Busy(Inbox);
    impl ModelDriver for Busy {
        async fn step(&self, _: &Event) -> Result<ModelStep, String> {
            unreachable!()
        }
        async fn step_with_context(&self, ctx: &TurnContext<'_>) -> Result<ModelStep, String> {
            assert!(ctx.unread.len() <= 2);
            let mut next = ctx.trigger.clone();
            next.external_event_id = (ctx.unread.len() + 1).to_string();
            self.0.publish("ws", &next).await.unwrap();
            Ok(ModelStep {
                text: if ctx.unread.len() == 1 {
                    "first draft"
                } else {
                    "combined"
                }
                .into(),
                ..Default::default()
            })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let inbox = Inbox::open(&dir.path().join("state")).await.unwrap();
    let first: Event = serde_json::from_value(json!({
        "account":"bot","conversation":"dm","actor":"person","external_event_id":"1",
        "kind":"message","conversation_kind":"direct","delivery":"conversational","content":{"text":"first"}
    })).unwrap();
    inbox.publish("ws", &first).await.unwrap();
    let turn = Turn {
        max_model_calls: 4,
        ..Default::default()
    };
    let attention = Attention {
        direct_quiet_ms: 0,
        pace_replies: false,
        ..Default::default()
    };
    let mut sent = Vec::new();
    let outcome = run_configured(
        &inbox,
        &Busy(inbox.clone()),
        &Budget::default(),
        (&turn, &attention),
        "day",
        false,
        |action| {
            sent.push(action.text);
            std::future::ready(ActionStatus::Succeeded)
        },
    )
    .await
    .unwrap();
    assert_eq!(outcome, TurnOutcome::ActionRecorded);
    assert_eq!(sent, ["combined"]);
    let pending = inbox.pending(5).await.unwrap();
    assert_eq!(
        pending
            .iter()
            .map(|e| e.event.external_event_id.as_str())
            .collect::<Vec<_>>(),
        ["3"]
    );
}

#[tokio::test]
async fn independent_dispatch_delivers_other_scope_while_first_ack_is_blocked() {
    use chat_core::{
        catalog::{Catalog, Scope},
        config::{Attention, Turn},
        inbox::Event,
        turn::{
            ActionStatus, CatalogProvider, ModelDriver, ModelStep, RequestedCall, run_outbox_once,
            run_with_catalog,
        },
    };
    struct Separate;
    impl CatalogProvider for Separate {
        fn independent_outbox(&self) -> bool {
            true
        }
        async fn for_scope(&self, _: &Scope) -> Result<Catalog, String> {
            Ok(Catalog::default())
        }
    }
    impl ModelDriver for Separate {
        async fn step(&self, _: &Event) -> Result<ModelStep, String> {
            Ok(ModelStep {
                calls: vec![RequestedCall {
                    id: Some("send".into()),
                    name: "message_send".into(),
                    arguments: Some(serde_json::json!({"text":"response"})),
                }],
                ..Default::default()
            })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let db = Inbox::open(&dir.path().join("state.sqlite3"))
        .await
        .unwrap();
    for room in ["slow", "fast"] {
        let event = serde_json::from_value(serde_json::json!({
            "account":"bot","conversation":room,"actor":"user","external_event_id":room,
            "kind":"message","hint":"wake","content":{"text":"hello"},
        }))
        .unwrap();
        db.publish("client", &event).await.unwrap();
        run_with_catalog(
            &db,
            &Separate,
            &Budget::default(),
            (&Turn::default(), &Attention::default()),
            ("day", false),
            &Separate,
            |_| async {
                panic!("turn tried inline dispatch");
            },
        )
        .await
        .unwrap();
    }
    let policy = Attention::default();
    let started = tokio::sync::Notify::new();
    let fast_done = tokio::sync::Notify::new();
    let slow = run_outbox_once(&db, &Separate, &policy, |action| {
        let started = &started;
        let fast_done = &fast_done;
        async move {
            assert_eq!(action.conversation, "slow");
            started.notify_one();
            fast_done.notified().await;
            ActionStatus::Unknown
        }
    });
    let fast = async {
        started.notified().await;
        let sent = run_outbox_once(&db, &Separate, &policy, |action| async move {
            assert_eq!(action.conversation, "fast");
            ActionStatus::Succeeded
        })
        .await
        .unwrap();
        assert!(sent);
        fast_done.notify_one();
    };
    let (slow, ()) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        tokio::join!(slow, fast)
    })
    .await
    .unwrap();
    assert!(slow.unwrap());
    assert!(
        !run_outbox_once(&db, &Separate, &policy, |_| async {
            panic!("unknown delivery repeated");
        })
        .await
        .unwrap()
    );
}

#[tokio::test]
async fn a_history_question_exposes_search_without_a_discovery_round() {
    use chat_core::{
        catalog::{Catalog, CatalogTool, EffectKind, Scope, ToolSpec},
        config::{Attention, Turn},
        inbox::Event,
        model::ModelRequest,
        turn::{
            ActionStatus, CatalogProvider, ModelDriver, ModelStep, RequestedCall, run_with_catalog,
        },
    };
    use serde_json::json;
    struct History;
    impl CatalogProvider for History {
        async fn fetch_image(
            &self,
            _: &chat_core::media::ImageRequest,
        ) -> Result<Vec<u8>, chat_core::media::ImageStatus> {
            Ok(vec![42])
        }
        async fn for_scope(&self, origin: &Scope) -> Result<Catalog, String> {
            Ok(Catalog {
                tools: vec![CatalogTool {
                    model_name: "history_search".into(),
                    platform: "history".into(),
                    target: Scope {
                        client_id: "host:history".into(),
                        ..origin.clone()
                    },
                    spec: ToolSpec {
                        activity_kind: None,
                        id: "history_search".into(),
                        category: "history".into(),
                        description: "search".into(),
                        usage: String::new(),
                        min_role: None,
                        effect: EffectKind::Read,
                        input_schema: json!({"type":"object"}),
                        output_schema: json!({"type":"object"}),
                    },
                }],
                ..Default::default()
            })
        }
    }
    impl ModelDriver for History {
        fn supports_images(&self) -> bool {
            true
        }
        async fn step(&self, _: &Event) -> Result<ModelStep, String> {
            unreachable!()
        }
        async fn complete(&self, request: &ModelRequest<'_>) -> Result<ModelStep, String> {
            assert!(request.tools.iter().any(|t| t.name == "message_send"));
            if request.exchanges.is_empty() {
                assert!(request.tools.iter().any(|t| t.name == "history_search"));
                assert_eq!(request.context.unread.len(), 1);
                return Ok(ModelStep {
                    calls: vec![RequestedCall {
                        id: Some("history".into()),
                        name: "history_search".into(),
                        arguments: Some(json!({})),
                    }],
                    ..Default::default()
                });
            }
            assert_eq!(request.context.unread.len(), 2);
            assert!(
                request
                    .media_input
                    .unwrap()
                    .iter()
                    .any(|part| matches!(part,
                chat_core::media::InputPart::Image {bytes, ..} if bytes == &[42]))
            );
            assert_eq!(request.exchanges.len(), 1);
            assert_eq!(request.exchanges[0].results[0]["data"]["answer"], "pottery");
            Ok(ModelStep::default())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let db = Inbox::open(&dir.path().join("state.sqlite3"))
        .await
        .unwrap();
    let event = serde_json::from_value(json!({
        "account":"bot","conversation":"room","actor":"user","external_event_id":"query",
        "kind":"message","hint":"wake","content":{"text":"我上次说了什么？"},
    }))
    .unwrap();
    db.publish("client", &event).await.unwrap();
    let mut photo = event.clone();
    photo.external_event_id = "photo".into();
    photo.content = json!({"parts":[{"type":"image","mime":"image/png","media_ref":"new-photo"}]});
    let photo = &photo;
    let inbox = &db;
    run_with_catalog(
        &db,
        &History,
        &Budget::default(),
        (&Turn::default(), &Attention::default()),
        ("day", false),
        &History,
        |action| async move {
            assert_eq!(action.tool.as_deref(), Some("history_search"));
            inbox.publish("client", photo).await.unwrap();
            ActionStatus::SucceededWith(json!({"answer":"pottery"}))
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn longer_history_recovers_an_earlier_reference_within_the_byte_limit() {
    use chat_core::{
        config::{Attention, Turn},
        context::TurnContext,
        inbox::Event,
        turn::{ActionStatus, ModelDriver, ModelStep, run_configured},
    };
    struct Measure;
    impl ModelDriver for Measure {
        async fn step(&self, _: &Event) -> Result<ModelStep, String> {
            unreachable!()
        }
        async fn step_with_context(&self, ctx: &TurnContext<'_>) -> Result<ModelStep, String> {
            if let Some(limit) = ctx.trigger.external_event_id.strip_prefix("probe-") {
                let input = serde_json::to_string(ctx.history).unwrap();
                assert_eq!(input.contains("archive-reference"), limit != "8");
                assert_eq!(ctx.history.len(), limit.parse::<usize>().unwrap().min(13));
                assert!(input.len() < 16 * 1024);
            }
            Ok(ModelStep::default())
        }
    }
    for history_items in [8, 16, 24] {
        let dir = tempfile::tempdir().unwrap();
        let db = Inbox::open(&dir.path().join("history.sqlite3"))
            .await
            .unwrap();
        for index in 0..=13 {
            let id = if index == 13 {
                format!("probe-{history_items}")
            } else {
                index.to_string()
            };
            let text = if index == 0 {
                "archive-reference"
            } else {
                "later detail"
            };
            let event = serde_json::from_value(serde_json::json!({
                "account":"bot","conversation":"room","actor":"user","external_event_id":id,
                "kind":"message","hint":"wake","content":{"text":text},
            }))
            .unwrap();
            db.publish("client", &event).await.unwrap();
            run_configured(
                &db,
                &Measure,
                &Budget::default(),
                (
                    &Turn {
                        history_items,
                        ..Default::default()
                    },
                    &Attention::default(),
                ),
                "day",
                false,
                |_| async { ActionStatus::Rejected },
            )
            .await
            .unwrap();
        }
    }
}

#[tokio::test]
async fn focus_prioritizes_a_named_group_and_disinterest_puts_a_busy_group_to_sleep() {
    use chat_core::{
        config::{Attention, Turn},
        inbox::Event,
        model::ModelRequest,
        turn::{ModelDriver, ModelStep, RequestedCall, TurnOutcome, run_configured},
    };
    use serde_json::json;
    use std::sync::Mutex;

    struct Script(Mutex<Vec<String>>);
    impl ModelDriver for Script {
        async fn step(&self, _: &Event) -> Result<ModelStep, String> {
            unreachable!()
        }

        async fn complete(&self, request: &ModelRequest<'_>) -> Result<ModelStep, String> {
            let trigger = request.context.trigger;
            self.0.lock().unwrap().push(trigger.conversation.clone());
            let call = match trigger.conversation.as_str() {
                "request" if request.exchanges.is_empty() => {
                    Some(("attention_focus", json!({"query":"开发群","seconds":1800})))
                }
                "busy"
                    if request
                        .tools
                        .iter()
                        .any(|tool| tool.name == "attention_disengage") =>
                {
                    Some(("attention_disengage", json!({})))
                }
                _ => None,
            };
            let calls = call
                .into_iter()
                .map(|(name, args)| {
                    assert!(request.tools.iter().any(|tool| tool.name == name));
                    RequestedCall {
                        id: Some("choice".into()),
                        name: name.into(),
                        arguments: Some(args),
                    }
                })
                .collect();
            Ok(ModelStep {
                calls,
                ..Default::default()
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state");
    let inbox = Inbox::open(&path).await.unwrap();
    inbox.issue("ws", "chat", "digest").await.unwrap();
    inbox
        .set_actor_scope(
            "ws",
            &["bot".to_owned()].into(),
            chat_core::inbox::ActorScope::Account,
        )
        .await
        .unwrap();
    let driver = Script(Mutex::new(Vec::new()));
    let options = Attention {
        group_quiet_ms: 0,
        direct_quiet_ms: 0,
        ..Default::default()
    };
    let turn = Turn::default();
    let budget = Budget {
        total_cloud_calls_per_day: 30,
        proactive_cloud_calls_per_day: 10,
    };
    let run = |proactive| {
        run_configured(
            &inbox,
            &driver,
            &budget,
            (&turn, &options),
            "day",
            proactive,
            |_| async { panic!("Listening should not send a message") },
        )
    };
    let event = |room: &str, id: &str, hint: &str| -> Event {
        serde_json::from_value(json!({
            "account":"bot", "conversation":room, "actor":"person",
            "external_event_id":id, "kind":"message",
            "conversation_kind":if room == "request" { "direct" } else { "group" },
            "conversation_title": if room == "dev" { "开发群" } else { room },
            "hint":hint, "content":{"text":id}
        }))
        .unwrap()
    };
    inbox
        .publish("ws", &event("dev", "intro", "background"))
        .await
        .unwrap();
    assert_eq!(run(false).await.unwrap(), TurnOutcome::Idle);
    inbox
        .publish("ws", &event("request", "focus", "interactive"))
        .await
        .unwrap();
    run(false).await.unwrap();
    run(false).await.unwrap();
    assert_eq!(*driver.0.lock().unwrap(), ["request", "request", "dev"]);

    for batch in 0..3 {
        for i in 0..30 {
            inbox
                .publish("ws", &event("busy", &format!("{batch}-{i}"), "background"))
                .await
                .unwrap();
        }
        run(true).await.unwrap();
    }
    let calls = driver.0.lock().unwrap().len();
    inbox
        .publish("ws", &event("busy", "during-sleep", "background"))
        .await
        .unwrap();
    assert_eq!(run(true).await.unwrap(), TurnOutcome::Idle);
    assert_eq!(driver.0.lock().unwrap().len(), calls);
    inbox
        .publish("ws", &event("busy", "wake", "wake"))
        .await
        .unwrap();
    run(false).await.unwrap();
    inbox
        .publish("ws", &event("busy", "after-wake", "background"))
        .await
        .unwrap();
    run(true).await.unwrap();
    assert_eq!(driver.0.lock().unwrap().len(), calls + 2);

    let db = sqlx::SqlitePool::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let retained: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM events e LEFT JOIN turn_events t ON t.event_seq=e.seq
                       WHERE e.external_id='during-sleep' AND t.event_seq IS NULL)",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(retained);
}

#[tokio::test]
async fn parallel_turns_skip_busy_rooms_and_release_cancelled_work() {
    use chat_core::{
        event::Event,
        model::{ModelDriver, ModelStep},
        turn::{TurnOutcome, run_once},
    };
    use tokio::sync::Notify;
    struct Block(Notify);
    impl ModelDriver for Block {
        async fn step(&self, event: &Event) -> Result<ModelStep, String> {
            if event.conversation == "A" {
                self.0.notify_one();
                std::future::pending().await
            } else {
                assert_eq!(event.conversation, "B");
                Ok(ModelStep::default())
            }
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let inbox = Inbox::open(&dir.path().join("lanes.db")).await.unwrap();
    for (room, id) in [("A", "1"), ("A", "2"), ("B", "3")] {
        let event = serde_json::from_value(serde_json::json!({
            "account":"bot","conversation":room,"actor":"person","external_event_id":id,
            "kind":"message","hint":"wake","delivery":"immediate","content":{"text":"hi"}
        }))
        .unwrap();
        inbox.publish("adapter", &event).await.unwrap();
    }
    let driver = Block(Notify::new());
    let budget = Budget::default();
    let run = || run_once(&inbox, &driver, &budget, "day", false);
    let mut first = Box::pin(run());
    tokio::select! {
        _ = driver.0.notified()=>{},
        _ = &mut first=>panic!("first room should still be running"),
    }
    assert_eq!(run().await.unwrap(), TurnOutcome::Silent);
    assert_eq!(run().await.unwrap(), TurnOutcome::Idle);
    let target = chat_core::catalog::Scope {
        client_id: "adapter".into(),
        account: "bot".into(),
        conversation: "A".into(),
    };
    assert!(inbox.start_contact(&target).await.is_none());
    drop(first);
    assert!(inbox.start_contact(&target).await.is_some());
    assert_eq!(inbox.pending(10).await.unwrap().len(), 2);
}

#[tokio::test]
async fn final_step_is_reserved_and_latest_instruction_wins() {
    use chat_core::{
        config::{Attention, Turn},
        inbox::Event,
        model::ModelRequest,
        turn::{ActionStatus, ModelDriver, ModelStep, RequestedCall, run_configured},
    };
    use serde_json::json;
    struct Driver;
    impl ModelDriver for Driver {
        async fn step(&self, _: &Event) -> Result<ModelStep, String> {
            unreachable!()
        }
        async fn complete(&self, r: &ModelRequest<'_>) -> Result<ModelStep, String> {
            assert_eq!(r.context.unread.len(), 2);
            assert!(r.accepts_plain_reply());
            if r.exchanges.is_empty() {
                assert!(r.tools.iter().any(|t| t.name == "attention_focus"));
                return Ok(ModelStep {
                    calls: vec![RequestedCall {
                        id: Some("lookup".into()),
                        name: "attention_focus".into(),
                        arguments: Some(json!({"seconds":10})),
                    }],
                    ..Default::default()
                });
            }
            assert_eq!(
                r.tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
                ["message_send", "turn_silent"]
            );
            assert_eq!(r.exchanges.len(), 1);
            if r.context.trigger.account == "quiet" {
                return Ok(ModelStep {
                    text: "private note".into(),
                    calls: vec![RequestedCall {
                        id: Some("skip".into()),
                        name: "turn_silent".into(),
                        arguments: Some(json!({})),
                    }],
                    ..Default::default()
                });
            }
            Ok(ModelStep {
                text: "收到啦".into(),
                ..Default::default()
            })
        }
    }
    for (account, models, tools) in [("answer", 2, 8), ("quiet", 4, 2)] {
        let dir = tempfile::tempdir().unwrap();
        let db = Inbox::open(&dir.path().join("test")).await.unwrap();
        for (id, text) in [("a", "不用回复"), ("b", "等等，还是说说你的想法吧")] {
            let event=serde_json::from_value(json!({"account":account,"conversation":"chat","actor":"user","external_event_id":id,"kind":"message","conversation_kind":"direct","delivery":"conversational","hint":"wake","content":{"text":text}})).unwrap();
            db.publish("app", &event).await.unwrap();
        }
        let turn = Turn {
            max_model_calls: models,
            max_tool_calls: tools,
            ..Default::default()
        };
        let attention = Attention {
            direct_quiet_ms: 0,
            pace_replies: false,
            ..Default::default()
        };
        let mut sent = Vec::new();
        run_configured(
            &db,
            &Driver,
            &Budget::default(),
            (&turn, &attention),
            "day",
            false,
            |a| {
                sent.push(a.text);
                std::future::ready(ActionStatus::Succeeded)
            },
        )
        .await
        .unwrap();
        assert_eq!(sent.len(), usize::from(account != "quiet"));
        assert!(db.pending(4).await.unwrap().is_empty());
    }
}
