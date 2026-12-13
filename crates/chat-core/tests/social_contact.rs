//! Exercise the empty-inbox path through the same durable outbox as ordinary replies.
use chat_core::{
    catalog::{Catalog, Scope},
    config::{Attention, Budget, Turn},
    contact_turn::{ContactRequest, run_contact},
    event::Event,
    inbox::{ContactClaim, Inbox},
    model::{ModelDriver, ModelStep, RequestedCall},
    turn::{ActionStatus, CatalogProvider, TurnOutcome, run_with_catalog},
};
use serde_json::json;
use std::sync::Mutex;

const DAY: i64 = 86_400_000;
fn scope() -> Scope {
    Scope {
        client_id: "ws".into(),
        account: "bot".into(),
        conversation: "dm".into(),
    }
}
fn event(id: &str) -> Event {
    serde_json::from_value(json!({"account":"bot","conversation":"dm","conversation_kind":"direct","kind":"message","actor":"friend","external_event_id":id,"hint":"wake","content":{"text":"pottery"}})).unwrap()
}
fn send(text: &str) -> ModelStep {
    ModelStep {
        calls: vec![RequestedCall {
            id: Some("send".into()),
            name: "message_send".into(),
            arguments: Some(json!({"text":text})),
        }],
        ..Default::default()
    }
}
struct Fake {
    silent: bool,
}
impl ModelDriver for Fake {
    async fn step(&self, _: &Event) -> Result<ModelStep, String> {
        Ok(send("普通回复"))
    }
    async fn contact(&self, req: &ContactRequest) -> Result<ModelStep, String> {
        assert!(req.history.len() >= 2);
        assert!(
            !serde_json::to_string(&req.history)
                .unwrap()
                .contains("host.contact")
        );
        Ok(if self.silent {
            ModelStep::default()
        } else {
            send("陶杯做好了吗？")
        })
    }
}
struct Available;
impl CatalogProvider for Available {
    async fn for_scope(&self, _: &Scope) -> Result<Catalog, String> {
        Ok(Default::default())
    }
    async fn contact_available(&self, person: &str, target: &Scope) -> bool {
        person == "friend" && target == &scope()
    }
}
async fn process(db: &Inbox, sent: &Mutex<Vec<String>>) -> TurnOutcome {
    run_with_catalog(
        db,
        &Fake { silent: false },
        &Budget::default(),
        (&Turn::default(), &Attention::default()),
        ("ordinary", false),
        &Available,
        |action| {
            sent.lock().unwrap().push(action.text);
            async { ActionStatus::Succeeded }
        },
    )
    .await
    .unwrap()
}
async fn claim(db: &Inbox, time: i64, budget: u32) -> Option<ContactClaim> {
    db.claim_contact(
        "friend",
        &scope(),
        time,
        "social",
        &Budget {
            total_cloud_calls_per_day: 30,
            proactive_cloud_calls_per_day: budget,
        },
    )
    .await
    .unwrap()
}
#[tokio::test]
async fn only_eligible_contact_spends_quota_and_restart_preserves_unanswered_gate() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("social.db");
    let db = Inbox::open(&path).await.unwrap();
    let sent = Mutex::new(Vec::new());
    db.publish("ws", &event("first")).await.unwrap();
    process(&db, &sent).await;
    let now = jiff::Timestamp::now().as_millisecond();
    assert!(claim(&db, now, 1).await.is_none());
    let due = now + 2 * DAY;
    assert!(claim(&db, due, 0).await.is_none());
    let (a, b) = tokio::join!(claim(&db, due, 1), claim(&db, due, 1));
    assert_ne!(a.is_some(), b.is_some());
    assert_eq!(
        run_contact(&db, &Fake { silent: false }, a.or(b).unwrap())
            .await
            .unwrap(),
        TurnOutcome::ActionRecorded
    );
    assert!(db.pending(1).await.unwrap().is_empty());
    db.close().await;
    let db = Inbox::open(&path).await.unwrap();
    db.recover_actions().await.unwrap();
    process(&db, &sent).await;
    assert_eq!(*sent.lock().unwrap(), ["普通回复", "陶杯做好了吗？"]);
    assert!(claim(&db, due + 8 * DAY, 10).await.is_none());
    db.publish("ws", &event("retracted")).await.unwrap();
    let mut retract = event("withdraw");
    retract.kind = "message.retract".into();
    retract.conversation_options.relates_to = Some("retracted".into());
    db.publish("ws", &retract).await.unwrap();
    while !db.pending(1).await.unwrap().is_empty() {
        process(&db, &sent).await;
    }
    assert!(claim(&db, due + 8 * DAY, 10).await.is_none());
    db.publish("ws", &event("return")).await.unwrap();
    process(&db, &sent).await;
    assert!(claim(&db, due + DAY, 10).await.is_none());
    let next = claim(&db, due + 8 * DAY, 10).await.unwrap();
    assert_eq!(
        run_contact(&db, &Fake { silent: true }, next)
            .await
            .unwrap(),
        TurnOutcome::Silent
    );
    assert!(claim(&db, due + 8 * DAY + 60_000, 10).await.is_none());
    assert!(claim(&db, due + 9 * DAY, 10).await.is_some());
    assert_eq!(process(&db, &sent).await, TurnOutcome::Idle);
}

#[tokio::test]
async fn newer_message_supersedes_contact_before_model_commit_or_outbox_dispatch() {
    for arrival_before_commit in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let db = Inbox::open(&dir.path().join("race.db")).await.unwrap();
        let sent = Mutex::new(Vec::new());
        db.publish("ws", &event("first")).await.unwrap();
        process(&db, &sent).await;
        let c = claim(&db, jiff::Timestamp::now().as_millisecond() + 2 * DAY, 1)
            .await
            .unwrap();
        if arrival_before_commit {
            db.publish("ws", &event("update")).await.unwrap();
        }
        let outcome = run_contact(&db, &Fake { silent: false }, c).await.unwrap();
        if arrival_before_commit {
            assert_eq!(outcome, TurnOutcome::Silent);
        } else {
            assert_eq!(outcome, TurnOutcome::ActionRecorded);
            db.publish("ws", &event("update")).await.unwrap();
        }
        process(&db, &sent).await;
        assert_eq!(*sent.lock().unwrap(), ["普通回复", "普通回复"]);
    }
}

#[tokio::test]
async fn group_observation_blocks_a_claimed_private_greeting() {
    let dir = tempfile::tempdir().unwrap();
    let db = Inbox::open(&dir.path().join("kind.db")).await.unwrap();
    let sent = Mutex::new(Vec::new());
    db.publish("ws", &event("first")).await.unwrap();
    process(&db, &sent).await;
    let opportunity = claim(&db, jiff::Timestamp::now().as_millisecond() + 2 * DAY, 1)
        .await
        .unwrap();
    let mut update = event("reaction");
    update.kind = "reaction".into();
    update.conversation_options.conversation_kind = Some(chat_core::event::ConversationKind::Group);
    db.publish("ws", &update).await.unwrap();
    assert_eq!(
        run_contact(&db, &Fake { silent: false }, opportunity)
            .await
            .unwrap(),
        TurnOutcome::Silent
    );
}

#[tokio::test]
async fn observation_ceiling_preserves_the_private_contact_budget() {
    let dir = tempfile::tempdir().unwrap();
    let db = Inbox::open(&dir.path().join("cap.db")).await.unwrap();
    let mut cfg = chat_core::config::Config::parse(
        "[budget]\ntotal_cloud_calls_per_day=30\nproactive_cloud_calls_per_day=2",
    )
    .unwrap();
    cfg.attention.group_quiet_ms = 0;
    cfg.attention.group_observation_calls_per_day = 1;
    let sent = Mutex::new(Vec::new());
    db.publish("ws", &event("first")).await.unwrap();
    process(&db, &sent).await;
    for (id, expected) in [
        ("g1", TurnOutcome::ActionRecorded),
        ("g2", TurnOutcome::BudgetExhausted),
    ] {
        let e=serde_json::from_value(json!({"account":"bot","conversation":"group","conversation_kind":"group","kind":"message","actor":"someone","external_event_id":id,"hint":"background","content":{"text":"chat"}})).unwrap();
        db.publish("ws", &e).await.unwrap();
        let result = run_with_catalog(
            &db,
            &Fake { silent: false },
            &cfg.budget,
            (&cfg.turn, &cfg.attention),
            ("social", true),
            &Available,
            |_| async { ActionStatus::Succeeded },
        )
        .await
        .unwrap();
        assert_eq!(result, expected);
    }
    assert!(
        !db.observation_available("social", 1, &cfg.budget)
            .await
            .unwrap()
    );
    assert!(
        claim(&db, jiff::Timestamp::now().as_millisecond() + DAY, 2)
            .await
            .is_some()
    );
    let usage = db.runtime_status("social", &cfg).await.unwrap();
    assert_eq!(usage["group_observation"]["used"], 1);
    assert_eq!(usage["proactive"]["remaining"], 0);
}

#[tokio::test]
async fn failed_contact_backs_off_without_week_lock_or_losing_plain_text() {
    struct Proposal(bool);
    impl ModelDriver for Proposal {
        async fn step(&self, _: &Event) -> Result<ModelStep, String> {
            unreachable!()
        }
        async fn contact(&self, _: &ContactRequest) -> Result<ModelStep, String> {
            Ok(ModelStep {
                incomplete: self.0,
                text: "最近还在做陶杯吗？".into(),
                ..Default::default()
            })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let db = Inbox::open(&dir.path().join("state.db")).await.unwrap();
    let sent = Mutex::new(Vec::new());
    db.publish("ws", &event("first")).await.unwrap();
    process(&db, &sent).await;
    let due = jiff::Timestamp::now().as_millisecond() + 5 * 3_600_000;
    let first = claim(&db, due, 5).await.unwrap();
    assert_eq!(
        run_contact(&db, &Proposal(true), first).await.unwrap(),
        TurnOutcome::Silent
    );
    assert!(claim(&db, due + 60_000, 5).await.is_none());
    let retry = claim(&db, due + 3_600_000, 5).await.unwrap();
    assert_eq!(
        run_contact(&db, &Proposal(false), retry).await.unwrap(),
        TurnOutcome::ActionRecorded
    );
    process(&db, &sent).await;
    assert_eq!(sent.lock().unwrap().last().unwrap(), "最近还在做陶杯吗？");
}

#[tokio::test]
async fn wake_only_group_skips_background_and_keeps_explicit_wakes() {
    let dir = tempfile::tempdir().unwrap();
    let db = Inbox::open(&dir.path().join("state.db")).await.unwrap();
    let mut cfg =
        chat_core::config::Config::parse("[attention]\ngroup_observation_calls_per_day=0").unwrap();
    cfg.budget.proactive_cloud_calls_per_day = 5;
    for (id, hint, expected) in [
        ("first", "wake", TurnOutcome::ActionRecorded),
        ("chatter", "background", TurnOutcome::Idle),
        ("later", "wake", TurnOutcome::ActionRecorded),
    ] {
        let e=serde_json::from_value(json!({"account":"bot","conversation":"group","conversation_kind":"group","kind":"message","actor":"someone","external_event_id":id,"hint":hint,"content":{"text":"chat"}})).unwrap();
        db.publish("ws", &e).await.unwrap();
        let result = run_with_catalog(
            &db,
            &Fake { silent: false },
            &cfg.budget,
            (&cfg.turn, &cfg.attention),
            ("test", true),
            &Available,
            |_| async { ActionStatus::Succeeded },
        )
        .await
        .unwrap();
        assert_eq!(result, expected);
        assert!(db.pending(1).await.unwrap().is_empty());
    }
    assert_eq!(
        db.runtime_status("test", &cfg).await.unwrap()["proactive"]["used"],
        0
    );
}

#[tokio::test]
async fn wake_only_group_reads_chatter_as_history_without_authority_or_extra_calls() {
    fn group(id: &str, hint: &str, role: &str) -> Event {
        serde_json::from_value(json!({
            "account":"bot","conversation":"room","conversation_kind":"group",
            "kind":"message","actor":role,"actor_name":format!("speaker-{role}"),
            "external_event_id":id,"hint":hint,"delivery":"conversational",
            "authz":{"revision":"r1","role":role},"content":{"text":id}
        }))
        .unwrap()
    }
    struct Reader(Inbox, Mutex<Vec<String>>);
    impl ModelDriver for Reader {
        async fn step(&self, _: &Event) -> Result<ModelStep, String> {
            unreachable!()
        }
        async fn step_with_context(
            &self,
            ctx: &chat_core::context::TurnContext<'_>,
        ) -> Result<ModelStep, String> {
            let id = ctx.trigger.external_event_id.as_str();
            self.1.lock().unwrap().push(id.to_owned());
            assert_eq!(ctx.unread.len(), 1);
            assert_eq!(ctx.unread[0].actor, "admin");
            let texts: Vec<_> = ctx
                .history
                .iter()
                .filter(|e| e.role == "participant")
                .map(|e| e.content["content"]["text"].as_str().unwrap())
                .collect();
            match id {
                "wake" => {
                    assert_eq!(texts, ["about pottery", "blue glaze"]);
                    assert_eq!(ctx.history[0].content["actor_name"], "speaker-guest");
                    // This arrives during inference. It may inform a later wake,
                    // but must not invalidate the answer currently being written.
                    self.0
                        .publish("ws", &group("later chatter", "background", "admin"))
                        .await
                        .unwrap();
                }
                "interactive" => assert_eq!(
                    texts,
                    ["about pottery", "blue glaze", "wake", "later chatter"]
                ),
                _ => panic!("background input must not initiate inference"),
            }
            Ok(send("a reply"))
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let db = Inbox::open(&dir.path().join("state.db")).await.unwrap();
    let cfg = chat_core::config::Config::parse("[attention]\ngroup_observation_calls_per_day=0\ngroup_quiet_ms=0\npace_replies=false\n[budget]\nproactive_cloud_calls_per_day=5").unwrap();
    let reader = Reader(db.clone(), Mutex::default());
    let run = || {
        run_with_catalog(
            &db,
            &reader,
            &cfg.budget,
            (&cfg.turn, &cfg.attention),
            ("test", true),
            &Available,
            |_| async { ActionStatus::Succeeded },
        )
    };
    db.publish("ws", &group("about pottery", "background", "guest"))
        .await
        .unwrap();
    assert_eq!(run().await.unwrap(), TurnOutcome::Idle);
    assert!(db.pending(1).await.unwrap().is_empty());
    db.publish("ws", &group("blue glaze", "background", "guest"))
        .await
        .unwrap();
    for hint in ["wake", "interactive"] {
        db.publish("ws", &group(hint, hint, "admin")).await.unwrap();
        assert_eq!(run().await.unwrap(), TurnOutcome::ActionRecorded);
    }
    assert_eq!(*reader.1.lock().unwrap(), ["wake", "interactive"]);
    let usage = db.runtime_status("test", &cfg).await.unwrap();
    assert_eq!(usage["group_observation"]["used"], 0);
    assert_eq!(usage["proactive"]["used"], 0);
}

#[tokio::test]
async fn adaptive_contact_honors_quiet_pace_and_backs_off_after_silence() {
    let dir = tempfile::tempdir().unwrap();
    let db = Inbox::open(&dir.path().join("pace.db")).await.unwrap();
    db.publish("ws", &event("first")).await.unwrap();
    process(&db, &Mutex::new(Vec::new())).await;
    let now = jiff::Timestamp::now().as_millisecond();
    let hour = 3_600_000;
    assert!(claim(&db, now + hour, 10).await.is_none());
    assert!(
        db.claim_contact_with_pace(
            "friend",
            &scope(),
            now + 3 * hour,
            "social",
            &Budget {
                total_cloud_calls_per_day: 30,
                proactive_cloud_calls_per_day: 10
            },
            chat_core::config::ContactPace::Quiet
        )
        .await
        .unwrap()
        .is_none()
    );
    for at in [2, 4] {
        let request = claim(&db, now + at * hour, 10).await.unwrap();
        run_contact(&db, &Fake { silent: true }, request)
            .await
            .unwrap();
    }
    assert!(claim(&db, now + 6 * hour, 10).await.is_none());
    assert!(claim(&db, now + 10 * hour, 10).await.is_some());
}
