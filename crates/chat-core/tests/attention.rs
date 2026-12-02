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
                reply: None,
                watch: None,
                input_tokens: Some(3),
                output_tokens: Some(1),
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
                reply: Some("confirmed".into()),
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
        turn::{ModelDriver, ModelStep, TurnOutcome, Watch, run_once},
    };
    struct Script;
    impl ModelDriver for Script {
        async fn step(&self, event: &Event) -> Result<ModelStep, String> {
            assert_ne!(event.actor, "unrelated");
            Ok(ModelStep {
                watch: (event.hint == Hint::Wake).then(|| Watch {
                    actor: "person".into(),
                    seconds: 300,
                }),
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
        TurnOutcome::Silent
    );
    assert_eq!(inbox.pending(10).await.unwrap()[0].event.actor, "unrelated");
}
