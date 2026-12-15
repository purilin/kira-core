//! Exercise the empty-inbox path through the same durable outbox as ordinary replies.
use chat_core::{
    catalog::{Catalog, Scope},
    config::{Attention, Budget, ContactPace, Turn},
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
        let tool = req.send_tool();
        assert_eq!(tool.name, "message_send");
        assert_eq!(tool.schema["properties"], json!({"text":{"type":"string"}}));
        assert_eq!(tool.schema["required"], json!(["text"]));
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
        (person == "friend" || person.starts_with("chat_wait:")) && target == &scope()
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
    let id = first.turn_id();
    assert_eq!(
        run_contact(&db, &Proposal(true), first).await.unwrap(),
        TurnOutcome::Silent
    );
    assert_eq!(
        db.admin_turn(id).await.unwrap().unwrap()["outcome"],
        "incomplete"
    );
    assert!(claim(&db, due + 1_800_000 - 1, 5).await.is_none());
    let retry = claim(&db, due + 1_800_000, 5).await.unwrap();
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
async fn adaptive_contact_honors_quiet_pace_and_rechecks_without_escalating() {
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
            ContactPace::Quiet
        )
        .await
        .unwrap()
        .is_none()
    );
    for at in [2, 4, 6, 8] {
        let due = now + at * hour;
        if at > 2 {
            assert!(claim(&db, due - 1, 10).await.is_none());
        }
        let request = claim(&db, due, 10).await.unwrap();
        assert_eq!(
            run_contact(&db, &Fake { silent: true }, request)
                .await
                .unwrap(),
            TurnOutcome::Silent
        );
    }
    db.close().await;
    let db = Inbox::open(&dir.path().join("pace.db")).await.unwrap();
    assert!(claim(&db, now + 10 * hour - 1, 10).await.is_none());
    // Four decisions spent four calls. Eligibility checks don't spend any.
    assert!(claim(&db, now + 10 * hour, 4).await.is_none());
    let next = claim(&db, now + 10 * hour, 5).await.unwrap();
    assert_eq!(
        run_contact(&db, &Fake { silent: false }, next)
            .await
            .unwrap(),
        TurnOutcome::ActionRecorded
    );
    let sent = Mutex::new(Vec::new());
    process(&db, &sent).await;
    assert_eq!(*sent.lock().unwrap(), ["陶杯做好了吗？"]);
    assert!(claim(&db, now + 5 * DAY, 10).await.is_none());
}

#[tokio::test]
async fn quiet_and_frequent_keep_their_own_silence_intervals() {
    let hour = 3_600_000;
    for (pace, interval) in [
        (ContactPace::Frequent, hour),
        (ContactPace::Quiet, 6 * hour),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let db = Inbox::open(&dir.path().join("pace.db")).await.unwrap();
        db.publish("ws", &event("first")).await.unwrap();
        process(&db, &Mutex::new(Vec::new())).await;
        let start = jiff::Timestamp::now().as_millisecond() + 4 * hour;
        let budget = Budget {
            total_cloud_calls_per_day: 10,
            proactive_cloud_calls_per_day: 10,
        };
        let get = async |at| {
            db.claim_contact_with_pace("friend", &scope(), at, "social", &budget, pace)
                .await
                .unwrap()
        };
        for n in 0..4 {
            let due = start + n * interval;
            if n > 0 {
                assert!(get(due - 1).await.is_none());
            }
            let request = get(due).await.unwrap();
            run_contact(&db, &Fake { silent: true }, request)
                .await
                .unwrap();
        }
    }
}

#[tokio::test]
async fn new_thought_can_advance_one_reconsideration_but_cannot_keep_waking_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("thought.db");
    let db = Inbox::open(&path).await.unwrap();
    db.publish("ws", &event("first")).await.unwrap();
    process(&db, &Mutex::new(Vec::new())).await;
    let now = jiff::Timestamp::now().as_millisecond();
    let first = now + 2 * 3_600_000;
    let silent = Fake { silent: true };
    run_contact(&db, &silent, claim(&db, first, 10).await.unwrap())
        .await
        .unwrap();
    // A thought about the existing conversation appeared after the decision.
    let pool =
        sqlx::SqlitePool::connect_with(sqlx::sqlite::SqliteConnectOptions::new().filename(&path))
            .await
            .unwrap();
    sqlx::query(
        "INSERT INTO contact_thoughts(source_seq,person_key,thought,expires_ms)
                 SELECT seq,'friend','陶杯',? FROM events WHERE external_id='first'",
    )
    .bind(now + DAY)
    .execute(&pool)
    .await
    .unwrap();
    let fresh = first + 45 * 60_000;
    assert!(claim(&db, fresh - 1, 10).await.is_none());
    let request = claim(&db, fresh, 10).await.unwrap();
    run_contact(&db, &silent, request).await.unwrap();
    assert!(claim(&db, fresh + 45 * 60_000, 10).await.is_none());
    assert!(claim(&db, fresh + 2 * 3_600_000, 10).await.is_some());
}

struct Pause(bool);
impl ModelDriver for Pause {
    async fn step(&self, _: &Event) -> Result<ModelStep, String> {
        unreachable!()
    }
    async fn complete(
        &self,
        req: &chat_core::model::ModelRequest<'_>,
    ) -> Result<ModelStep, String> {
        let tool = req.tools.iter().find(|t| t.name == "message_send").unwrap();
        assert_eq!(tool.schema["properties"].get("chat_wait").is_some(), self.0);
        let mut s = send("杯子烧好了吗？");
        s.calls[0].arguments.as_mut().unwrap()["chat_wait"] = json!({"note":"聊釉色"});
        Ok(s)
    }
    async fn contact(&self, req: &ContactRequest) -> Result<ModelStep, String> {
        let (check, limit) = req.check_progress().unwrap();
        assert_eq!(req.thought.as_deref(), Some("聊釉色"));
        assert_eq!(req.tools().len(), if check < limit { 2 } else { 1 });
        let mut s = send("我还想到一种釉色");
        if check == 1 && limit > 1 {
            s.calls[0].name = "conversation_wait".into();
            s.calls[0].arguments = Some(json!({"note":"聊釉色","minutes":2}));
        } else {
            s.calls[0].arguments.as_mut().unwrap()["chat_wait"] = json!({"note":"聊釉色"});
        }
        Ok(s)
    }
}
fn wait_settings() -> Attention {
    Attention {
        pace_replies: false,
        direct_quiet_ms: 0,
        ..Default::default()
    }
}
fn wait_budget() -> Budget {
    Budget {
        total_cloud_calls_per_day: 20,
        proactive_cloud_calls_per_day: 6,
    }
}
async fn initiate(db: &Inbox, id: &str, chat: bool, succeeds: bool) {
    use chat_core::event::Delivery;
    let mut e = event(id);
    e.conversation_options.delivery = Some(if chat {
        Delivery::Conversational
    } else {
        Delivery::Immediate
    });
    db.publish("ws", &e).await.unwrap();
    let result = run_with_catalog(
        db,
        &Pause(chat),
        &wait_budget(),
        (&Turn::default(), &wait_settings()),
        ("test", false),
        &Available,
        |action| {
            assert_eq!(action.text, "杯子烧好了吗？");
            async move {
                if succeeds {
                    ActionStatus::Succeeded
                } else {
                    ActionStatus::Rejected
                }
            }
        },
    )
    .await
    .unwrap();
    assert_eq!(result, TurnOutcome::ActionRecorded);
}

#[tokio::test]
async fn private_pause_survives_restart_and_never_resets_the_check_count() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wait.db");
    let db = Inbox::open(&path).await.unwrap();
    initiate(&db, "start", true, true).await;
    let now = jiff::Timestamp::now().as_millisecond();
    assert!(db.due_chat_waits(now + 240_000).await.unwrap().is_empty());
    db.close().await;
    let db = Inbox::open(&path).await.unwrap();
    let due = now + 310_000;
    let settings = wait_settings();
    let budget = wait_budget();
    for check in 1..=3 {
        let waits = db.due_chat_waits(due).await.unwrap();
        assert_eq!(waits.len(), 1);
        let anchor = waits[0].0;
        assert!(
            db.claim_chat_wait(anchor, due, "test", &Budget::default(), &settings)
                .await
                .unwrap()
                .is_none()
        );
        let claim = db
            .claim_chat_wait(anchor, due, "test", &budget, &settings)
            .await
            .unwrap()
            .unwrap();
        assert!(
            db.claim_chat_wait(anchor, due, "test", &budget, &settings)
                .await
                .unwrap()
                .is_none()
        );
        let outcome = run_contact(&db, &Pause(true), claim).await.unwrap();
        if check == 1 {
            assert_eq!(outcome, TurnOutcome::Silent);
            assert_eq!(db.due_chat_waits(now + 130_000).await.unwrap().len(), 1);
        } else {
            assert_eq!(outcome, TurnOutcome::ActionRecorded);
            assert!(db.due_chat_waits(due).await.unwrap().is_empty());
            assert!(
                chat_core::turn::run_outbox_once(&db, &Available, &settings, |_| async {
                    ActionStatus::Succeeded
                })
                .await
                .unwrap()
            );
        }
    }
    assert!(db.due_chat_waits(due).await.unwrap().is_empty());
}

#[tokio::test]
async fn immediate_failed_and_interrupted_replies_do_not_continue() {
    let dir = tempfile::tempdir().unwrap();
    let db = Inbox::open(&dir.path().join("wait.db")).await.unwrap();
    let due = jiff::Timestamp::now().as_millisecond() + 310_000;
    initiate(&db, "fast", false, true).await;
    assert!(db.due_chat_waits(due).await.unwrap().is_empty());
    initiate(&db, "failed", true, false).await;
    assert!(db.due_chat_waits(due).await.unwrap().is_empty());
    initiate(&db, "first", true, true).await;
    assert_eq!(db.due_chat_waits(due).await.unwrap().len(), 1);
    db.publish("ws", &event("interrupt")).await.unwrap();
    assert!(db.due_chat_waits(due).await.unwrap().is_empty());
    process(&db, &Mutex::default()).await;
    initiate(&db, "second", true, true).await;
    let anchor = db.due_chat_waits(due).await.unwrap()[0].0;
    let settings = Attention {
        max_checks: 1,
        ..wait_settings()
    };
    let claim = db
        .claim_chat_wait(anchor, due, "test", &wait_budget(), &settings)
        .await
        .unwrap()
        .unwrap();
    db.publish("ws", &event("interrupt again")).await.unwrap();
    assert_eq!(
        run_contact(&db, &Pause(true), claim).await.unwrap(),
        TurnOutcome::Silent
    );
    assert!(db.due_chat_waits(due).await.unwrap().is_empty());
}
