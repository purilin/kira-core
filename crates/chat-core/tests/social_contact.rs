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
    assert!(claim(&db, due + 9 * DAY, 10).await.is_none());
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
