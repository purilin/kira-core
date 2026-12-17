use super::Inbox;
use crate::catalog::Scope;
use sqlx::SqliteConnection;

impl Inbox {
    pub async fn conversation_blocked(&self, scope: &Scope) -> Result<bool, sqlx::Error> {
        Self::conversation_blocked_on(&mut *self.0.acquire().await?, scope).await
    }

    pub(super) async fn conversation_blocked_on(
        conn: &mut SqliteConnection,
        scope: &Scope,
    ) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM blocked_conversations WHERE client_id=? AND account=? AND conversation=?)",
        )
        .bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation)
        .fetch_one(conn).await
    }

    /// Returns false when the scope has never been recorded.
    pub async fn set_conversation_blocked(
        &self,
        scope: &Scope,
        blocked: bool,
    ) -> Result<bool, sqlx::Error> {
        let mut txn = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let room_events = "SELECT seq FROM events WHERE client_id=?1 AND account=?2
                           AND json_extract(payload,'$.conversation')=?3";
        let known: bool = sqlx::query_scalar(&format!("SELECT EXISTS({room_events})"))
            .bind(&scope.client_id)
            .bind(&scope.account)
            .bind(&scope.conversation)
            .fetch_one(&mut *txn)
            .await?;
        if !known {
            return Ok(false);
        }
        if blocked {
            for statement in [
                "INSERT OR IGNORE INTO blocked_conversations VALUES (?1,?2,?3)".to_owned(),
                "DELETE FROM chat_waits WHERE anchor IN (SELECT last_seq FROM conversation_scopes WHERE client_id=?1 AND account=?2 AND conversation=?3)".to_owned(),
                format!("DELETE FROM pending_events WHERE seq IN ({room_events})"),
                format!("DELETE FROM turn_continuations WHERE turn_id IN ({room_events})"),
                format!("UPDATE turns SET outcome='contact_interrupted' WHERE outcome='contact_claimed'
                    AND event_seq IN ({room_events})"),
                format!("UPDATE actions SET status='superseded' WHERE status='pending' AND (
                    event_seq IN ({room_events}) OR (payload ->> '$.client_id'=?1 AND payload ->> '$.account'=?2
                        AND payload ->> '$.conversation'=?3))"),
            ] {
                sqlx::query(&statement).bind(&scope.client_id).bind(&scope.account)
                    .bind(&scope.conversation).execute(&mut *txn).await?;
            }
        } else {
            sqlx::query("DELETE FROM blocked_conversations WHERE client_id=? AND account=? AND conversation=?")
                .bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation)
                .execute(&mut *txn).await?;
        }
        txn.commit().await?;
        if blocked {
            self.notify_admin("turn", None, "blocked");
            self.notify_admin("action", None, "superseded");
        }
        self.1.turns.notify_one();
        self.1.outbox.notify_one();
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Event;
    use serde_json::json;

    #[tokio::test]
    async fn blocking_a_recorded_scope_preserves_history_and_skips_queued_events() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("block.db");
        let inbox = Inbox::open(&path).await.unwrap();
        let scope = Scope {
            client_id: "adapter".into(),
            account: "bot".into(),
            conversation: "room".into(),
        };
        let mut event: Event = serde_json::from_value(json!({
            "account":"bot","conversation":"room","actor":"user","external_event_id":"first",
            "kind":"message","hint":"wake","conversation_kind":"group","content":{"text":"Kira"}
        }))
        .unwrap();
        assert!(!inbox.set_conversation_blocked(&scope, true).await.unwrap());
        inbox.publish(&scope.client_id, &event).await.unwrap();
        assert!(inbox.set_conversation_blocked(&scope, true).await.unwrap());
        assert!(inbox.pending(10).await.unwrap().is_empty());
        event.external_event_id = "blocked".into();
        let receipt = inbox.publish(&scope.client_id, &event).await.unwrap();
        assert_eq!(
            inbox.publish(&scope.client_id, &event).await.unwrap(),
            receipt
        );
        assert!(inbox.pending(10).await.unwrap().is_empty());
        inbox.publish("other-adapter", &event).await.unwrap();
        assert_eq!(inbox.pending(10).await.unwrap().len(), 1);
        inbox.close().await;
        let inbox = Inbox::open(&path).await.unwrap();
        assert!(inbox.conversation_blocked(&scope).await.unwrap());
        let scopes = inbox.admin_memory_scopes().await.unwrap();
        assert!(
            scopes["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["client_id"] == "adapter" && row["blocked"] == true)
        );
        assert!(inbox.set_conversation_blocked(&scope, false).await.unwrap());
        event.external_event_id = "after".into();
        inbox.publish(&scope.client_id, &event).await.unwrap();
        assert_eq!(inbox.pending(10).await.unwrap().len(), 2);
    }
}
