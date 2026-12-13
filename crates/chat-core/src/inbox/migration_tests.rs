use super::{Inbox, SqliteConnectOptions, SqlitePool};
use serde_json::{Value, json};
use std::path::Path;

// Unit tests use isolated files, but only need to build the empty schema
// once per test process. Existing files and integration tests use normal open.
pub(super) async fn seed_new_test_database(path: &Path) -> Result<(), sqlx::Error> {
    use sqlx::Connection;
    use std::io::Write;
    static EMPTY: tokio::sync::OnceCell<Vec<u8>> = tokio::sync::OnceCell::const_new();
    if path.exists() || path == Path::new(":memory:") {
        return Ok(());
    }
    let bytes = EMPTY
        .get_or_try_init(|| async {
            let mut db = sqlx::SqliteConnection::connect("sqlite::memory:").await?;
            super::schema::migrate(&mut db).await?;
            Ok::<_, sqlx::Error>(db.serialize(None).await?.to_vec())
        })
        .await?;
    std::fs::File::create_new(path)?.write_all(bytes)?;
    Ok(())
}

pub(super) async fn legacy_pool(path: &Path, version: usize) -> SqlitePool {
    let pool = SqlitePool::connect_with(
        SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true),
    )
    .await
    .unwrap();
    for sql in &super::schema::MIGRATIONS[..version] {
        sqlx::raw_sql(sql).execute(&pool).await.unwrap();
    }
    sqlx::query(&format!("PRAGMA user_version={version}"))
        .execute(&pool)
        .await
        .unwrap();
    pool
}

#[tokio::test]
async fn v48_search_charge_survives_upgrade() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v48.db");
    let old = legacy_pool(&path, 48).await;
    sqlx::raw_sql(
        r#"INSERT INTO events(seq,client_id,account,external_id,payload)
      VALUES(1,'client','bot','msg','{"conversation":"dm","kind":"message"}');
      INSERT INTO actions(action_id,event_seq,step_no,ordinal,payload,status)
      VALUES(1,1,1,0,'{"tool":"web_search"}','succeeded');
      INSERT INTO web_search_usage VALUES(1,'2026-12-13');"#,
    )
    .execute(&old)
    .await
    .unwrap();
    old.close().await;
    let inbox = Inbox::open(&path).await.unwrap();
    let row: (i64, String) =
        sqlx::query_as("SELECT action_id,utc_day FROM web_search_usage WHERE intent_id IS NULL")
            .fetch_one(&inbox.0)
            .await
            .unwrap();
    assert_eq!(row, (1, "2026-12-13".into()));
}

async fn invalid_sources(pool: &SqlitePool) -> Vec<i64> {
    sqlx::query_scalar("SELECT seq FROM invalidated_image_sources ORDER BY seq")
        .fetch_all(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn event_change_index_preserves_existing_edit_chains_and_seeks_by_target() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v27.db");
    let legacy = legacy_pool(&path, 27).await;
    for (room, id, kind, target) in [
        ("one", "10", "message", Value::Null),
        ("one", "edit", "message.edit", json!("10")),
        ("one", "retract", "message.retract", json!(10)),
        ("one", "late-edit", "message.edit", json!("10")),
        ("one", "010", "interaction", Value::Null),
        ("two", "wrong-room", "interaction.cancel", json!("010")),
        ("one", "cancel", "interaction.cancel", json!("010")),
    ] {
        let payload =
            json!({"conversation":room,"kind":kind,"relates_to":target,"content":{"text":id}});
        sqlx::query(
            "INSERT INTO events(client_id,account,external_id,payload) VALUES ('client','bot',?,?)",
        )
        .bind(id)
        .bind(payload.to_string())
        .execute(&legacy)
        .await
        .unwrap();
    }
    let expected = invalid_sources(&legacy).await;
    assert!(expected.contains(&4) && expected.contains(&5));
    legacy.close().await;

    let inbox = Inbox::open(&path).await.unwrap();
    assert_eq!(invalid_sources(&inbox.0).await, expected);
    let plan: Vec<(i64, i64, i64, String)> =
        sqlx::query_as("EXPLAIN QUERY PLAN SELECT count(*) FROM searchable_memory_events")
            .fetch_all(&inbox.0)
            .await
            .unwrap();
    // Both branches must seek on the reference itself. A room-only lookup
    // repeats a scan of the room for every candidate in a history query.
    assert_eq!(
        plan.iter()
            .filter(|row| row.3.contains("event_changes_by_target")
                && row.3.matches("<expr>=?").count() == 2)
            .count(),
        2,
        "{plan:?}"
    );
}

#[tokio::test]
async fn room_index_backfills_processing_order_and_survives_new_turns() {
    use super::{Event, PendingEvent};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v34.db");
    let db = legacy_pool(&path, 34).await;
    for i in 1..=5 {
        let data = json!({"account":"bot","actor":"u","conversation":if i==4{"other"}else{"room"},
            "external_event_id":i.to_string(),"kind":"message","content":{"text":i.to_string()}});
        sqlx::query("INSERT INTO events(seq,client_id,account,external_id,payload) VALUES (?,'client','bot',?,?)")
            .bind(i).bind(i.to_string()).bind(data.to_string()).execute(&db).await.unwrap();
        sqlx::query("INSERT INTO turns(event_seq,outcome) VALUES (?,'silent')")
            .bind(i)
            .execute(&db)
            .await
            .unwrap();
    }
    sqlx::query("INSERT INTO turn_events(turn_id,event_seq) VALUES(3,3),(1,1),(4,4)")
        .execute(&db)
        .await
        .unwrap();
    db.close().await;
    let inbox = Inbox::open(&path).await.unwrap();
    sqlx::query("INSERT INTO turn_events(turn_id,event_seq) VALUES(2,2)")
        .execute(&inbox.0)
        .await
        .unwrap();
    let event: Event =
        serde_json::from_value(json!({"account":"bot","actor":"u","conversation":"room",
        "external_event_id":"5","kind":"message","content":{"text":"5"}}))
        .unwrap();
    let current = PendingEvent {
        seq: 5,
        client_id: "client".into(),
        event,
    };
    let opts = crate::config::Turn {
        history_items: 2,
        ..Default::default()
    };
    let recent = inbox
        .recent_context(&current, "UTC", &opts, false, &Default::default())
        .await
        .unwrap();
    assert_eq!(
        recent
            .iter()
            .map(|e| e.content["source_seq"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        [1, 2]
    );
    assert!(!inbox.semantic_work_due(1).await.unwrap());
}

#[tokio::test]
async fn familiarity_seeks_actor_evidence_from_markers_after_upgrade() {
    use sqlx::Row;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("familiarity.db");
    let db = legacy_pool(&path, 37).await;
    sqlx::raw_sql(r#"
        INSERT INTO events(seq,client_id,account,external_id,payload,received_ms)
        SELECT value,'c','q',cast(value AS TEXT),
          '{"actor":"a","conversation":"g","conversation_kind":"group","kind":"message"}',value*86400000
        FROM json_each('[1,2,3]');
        INSERT INTO turns(event_seq,outcome) SELECT seq,'sent' FROM events;
        INSERT INTO turn_events(turn_id,event_seq) SELECT seq,seq FROM events;
        INSERT INTO actions(event_seq,step_no,ordinal,payload,status)
        SELECT seq,0,0,json_object('client_id','c','account','q','conversation','g','reply_to',external_id),'succeeded'
        FROM events WHERE seq<>2;
        INSERT INTO group_familiarity VALUES(2),(3);
    "#).execute(&db).await.unwrap();
    let query = "SELECT source_seq FROM kira_familiarity";
    assert_eq!(
        sqlx::query_scalar::<_, i64>(query)
            .fetch_all(&db)
            .await
            .unwrap(),
        [3]
    );
    db.close().await;
    let db = Inbox::open(&path).await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>(query)
            .fetch_all(&db.0)
            .await
            .unwrap(),
        [3]
    );
    let plan: Vec<String> = sqlx::query("EXPLAIN QUERY PLAN SELECT count(*) FROM kira_familiarity")
        .fetch_all(&db.0)
        .await
        .unwrap()
        .iter()
        .map(|r| r.get("detail"))
        .collect();
    assert!(
        plan.iter()
            .any(|p| p.contains("SEARCH e USING INDEX group_actor_messages")),
        "{plan:?}"
    );
    assert!(!plan.iter().any(|p| p == "SCAN e"), "{plan:?}");
    sqlx::query("UPDATE actions SET status='failed' WHERE event_seq=1")
        .execute(&db.0)
        .await
        .unwrap();
    assert!(
        sqlx::query(query)
            .fetch_all(&db.0)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn conversation_scopes_backfill_once_and_follow_latest_events() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scopes.db");
    let legacy = legacy_pool(&path, 39).await;
    sqlx::query("WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<301)
        INSERT INTO events(client_id,account,external_id,payload)
        SELECT 'app','bot',x,json_object('conversation',CAST(x AS TEXT),'conversation_title','old') FROM n")
        .execute(&legacy).await.unwrap();
    legacy.close().await;
    let inbox = Inbox::open(&path).await.unwrap();
    let first = inbox.admin_memory_scopes().await.unwrap();
    assert_eq!(first["items"].as_array().unwrap().len(), 300);
    let last = inbox
        .admin_memory_scopes_page(first["next_cursor"].as_i64())
        .await
        .unwrap();
    assert_eq!(last["items"].as_array().unwrap().len(), 1);
    assert_eq!(last["items"][0]["conversation"], "1");
    let event = serde_json::from_value(json!({"account":"bot","actor":"speaker","conversation":"1",
        "external_event_id":"new","kind":"message","conversation_title":"new","content":{"text":"hi"}})).unwrap();
    inbox.publish("app", &event).await.unwrap();
    inbox.publish("app", &event).await.unwrap();
    inbox.publish("another", &event).await.unwrap();
    inbox.0.close().await;
    let reopened = Inbox::open(&path).await.unwrap();
    let page = reopened.admin_memory_scopes().await.unwrap();
    assert_eq!(page["items"][0]["client_id"], "another");
    assert_eq!(page["items"][1]["client_id"], "app");
    assert_eq!(page["items"][1]["title"], "new");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM conversation_scopes")
            .fetch_one(&reopened.0)
            .await
            .unwrap(),
        302
    );
}

#[tokio::test]
async fn history_index_backfills_parts_and_tracks_confirmed_messages_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v43.sqlite");
    let old = legacy_pool(&path, 43).await;
    let payload = json!({"kind":"message","account":"b","conversation":"room","actor":"someone",
        "content":{"parts":[{"type":"text","text":"陶艺"},{"type":"image","summary":"不进索引"},{"type":"text","text":"展览"}]}});
    sqlx::query(
        "INSERT INTO events(seq,client_id,account,external_id,payload) VALUES(1,'c','b','e',?)",
    )
    .bind(payload.to_string())
    .execute(&old)
    .await
    .unwrap();
    sqlx::query("INSERT INTO actions(event_seq,step_no,ordinal,payload,status) VALUES (1,0,0,?,'succeeded'),(1,0,1,?,'pending'),(1,0,2,?,'succeeded')")
        .bind(json!({"text":"已回复"}).to_string()).bind(json!({"text":"待发送"}).to_string()).bind(json!({"text":"工具参数","tool":"test"}).to_string()).execute(&old).await.unwrap();
    old.close().await;
    let db = Inbox::open(&path).await.unwrap();
    let bodies: Vec<String> = sqlx::query_scalar("SELECT body FROM history_fts ORDER BY rowid")
        .fetch_all(&db.0)
        .await
        .unwrap();
    assert_eq!(bodies, ["已回复", "陶艺 展览"]);
    sqlx::query("UPDATE actions SET status='succeeded' WHERE ordinal=1")
        .execute(&db.0)
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM history_fts WHERE history_fts MATCH '待发送'"
        )
        .fetch_one(&db.0)
        .await
        .unwrap(),
        1
    );
}

#[tokio::test]
async fn message_time_index_seeks_existing_receipts_and_keeps_room_filters() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v47.db");
    let before = legacy_pool(&path, 47).await;
    sqlx::raw_sql(r#"INSERT INTO events(client_id,account,external_id,payload,received_ms)
    SELECT 'ws','bot',value,json_object('conversation',CASE value WHEN 2 THEN 'room20' ELSE 'room2' END,'kind','message'),value*1000
    FROM json_each('[1,2,3]');
    INSERT INTO turns(event_seq,outcome) SELECT seq,'silent' FROM events;
    INSERT INTO actions(event_seq,step_no,ordinal,payload,status,completed_ms) VALUES
        (1,0,0,'{}','succeeded',1500),(1,0,1,'{}','unknown',1550),
        (1,0,2,'{"tool":"history_search"}','succeeded',1600),(3,0,0,'{}','succeeded',3000);"#)
        .execute(&before).await.unwrap();
    before.close().await;
    let db = Inbox::open(&path).await.unwrap();
    let plan: Vec<(i64, i64, i64, String)> = sqlx::query_as(
        "EXPLAIN QUERY PLAN SELECT event_seq,payload FROM actions WHERE status='succeeded'
        AND payload ->> '$.tool' IS NULL AND completed_ms>=1000 AND completed_ms<3000",
    )
    .fetch_all(&db.0)
    .await
    .unwrap();
    assert!(
        plan.iter()
            .any(|r| r.3.contains("actions_completed_messages") && r.3.contains("completed_ms>")),
        "{plan:?}"
    );
    let scope = [Some("ws"), Some("bot"), Some("room2")];
    let chart = db
        .admin_activity(1000, 3000, 1000, scope, None)
        .await
        .unwrap();
    assert_eq!(chart["points"][0]["sent"], 1);
    assert_eq!(chart["points"][1]["received"], 0);
    let first = db
        .admin_find_turns(None, 1, None, None, scope, [None; 2])
        .await
        .unwrap();
    assert_eq!(first["items"][0]["id"], 3);
    let page = db
        .admin_find_turns(
            first["next_cursor"].as_i64(),
            5,
            Some("WS"),
            Some("room"),
            scope,
            [Some(1000), Some(3000)],
        )
        .await
        .unwrap();
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["items"][0]["id"], 1);
}

#[tokio::test]
async fn v49_admin_cursor_survives_upgrade_retention_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v49.db");
    let old = legacy_pool(&path, 49).await;
    sqlx::query(
        "INSERT INTO admin_events(id,kind,state) VALUES (99,'turn','started'),(100,'turn','done')",
    )
    .execute(&old)
    .await
    .unwrap();
    old.close().await;

    let inbox = Inbox::open(&path).await.unwrap();
    let (reset, rows) = inbox.admin_changes(99).await.unwrap();
    assert_eq!(reset, None);
    assert_eq!(rows[0]["id"], 100);
    assert_eq!(rows[0]["state"], "done");
    // End on a retention boundary. Only IDs 129 through 4224 remain.
    sqlx::query(
        "WITH RECURSIVE n(x) AS (VALUES(101) UNION ALL SELECT x+1 FROM n WHERE x<4224)
        INSERT INTO admin_events(kind,state) SELECT 'config','changed' FROM n",
    )
    .execute(&inbox.0)
    .await
    .unwrap();
    assert_eq!(
        inbox.admin_changes(100).await.unwrap(),
        (Some(4224), vec![])
    );
    assert_eq!(inbox.admin_changes(128).await.unwrap().1[0]["id"], 129);
    inbox.close().await;

    let inbox = Inbox::open(&path).await.unwrap();
    assert_eq!(inbox.admin_changes(4224).await.unwrap(), (None, vec![]));
    inbox
        .admin_record_mutation("config", None, true)
        .await
        .unwrap();
    assert_eq!(inbox.admin_changes(4224).await.unwrap().1[0]["id"], 4225);
}

#[tokio::test]
async fn future_database_version_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("newer.db");
    let db = legacy_pool(&path, 0).await;
    sqlx::query("PRAGMA user_version=99999")
        .execute(&db)
        .await
        .unwrap();
    db.close().await;
    assert!(matches!(
        Inbox::open(&path).await,
        Err(sqlx::Error::Protocol(_))
    ));
}
