use chat_core::{
    attention::{Candidate, Decision, DefaultAttention},
    config::Budget,
    inbox::{Hint, Inbox},
};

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
async fn ordinary_followup_arriving_during_generation_keeps_queued_reply() {
    use chat_core::{
        config::{Attention, Turn},
        inbox::Event,
        turn::{ActionStatus, ModelDriver, ModelStep, RequestedCall, TurnOutcome, run_configured},
    };
    use serde_json::json;
    struct Script {
        inbox: Inbox,
        next: Event,
    }
    impl ModelDriver for Script {
        async fn step(&self, event: &Event) -> Result<ModelStep, String> {
            if event.external_event_id == "first" {
                self.inbox.publish("ws", &self.next).await.unwrap();
            }
            Ok(ModelStep {
                calls: vec![RequestedCall {
                    id: Some("send".into()),
                    name: "message_send".into(),
                    arguments: Some(json!({"text":event.external_event_id})),
                }],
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
    let mut next = first.clone();
    next.external_event_id = "next".into();
    inbox.publish("ws", &first).await.unwrap();
    let driver = Script {
        inbox: inbox.clone(),
        next,
    };
    let attention = Attention {
        direct_quiet_ms: 0,
        ..Default::default()
    };
    let outcome = run_configured(
        &inbox,
        &driver,
        &Budget::default(),
        (&Turn::default(), &attention),
        "day",
        false,
        |action| async move {
            assert_eq!(action.text, "first");
            ActionStatus::Succeeded
        },
    )
    .await
    .unwrap();
    assert_eq!(outcome, TurnOutcome::ActionRecorded);
    assert_eq!(
        inbox.pending(5).await.unwrap()[0].event.external_event_id,
        "next"
    );
}
