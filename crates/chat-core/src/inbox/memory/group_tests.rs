use super::*;
use crate::{config::Budget, inbox::MemoryIdentity};

async fn publish(
    db: &Inbox,
    scope: &Scope,
    actor: &str,
    id: &str,
    kind: &str,
    content: Value,
) -> PendingEvent {
    let event = serde_json::from_value(json!({
        "account":scope.account,"conversation":scope.conversation,"actor":actor,"actor_name":"小雨",
        "external_event_id":id,"kind":kind,
        "conversation_kind":if scope.conversation == "dm" { "direct" } else { "group" },
        "hint":"interactive","content":content
    }))
    .unwrap();
    let seq = db.publish(&scope.client_id, &event).await.unwrap().seq;
    PendingEvent {
        seq,
        client_id: scope.client_id.clone(),
        event,
    }
}

async fn attended(db: &Inbox, entry: &PendingEvent, day: i64, reply: Option<Value>) {
    sqlx::query("UPDATE events SET received_ms=?2 WHERE seq=?1")
        .bind(entry.seq)
        .bind(day * 86_400_000)
        .execute(&db.0)
        .await
        .unwrap();
    sqlx::query("INSERT INTO turns(event_seq,outcome) VALUES (?1,'silent')")
        .bind(entry.seq)
        .execute(&db.0)
        .await
        .unwrap();
    sqlx::query("INSERT INTO turn_events(turn_id,event_seq) VALUES (?1,?1)")
        .bind(entry.seq)
        .execute(&db.0)
        .await
        .unwrap();
    if let Some(payload) = reply {
        sqlx::query("INSERT INTO actions(event_seq,step_no,ordinal,payload,status) VALUES (?1,0,0,?2,'succeeded')")
            .bind(entry.seq).bind(payload.to_string()).execute(&db.0).await.unwrap();
    }
}

fn person<'a>(context: &'a Value, actor: &str) -> &'a Value {
    context["participants"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["actor"] == actor)
        .unwrap()
}

#[tokio::test]
async fn group_evidence_distinguishes_same_names_and_reuses_bound_identity() {
    let dir = tempfile::tempdir().unwrap();
    let db = Inbox::open(&dir.path().join("group.db")).await.unwrap();
    let dm = crate::inbox::memory::tests::scope("dm");
    let room = Scope {
        client_id: "other-platform".into(),
        conversation: "room".into(),
        ..dm.clone()
    };
    let private = publish(
        &db,
        &dm,
        "private-account",
        "private",
        "message",
        json!({"text":"私聊信息"}),
    )
    .await;
    sqlx::query("INSERT INTO contact_relationships(person_key,evidence_seq,reason,invited) VALUES('invited',?1,'test',1)")
        .bind(private.seq).execute(&db.0).await.unwrap();
    let friend = publish(&db, &room, "friend", "first", "message",
        json!({"text":"在这个群以后叫我阿雨，阿衡是我的室友", "parts":[{"type":"mention","actor":"stranger","name":"阿衡"}]})).await;
    let stranger = publish(
        &db,
        &room,
        "stranger",
        "second",
        "message",
        json!({"text":"晚上好", "reply_to":"first"}),
    )
    .await;

    for (scope, actor) in [(&dm, "private-account"), (&room, "friend")] {
        assert!(
            db.link_memory_identity(
                "same-person",
                &MemoryIdentity {
                    scope: scope.clone(),
                    actor: actor.into()
                }
            )
            .await
            .unwrap()
        );
    }
    let now = 200_000_000;
    let mut conn = db.0.acquire().await.unwrap();
    assert!(
        Inbox::save_memory_fact(
            &mut conn,
            private.seq,
            &super::super::MemoryProposal {
                topic: "私聊信息".into(),
                value: "只在私聊里说过的事实".into(),
                share_with_linked_dm: true,
                ttl_days: None,
            },
            now
        )
        .await
        .unwrap()
    );
    drop(conn);
    let mut deps = MemoryDependencies::default();
    let batch = [friend, stranger];
    let [friend, stranger] = &batch;
    let context = db
        .group_people_context(&room, &batch, now, &mut deps)
        .await
        .unwrap();
    assert_eq!(person(&context[0].content, "friend")["familiar"], true);
    assert!(
        !context[0]
            .content
            .to_string()
            .contains("只在私聊里说过的事实")
    );
    assert_eq!(person(&context[0].content, "stranger")["familiar"], false);
    assert_eq!(context[0].content["quotes"][0]["quotes_actor"], "friend");

    attended(&db, friend, 1, None).await;
    attended(&db, stranger, 2, None).await;
    assert!(db.run_local_maintenance(now).await.unwrap());
    let claim = db
        .claim_semantic_memory(now, "day", &Budget::default(), 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        claim.model_input()["evidence"][1]["group"]["quoted_actor"],
        "friend"
    );
    let output = serde_json::from_value(json!({"items":[{
        "topic":"称呼和室友","summary":"小雨说明了群昵称和室友","importance":2,"source_seqs":[friend.seq],
        "fact":{"topic":"dialogue.address","value":"阿雨","source_seq":friend.seq},
        "relationship":{"peer":"stranger","relation":"我的室友","source_seq":friend.seq}
    },{
        "topic":"错误身份","summary":"普通招呼","importance":1,"source_seqs":[stranger.seq],
        "fact":{"topic":"dialogue.address","value":"阿雨","source_seq":stranger.seq},
        "relationship":{"peer":"friend","relation":"晚上好","source_seq":stranger.seq}
    }]})).unwrap();
    db.complete_consolidation(claim, now, Ok(output))
        .await
        .unwrap();
    let context = db
        .group_people_context(&room, &batch, now, &mut deps)
        .await
        .unwrap();
    assert_eq!(
        person(&context[0].content, "friend")["notes"][0]["value"],
        "阿雨"
    );
    assert_eq!(person(&context[0].content, "stranger")["notes"], json!([]));
    assert_eq!(
        context[0].content["reported_relationships"],
        json!([{
            "reported_by":"friend","about":"stranger","relation":"我的室友"
        }])
    );
    let edges = db
        .admin_relationships(&crate::inbox::AdminMemoryFilter::default())
        .await
        .unwrap();
    assert_eq!(edges["items"][0]["actor_person"], "same-person");

    let check = publish(
        &db,
        &room,
        "friend",
        "check",
        "message",
        json!({"text":"在吗"}),
    )
    .await;
    attended(&db, &check, 3, None).await;
    let mut conn = db.0.acquire().await.unwrap();
    Inbox::record_memory_dependencies(&mut conn, check.seq, &deps)
        .await
        .unwrap();
    drop(conn);
    assert!(!db.turn_memory_invalidated(check.seq).await.unwrap());

    let revoke = serde_json::from_value(json!({
        "account":room.account,"conversation":room.conversation,"actor":"friend",
        "external_event_id":"revoke","kind":"message.retract","conversation_kind":"group",
        "relates_to":"first","content":{}
    }))
    .unwrap();
    db.publish(&room.client_id, &revoke).await.unwrap();
    assert!(db.turn_memory_invalidated(check.seq).await.unwrap());
    let [_, stranger] = batch;
    let next = publish(
        &db,
        &room,
        "friend",
        "next",
        "message",
        json!({"text":"下次再聊"}),
    )
    .await;
    let context = db
        .group_people_context(&room, &[next, stranger], now, &mut deps)
        .await
        .unwrap();
    assert_eq!(person(&context[0].content, "friend")["notes"], json!([]));
    assert_eq!(context[0].content["reported_relationships"], json!([]));
    assert_eq!(context[0].content["quotes"], json!([]));
}

#[tokio::test]
async fn room_familiarity_requires_successful_targeted_replies_on_multiple_days() {
    let dir = tempfile::tempdir().unwrap();
    let db = Inbox::open(&dir.path().join("group.db")).await.unwrap();
    let room = crate::inbox::memory::tests::scope("room");
    let first = publish(&db, &room, "a", "one", "message", json!({"text":"晚上好"})).await;
    let second = publish(&db, &room, "a", "two", "message", json!({"text":"谢谢"})).await;
    let peer = publish(
        &db,
        &room,
        "b",
        "three",
        "message",
        json!({"text":"大家好"}),
    )
    .await;
    attended(
        &db,
        &first,
        1,
        Some(json!({"client_id":"client","account":"bot","conversation":"room","reply_to":"one"})),
    )
    .await;
    attended(
        &db,
        &second,
        2,
        Some(json!({"client_id":"client","account":"bot","conversation":"room","text":"大家好"})),
    )
    .await;
    sqlx::query("INSERT INTO turn_events(turn_id,event_seq) VALUES (?1,?2)")
        .bind(second.seq)
        .bind(peer.seq)
        .execute(&db.0)
        .await
        .unwrap();
    let days: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT utc_day FROM group_reply_days WHERE actor='a'")
            .fetch_all(&db.0)
            .await
            .unwrap();
    assert_eq!(days.len(), 1);

    sqlx::query("UPDATE actions SET payload=json_set(payload,'$.reply_to','two') WHERE event_seq=? AND ordinal=0")
        .bind(second.seq).execute(&db.0).await.unwrap();
    assert!(db.run_local_maintenance(200_000_000).await.unwrap());
    let claim = db
        .claim_semantic_memory(200_000_000, "day", &Budget::default(), 1)
        .await
        .unwrap()
        .unwrap();
    let output = serde_json::from_value(json!({"items":[
        {"topic":"群内问候","summary":"持续交流","importance":2,"source_seqs":[second.seq],"group_familiar_source":second.seq}
    ]})).unwrap();
    db.complete_consolidation(claim, 200_000_000, Ok(output))
        .await
        .unwrap();
    let mut deps = MemoryDependencies::default();
    let context = db
        .group_people_context(&room, &[first, peer], 200_000_000, &mut deps)
        .await
        .unwrap();
    assert_eq!(person(&context[0].content, "a")["familiar"], true);
    assert_eq!(person(&context[0].content, "b")["familiar"], false);
}
