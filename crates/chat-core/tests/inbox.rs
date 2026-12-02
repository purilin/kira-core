use chat_core::inbox::{Event, Inbox};

fn event(account: &str) -> Event {
    Event {
        account: account.into(),
        conversation: "room".into(),
        external_event_id: "event-1".into(),
        kind: "message".into(),
        actor: "person".into(),
        hint: Default::default(),
        content: serde_json::json!({"text": "hello"}),
    }
}

#[tokio::test]
async fn repeated_delivery_survives_restart_without_creating_pending_work() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("state.sqlite3");
    let inbox = Inbox::open(&file).await.unwrap();
    let first = inbox
        .publish("client-a", &event("account-a"))
        .await
        .unwrap();
    inbox.close().await;
    let inbox = Inbox::open(&file).await.unwrap();
    let duplicate = inbox
        .publish("client-a", &event("account-a"))
        .await
        .unwrap();
    assert_eq!(first, duplicate);
    let other = inbox
        .publish("client-a", &event("account-b"))
        .await
        .unwrap();
    assert_ne!(first, other);
    assert_eq!(inbox.pending(10).await.unwrap().len(), 2);
}
