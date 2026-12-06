use super::{Inbox, SqliteConnectOptions, SqlitePool};
use serde_json::{Value, json};
use std::path::Path;

pub(super) async fn legacy_pool(path: &Path, version: usize) -> SqlitePool {
    let pool = SqlitePool::connect_with(
        SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true),
    )
    .await
    .unwrap();
    let migrations = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut files: Vec<_> = std::fs::read_dir(migrations)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "sql"))
        .collect();
    files.sort();
    for file in &files[..version] {
        sqlx::raw_sql(&std::fs::read_to_string(file).unwrap())
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::query(&format!("PRAGMA user_version={version}"))
        .execute(&pool)
        .await
        .unwrap();
    pool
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
