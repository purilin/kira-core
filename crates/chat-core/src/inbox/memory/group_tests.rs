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
async fn account_actor_scope_reuses_familiarity_and_existing_bindings() {
    use crate::inbox::{ActorScope, AdminMemoryFilter};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("group.db");
    let db = Inbox::open(&path).await.unwrap();
    let dm = crate::inbox::memory::tests::scope("dm");
    let room = Scope {
        conversation: "room".into(),
        ..dm.clone()
    };
    let other_account = Scope {
        account: "other".into(),
        ..room.clone()
    };
    let other_client = Scope {
        client_id: "other-client".into(),
        ..room.clone()
    };
    db.issue(&dm.client_id, "test", "token").await.unwrap();
    db.issue(&other_client.client_id, "other", "other-token")
        .await
        .unwrap();
    let private = publish(
        &db,
        &dm,
        "alice",
        "private",
        "message",
        json!({"text":"来找我聊天"}),
    )
    .await;
    sqlx::query("INSERT INTO contact_relationships(person_key,evidence_seq,reason,invited) VALUES('invited',?1,'test',1)")
        .bind(private.seq).execute(&db.0).await.unwrap();
    let is_familiar = |db: Inbox, scope: Scope| async move {
        let event = publish(
            &db,
            &scope,
            "alice",
            "group-hello",
            "message",
            json!({"text":"你好"}),
        )
        .await;
        let context = db
            .group_people_context(&scope, &[event], 0, &mut MemoryDependencies::default())
            .await
            .unwrap();
        person(&context[0].content, "alice")["familiar"]
            .as_bool()
            .unwrap()
    };
    assert!(!is_familiar(db.clone(), room.clone()).await);
    let accounts = [dm.account.clone(), other_account.account.clone()]
        .into_iter()
        .collect();
    db.set_actor_scope(&dm.client_id, &accounts, ActorScope::Account)
        .await
        .unwrap();
    db.set_actor_scope(&other_client.client_id, &accounts, ActorScope::Account)
        .await
        .unwrap();
    drop(db);
    let db = Inbox::open(&path).await.unwrap();
    assert!(is_familiar(db.clone(), room.clone()).await);
    assert!(!is_familiar(db.clone(), other_account).await);
    assert!(!is_familiar(db.clone(), other_client.clone()).await);

    let group_source = publish(
        &db,
        &room,
        "alice",
        "group-name",
        "message",
        json!({"text":"这里叫我小雨"}),
    )
    .await;
    let proposal = super::super::MemoryProposal {
        topic: "dialogue.address".into(),
        value: "小雨".into(),
        share_with_linked_dm: false,
        ttl_days: None,
    };
    let mut conn = db.0.acquire().await.unwrap();
    assert!(
        Inbox::save_scoped_memory_fact(&mut conn, group_source.seq, &proposal, 1, true)
            .await
            .unwrap()
    );
    drop(conn);
    attended(&db, &group_source, 1, Some(json!({
        "client_id":room.client_id,"account":room.account,"conversation":room.conversation,"reply_to":"group-name"
    }))).await;
    let next = publish(
        &db,
        &room,
        "alice",
        "group-next",
        "message",
        json!({"text":"又见面了"}),
    )
    .await;
    attended(&db, &next, 2, Some(json!({
        "client_id":room.client_id,"account":room.account,"conversation":room.conversation,"reply_to":"group-next"
    }))).await;
    sqlx::query("INSERT INTO group_familiarity(source_seq) VALUES (?)")
        .bind(next.seq)
        .execute(&db.0)
        .await
        .unwrap();
    let graph = db
        .admin_relationships(&AdminMemoryFilter::default())
        .await
        .unwrap();
    let edges = graph["items"].as_array().unwrap();
    assert_eq!(edges.len(), 2);
    assert!(
        edges
            .iter()
            .all(|edge| edge["account_actor"] == true && edge["actor"] == "alice")
    );

    for scope in [dm.clone(), other_client.clone()] {
        let identity = MemoryIdentity {
            scope,
            actor: "alice".into(),
        };
        assert!(
            db.link_memory_identity("alice-person", &identity)
                .await
                .unwrap()
        );
    }
    let graph = db
        .admin_relationships(&AdminMemoryFilter::default())
        .await
        .unwrap();
    assert!(
        graph["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|edge| edge["actor_person"] == "alice-person")
    );
    assert!(is_familiar(db.clone(), other_client).await);

    db.set_actor_scope(&dm.client_id, &accounts, ActorScope::Conversation)
        .await
        .unwrap();
    let graph = db
        .admin_relationships(&AdminMemoryFilter::default())
        .await
        .unwrap();
    assert_eq!(graph["items"][0]["account_actor"], false);
    assert!(graph["items"][0]["actor_person"].is_null());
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
            "reported_by":"friend","about":"stranger","relation":"我的室友","confidence":"confirmed"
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
    assert_eq!(
        person(&context[0].content, "a")["relationship_to_kira"]["relation"],
        "familiar"
    );
    assert_eq!(
        person(&context[0].content, "a")["relationship_to_kira"]["confidence"],
        "inferred"
    );
    assert_eq!(person(&context[0].content, "b")["familiar"], false);
}

#[tokio::test]
async fn historical_group_cards_can_create_edges_and_explicit_or_manual_confirmation_wins() {
    use crate::inbox::{AdminMemoryFilter, AdminRelationshipChange};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.db");
    let legacy = crate::inbox::migration_tests::legacy_pool(&path, 30).await;
    let room = crate::inbox::memory::tests::scope("room");
    let now = jiff::Timestamp::now().as_millisecond();
    let raw_message = |actor: &str, name: &str, id: &str, text: &str| {
        json!({
            "account":room.account,"conversation":room.conversation,"actor":actor,"actor_name":name,
            "external_event_id":id,"kind":"message","conversation_kind":"group","content":{"text":text}
        })
    };
    let old = [
        raw_message("developer", "临雀", "dev", "大家好"),
        raw_message("bot-moon", "BOT 月白（临雀开发）", "moon", "早上好"),
    ];
    let mut seqs = Vec::new();
    for event in old {
        let seq: i64 = sqlx::query_scalar(
            "INSERT INTO events(client_id,account,external_id,payload,received_ms)
             VALUES (?1,?2,?3,?4,?5) RETURNING seq",
        )
        .bind(&room.client_id)
        .bind(&room.account)
        .bind(event["external_event_id"].as_str())
        .bind(event.to_string())
        .bind(now)
        .fetch_one(&legacy)
        .await
        .unwrap();
        seqs.push(seq);
    }
    legacy.close().await;
    let db = Inbox::open(&path).await.unwrap();
    assert!(db.run_local_maintenance(now).await.unwrap());

    let consolidate = |seq: i64, peer: &str, relation: &str, confidence: &str| {
        serde_json::from_value(json!({"items":[{
            "topic":"月白的关系","summary":"机器人与开发者的关系","importance":2,"source_seqs":[seq],
            "relationship":{"peer":peer,"relation":relation,"source_seq":seq,"confidence":confidence}
        }]})).unwrap()
    };
    let filter = AdminMemoryFilter::default();
    let claim = db
        .claim_semantic_memory(now, "test", &Budget::default(), 8)
        .await
        .unwrap()
        .unwrap();
    assert!(
        claim.model_input()["group_people"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["actor"] == "developer" && p["name"] == "临雀")
    );
    db.complete_consolidation(
        claim,
        now,
        Ok(consolidate(seqs[1], "developer", "开发者", "inferred")),
    )
    .await
    .unwrap();
    let graph = db.admin_relationships(&filter).await.unwrap();
    assert_eq!(graph["items"][0]["confidence"], "inferred");
    assert_eq!(graph["items"][0]["peer_name"], "临雀");
    let source_episode = graph["items"][0]["episode_id"].as_i64().unwrap();
    let source: String = sqlx::query_scalar(
        "SELECT source_seqs FROM memory_episodes WHERE id=? AND relationship_only AND NOT shareable",
    ).bind(source_episode).fetch_one(&db.0).await.unwrap();
    assert_eq!(serde_json::from_str::<Value>(&source).unwrap(), json!(seqs));

    let consolidate_new = |id, text, relation, confidence| {
        let room = &room;
        let db = &db;
        async move {
            let msg = publish(
                db,
                room,
                "bot-moon",
                id,
                "message",
                json!({
                    "parts":[{"type":"mention","actor":"developer"},{"type":"text","text":text}]
                }),
            )
            .await;
            attended(db, &msg, now / 86_400_000, None).await;
            assert!(db.run_local_maintenance(now).await.unwrap());
            let claim = db
                .claim_semantic_memory(now, "test", &Budget::default(), 8)
                .await
                .unwrap()
                .unwrap();
            db.complete_consolidation(
                claim,
                now,
                Ok(consolidate(msg.seq, "developer", relation, confidence)),
            )
            .await
            .unwrap();
        }
    };
    consolidate_new("explicit", "这是我的维护者", "维护者", "confirmed").await;
    let graph = db.admin_relationships(&filter).await.unwrap();
    assert_eq!(graph["items"].as_array().unwrap().len(), 1);
    assert_eq!(graph["items"][0]["confidence"], "confirmed");
    assert_eq!(graph["items"][0]["relation"], "维护者");

    let edge = graph["items"][0]["id"].as_i64().unwrap();
    db.edit_admin_relationship(
        edge,
        &AdminRelationshipChange {
            expected_revision: 0,
            peer: None,
            relation: Some("项目维护者".into()),
            retire: false,
        },
    )
    .await
    .unwrap();
    consolidate_new("later", "这是我的同事", "同事", "confirmed").await;
    let graph = db.admin_relationships(&filter).await.unwrap();
    assert_eq!(graph["items"].as_array().unwrap().len(), 1);
    assert_eq!(graph["items"][0]["id"], edge);
    assert_eq!(graph["items"][0]["relation"], "项目维护者");
    assert_eq!(graph["items"][0]["revision"], 1);
}

#[tokio::test]
async fn graph_and_model_include_scoped_relationships_with_kira() {
    use crate::inbox::AdminMemoryFilter;

    let dir = tempfile::tempdir().unwrap();
    let db = Inbox::open(&dir.path().join("kira.db")).await.unwrap();
    let room = crate::inbox::memory::tests::scope("room");
    let dm = crate::inbox::memory::tests::scope("dm");
    let claim_message = publish(
        &db,
        &room,
        "developer",
        "role",
        "message",
        json!({
            "parts":[{"type":"mention","actor":"bot"},{"type":"text","text":"我是你的开发者"}]
        }),
    )
    .await;
    attended(&db, &claim_message, 1, None).await;
    let invitation = publish(
        &db,
        &dm,
        "guest",
        "invitation",
        "message",
        json!({"text":"你可以主动找我"}),
    )
    .await;
    sqlx::query(
        "INSERT INTO contact_relationships(person_key,evidence_seq,reason,invited)
                 VALUES ('guest',?,'private reason',1)",
    )
    .bind(invitation.seq)
    .execute(&db.0)
    .await
    .unwrap();
    assert!(db.run_local_maintenance(100).await.unwrap());
    let claim = db
        .claim_semantic_memory(100, "test", &Budget::default(), 3)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claim.model_input()["evidence"][0]["mentions_kira"], true);
    let output = serde_json::from_value(json!({"items":[{
        "topic":"Kira 的开发者","summary":"发言人自述是开发者","importance":2,
        "source_seqs":[claim_message.seq],
        "relationship":{"with_kira":true,"relation":"我是你的开发者",
            "source_seq":claim_message.seq,"confidence":"confirmed"}
    }]}))
    .unwrap();
    db.complete_consolidation(claim, 100, Ok(output))
        .await
        .unwrap();

    let graph = db
        .admin_relationships(&AdminMemoryFilter::default())
        .await
        .unwrap();
    let edges = graph["items"].as_array().unwrap();
    assert_eq!(edges.len(), 2);
    assert!(
        edges
            .iter()
            .all(|edge| edge["with_kira"] == true && edge["peer_name"] == "Kira")
    );
    assert!(edges.iter().any(|edge| edge["actor"] == "guest"
        && edge["relation"] == "invited_contact"
        && edge["episode_id"].is_null()));

    let next = publish(
        &db,
        &room,
        "developer",
        "talk",
        "message",
        json!({"text":"早上好"}),
    )
    .await;
    let mut deps = MemoryDependencies::default();
    let context = db
        .group_people_context(&room, &[next], 100, &mut deps)
        .await
        .unwrap();
    let role = &person(&context[0].content, "developer")["relationship_to_kira"];
    assert_eq!(role["relation"], "我是你的开发者");
    assert_eq!(role["confidence"], "confirmed");
    assert_eq!(deps.episodes.len(), 1);
    assert!(!context[0].content.to_string().contains("private reason"));
    assert!(
        context[0].content["reported_relationships"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let context = db
        .private_memory_context(&dm, "guest", 100, &mut deps)
        .await
        .unwrap();
    assert!(
        context
            .iter()
            .any(|entry| entry.role == "relationship_to_kira"
                && entry.content["relationship"]["relation"] == "invited_contact")
    );
    assert!(
        db.private_memory_context(&dm, "another-actor", 100, &mut deps)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(db.relationship_routes().await.unwrap().len(), 1);
}
