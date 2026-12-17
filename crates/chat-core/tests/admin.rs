use chat_core::inbox::{Event, Inbox};
use serde_json::json;

#[tokio::test]
async fn metadata_event_cursor_tracks_changes_and_resets_after_restart() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("core.db");
    let inbox = Inbox::open(&path).await.unwrap();
    let mut message: Event = serde_json::from_value(json!({
        "account":"bot","conversation":"private","actor":"friend","kind":"message",
        "external_event_id":"first","content":{"text":"a secret conversation"},
    }))
    .unwrap();
    let initial = inbox.publish("ws", &message).await.unwrap();
    let (reset, rows) = inbox.admin_changes(0).await.unwrap();
    assert_eq!(reset, None);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["object_id"], initial.seq);
    let cursor = rows[0]["id"].as_i64().unwrap();
    assert_eq!(rows[0]["state"], "waiting");
    assert!(!rows[0].to_string().contains("a secret conversation"));

    // Subsequent in-process publish advances the cursor cleanly.
    message.external_event_id = "second".into();
    let next = inbox.publish("ws", &message).await.unwrap();
    let (reset, items) = inbox.admin_changes(cursor).await.unwrap();
    assert_eq!(reset, None);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["object_id"], next.seq);
    let newer = items[0]["id"].as_i64().unwrap();
    assert!(newer > cursor);
    assert_eq!(
        inbox.admin_changes(newer + 100).await.unwrap().0,
        Some(newer)
    );

    // After process restart, the in-memory bus resets cleanly so SSE clients refresh.
    inbox.close().await;
    let inbox = Inbox::open(&path).await.unwrap();
    assert_eq!(inbox.admin_changes(newer).await.unwrap(), (Some(0), vec![]));
}
