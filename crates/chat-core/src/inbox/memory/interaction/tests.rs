use super::super::{
    DAY_MS,
    tests::{event, scope},
};
use crate::{config::Budget, event::Event, inbox::Inbox};

async fn attended(db: &Inbox, seq: i64, day: i64) {
    sqlx::query("UPDATE events SET received_ms=? WHERE seq=?")
        .bind(day * DAY_MS)
        .bind(seq)
        .execute(&db.0)
        .await
        .unwrap();
    sqlx::query("INSERT INTO turns(event_seq,outcome) VALUES(?,'action_recorded')")
        .bind(seq)
        .execute(&db.0)
        .await
        .unwrap();
    sqlx::query("INSERT INTO turn_events(turn_id,event_seq) VALUES(?1,?1)")
        .bind(seq)
        .execute(&db.0)
        .await
        .unwrap();
}

async fn reply(db: &Inbox, seq: i64, n: i64, target: &str, status: &str) {
    let payload = serde_json::json!({"client_id":"client","account":"bot","conversation":target,
        "text":format!("reply {n} in {target}")});
    sqlx::query("INSERT INTO actions(event_seq,step_no,ordinal,payload,status) VALUES(?,0,?,?,?)")
        .bind(seq)
        .bind(n)
        .bind(payload.to_string())
        .bind(status)
        .execute(&db.0)
        .await
        .unwrap();
}

#[tokio::test]
async fn familiar_nomination_requires_distinct_days_of_delivered_private_replies() {
    let dir = tempfile::tempdir().unwrap();
    let db = Inbox::open(&dir.path().join("relationship.db"))
        .await
        .unwrap();
    let first = event(&db, "A", "a", "first").await;
    let second = event(&db, "A", "a", "second").await;
    let third = event(&db, "A", "a", "third").await;
    for (day, seq) in [(1, first), (1, second), (2, third)] {
        attended(&db, seq, day).await;
    }
    for n in 0..3 {
        reply(&db, first, n, "A", "succeeded").await;
    }
    reply(&db, second, 0, "A", "succeeded").await;
    reply(&db, third, 0, "B", "succeeded").await;
    reply(&db, third, 1, "A", "rejected").await;
    reply(&db, third, 2, "A", "superseded").await;
    let mut txn = db.0.begin().await.unwrap();
    assert!(
        !Inbox::save_relationship(&mut txn, "friend", third, "friendly", false)
            .await
            .unwrap()
    );
    txn.commit().await.unwrap();
    reply(&db, third, 3, "A", "succeeded").await;
    let mut txn = db.0.begin().await.unwrap();
    assert!(
        Inbox::save_relationship(&mut txn, "friend", third, "friendly", false)
            .await
            .unwrap()
    );
    txn.commit().await.unwrap();
    assert!(
        db.relationship_available("friend", &scope("A"))
            .await
            .unwrap()
    );
    let retract: Event = serde_json::from_value(serde_json::json!({
        "account":"bot","conversation":"A","actor":"a","external_event_id":"r3","relates_to":"third",
        "kind":"message.retract","conversation_kind":"direct","content":{}
    })).unwrap();
    db.publish("client", &retract).await.unwrap();
    assert!(db.relationship_routes().await.unwrap().is_empty());
}

#[tokio::test]
async fn idle_consolidation_waits_for_the_reply_receipt_before_spending_budget() {
    let dir = tempfile::tempdir().unwrap();
    let db = Inbox::open(&dir.path().join("idle.db")).await.unwrap();
    let seq = event(&db, "A", "a", "question").await;
    attended(&db, seq, 2).await;
    reply(&db, seq, 0, "A", "pending").await;
    assert!(db.run_local_maintenance(100).await.unwrap());
    let budget = Budget {
        total_cloud_calls_per_day: 3,
        proactive_cloud_calls_per_day: 0,
    };
    assert!(
        db.claim_semantic_memory(101, "day", &budget, 1)
            .await
            .unwrap()
            .is_none()
    );
    sqlx::query("UPDATE actions SET status='succeeded'")
        .execute(&db.0)
        .await
        .unwrap();
    assert!(
        db.claim_semantic_memory(102, "day", &budget, 1)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn idle_request_separates_delivered_exchanges_from_user_fact_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let db = Inbox::open(&dir.path().join("idle.db")).await.unwrap();
    let budget = Budget {
        total_cloud_calls_per_day: 10,
        proactive_cloud_calls_per_day: 0,
    };
    for day in 1..=4 {
        let seq = if day == 4 {
            let event = serde_json::from_value(serde_json::json!({
                "account":"bot","conversation":"A","actor":"a","external_event_id":"grounding",
                "kind":"message","conversation_kind":"direct",
                "content":{"text":"以后请用 Markdown，列表。小　雨是我的同事。"}
            }))
            .unwrap();
            db.publish("client", &event).await.unwrap().seq
        } else {
            event(&db, "A", "a", &format!("message-{day}")).await
        };
        attended(&db, seq, day).await;
        if day < 4 {
            reply(&db, seq, 0, "A", "succeeded").await;
            reply(&db, seq, 1, "A", "succeeded").await;
        } else {
            reply(&db, seq, 0, "wrong-room", "succeeded").await;
        }
        if day == 1 {
            db.run_local_maintenance(100).await.unwrap();
            let early = db
                .claim_semantic_memory(100, "day", &budget, 4)
                .await
                .unwrap()
                .unwrap();
            db.complete_consolidation(
                early,
                101,
                Ok(serde_json::from_value(serde_json::json!({"items":[]})).unwrap()),
            )
            .await
            .unwrap();
        }
    }
    db.run_local_maintenance(200).await.unwrap();
    let claim = db
        .claim_semantic_memory(200, "day", &budget, 4)
        .await
        .unwrap()
        .unwrap();
    let input = claim.model_input();
    let stats = &input["private_interaction"];
    assert_eq!(stats["speaker_days"], 4);
    assert_eq!(stats["replied_turns"], 3);
    assert_eq!(stats["mutual_days"], 3);
    let pairs = stats["examples"].as_array().unwrap();
    assert_eq!(pairs.len(), 2);
    assert_eq!(pairs[0]["speaker"], "A grounded fact.");
    assert_eq!(pairs[0]["assistant"], "reply 0 in A");
    assert!(!input["evidence"].to_string().contains("reply 0"));
    assert!(!input.to_string().contains("wrong-room"));
    let source = claim
        .evidence
        .iter()
        .find(|e| e.text.contains("Markdown"))
        .unwrap()
        .seq;
    let wrong_source = claim.evidence.iter().find(|e| e.seq != source).unwrap().seq;
    let proposal = serde_json::json!({"items":[
        {"topic":"update","summary":"chat","importance":2,"source_seqs":[source],"familiar":true,
         "fact":{"topic":"invented","value":"reply 0 in A","source_seq":source}},
        {"topic":"format","summary":"shared a reply preference","importance":2,"source_seqs":[source],
         "fact":{"topic":"dialogue.format","value":"markdown,列表","source_seq":source},
         "relationship":{"peer":"小雨","relation":"同 事","source_seq":source}},
        {"topic":"wrong citation","summary":"unsupported details","importance":2,
         "source_seqs":[source,wrong_source],
         "fact":{"topic":"wrong","value":"Markdown，列表","source_seq":wrong_source},
         "relationship":{"peer":"小雨","relation":"同事","source_seq":wrong_source}}
    ]});
    db.complete_consolidation(claim, 201, Ok(serde_json::from_value(proposal).unwrap()))
        .await
        .unwrap();
    assert_eq!(db.relationship_routes().await.unwrap().len(), 1);
    let facts = db.list_memories(10, None).await.unwrap();
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0].value, "Markdown，列表");
    let profile = db.dialogue_profile(&scope("A"), "a", 202).await.unwrap();
    assert_eq!(
        profile,
        [(facts[0].fact_id, "format".into(), "Markdown，列表".into())]
    );
    let edges: Vec<(String, String, i64)> =
        sqlx::query_as("SELECT peer,relation,source_seq FROM memory_relationship_edges")
            .fetch_all(&db.0)
            .await
            .unwrap();
    assert_eq!(edges, [("小　雨".into(), "同事".into(), source)]);
}

#[tokio::test]
async fn a_mixed_actor_batch_and_a_group_reply_do_not_prove_private_familiarity() {
    let dir = tempfile::tempdir().unwrap();
    let db = Inbox::open(&dir.path().join("actors.db")).await.unwrap();
    let first = event(&db, "A", "a", "first").await;
    attended(&db, first, 1).await;
    reply(&db, first, 0, "A", "succeeded").await;
    let mixed = event(&db, "A", "a", "mixed").await;
    attended(&db, mixed, 2).await;
    let other = event(&db, "A", "b", "other participant").await;
    sqlx::query("INSERT INTO turn_events(turn_id,event_seq) VALUES(?,?)")
        .bind(mixed)
        .bind(other)
        .execute(&db.0)
        .await
        .unwrap();
    reply(&db, mixed, 0, "A", "succeeded").await;
    let group: Event = serde_json::from_value(serde_json::json!({
        "account":"bot","conversation":"A","actor":"a","external_event_id":"group",
        "kind":"message","conversation_kind":"group","content":{"text":"group conversation"}
    }))
    .unwrap();
    let seq = db.publish("client", &group).await.unwrap().seq;
    attended(&db, seq, 3).await;
    reply(&db, seq, 0, "A", "succeeded").await;
    db.run_local_maintenance(100).await.unwrap();
    let budget = Budget {
        total_cloud_calls_per_day: 10,
        proactive_cloud_calls_per_day: 0,
    };
    let group_claim = db
        .claim_semantic_memory(100, "day", &budget, 4)
        .await
        .unwrap()
        .unwrap();
    assert!(
        group_claim
            .model_input()
            .get("private_interaction")
            .is_none()
    );
    db.complete_semantic_memory(group_claim, 101, Ok(None))
        .await
        .unwrap();
    let current = event(&db, "A", "a", "current").await;
    attended(&db, current, 4).await;
    db.run_local_maintenance(200).await.unwrap();
    let claim = db
        .claim_semantic_memory(200, "day", &budget, 4)
        .await
        .unwrap()
        .unwrap();
    let stats = &claim.model_input()["private_interaction"];
    assert_eq!(stats["mutual_days"], 1);
    assert_eq!(stats["replied_turns"], 1);
    let mut txn = db.0.begin().await.unwrap();
    assert!(
        !Inbox::save_relationship(&mut txn, "friend", current, "friendly", false)
            .await
            .unwrap()
    );
    assert!(
        Inbox::save_relationship(&mut txn, "friend", current, "explicit invitation", true)
            .await
            .unwrap()
    );
    txn.commit().await.unwrap();
    assert!(
        db.relationship_available("friend", &scope("A"))
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn two_days_of_one_sided_messages_are_not_familiarity() {
    let dir = tempfile::tempdir().unwrap();
    let db = Inbox::open(&dir.path().join("relationship.db"))
        .await
        .unwrap();
    let first = event(&db, "A", "a", "first").await;
    let second = event(&db, "A", "a", "second").await;
    sqlx::query("UPDATE events SET received_ms=seq*86400000 WHERE seq IN (?,?)")
        .bind(first)
        .bind(second)
        .execute(&db.0)
        .await
        .unwrap();
    let mut txn = db.0.begin().await.unwrap();
    Inbox::save_relationship(&mut txn, "friend", second, "friendly", false)
        .await
        .unwrap();
    txn.commit().await.unwrap();
    assert!(db.relationship_routes().await.unwrap().is_empty());
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM contact_relationships")
        .fetch_one(&db.0)
        .await
        .unwrap();
    assert_eq!(
        count, 0,
        "an unsupported nomination must not silently activate later"
    );
}
