use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode},
};
use std::path::Path;

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Hint {
    #[default]
    Background,
    Interactive,
    Wake,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Event {
    pub account: String,
    pub conversation: String,
    pub external_event_id: String,
    pub kind: String,
    pub actor: String,
    #[serde(default)]
    pub hint: Hint,
    pub content: Value,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub seq: i64,
}

pub struct PendingEvent {
    pub seq: i64,
    pub client_id: String,
    pub event: Event,
}

#[derive(Clone)]
pub struct Inbox(SqlitePool);

impl Inbox {
    pub async fn open(path: &Path) -> Result<Self, sqlx::Error> {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .foreign_keys(true);
        let pool = SqlitePool::connect_with(options).await?;
        let mut transaction = pool.begin().await?;
        sqlx::raw_sql(include_str!("../migrations/0001_inbox.sql"))
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        Ok(Self(pool))
    }

    pub async fn publish(&self, client_id: &str, event: &Event) -> Result<Receipt, sqlx::Error> {
        let payload =
            serde_json::to_string(event).map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
        let mut transaction = self.0.begin().await?;
        let inserted = sqlx::query_scalar::<_, i64>(
            "INSERT INTO events(client_id, account, external_id, payload) VALUES (?, ?, ?, ?)              ON CONFLICT(client_id, account, external_id) DO NOTHING RETURNING seq",
        )
        .bind(client_id).bind(&event.account).bind(&event.external_event_id).bind(payload)
        .fetch_optional(&mut *transaction).await?;
        let seq = match inserted {
            Some(seq) => {
                sqlx::query("INSERT INTO pending_events(seq) VALUES (?)")
                    .bind(seq)
                    .execute(&mut *transaction)
                    .await?;
                seq
            }
            None => sqlx::query_scalar(
                "SELECT seq FROM events WHERE client_id = ? AND account = ? AND external_id = ?",
            )
            .bind(client_id)
            .bind(&event.account)
            .bind(&event.external_event_id)
            .fetch_one(&mut *transaction)
            .await?,
        };
        transaction.commit().await?;
        Ok(Receipt { seq })
    }

    pub async fn pending(&self, limit: u32) -> Result<Vec<PendingEvent>, sqlx::Error> {
        let rows: Vec<(i64, String, String)> = sqlx::query_as(
            "SELECT e.seq, e.client_id, e.payload FROM pending_events p JOIN events e ON p.seq = e.seq              ORDER BY e.seq LIMIT ?",
        ).bind(limit).fetch_all(&self.0).await?;
        rows.into_iter()
            .map(|(seq, client_id, payload)| {
                let event =
                    serde_json::from_str(&payload).map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
                Ok(PendingEvent {
                    seq,
                    client_id,
                    event,
                })
            })
            .collect()
    }

    pub async fn issue(&self, id: &str, label: &str, digest: &str) -> Result<(), sqlx::Error> {
        sqlx::query("INSERT INTO clients VALUES (?, ?, ?)")
            .bind(id)
            .bind(label)
            .bind(digest)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    pub async fn revoke(&self, label: &str) -> Result<bool, sqlx::Error> {
        let result = sqlx::query("DELETE FROM clients WHERE label = ?")
            .bind(label)
            .execute(&self.0)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn authenticate(&self, digest: &str) -> Result<Option<String>, sqlx::Error> {
        sqlx::query_scalar("SELECT id FROM clients WHERE token_digest = ?")
            .bind(digest)
            .fetch_optional(&self.0)
            .await
    }

    pub(crate) async fn next_for_turn(
        &self,
        proactive_due: bool,
    ) -> Result<Option<(PendingEvent, bool, bool)>, sqlx::Error> {
        let row: Option<(i64, String, String, bool, bool)> = sqlx::query_as(
            "WITH candidates AS (
                 SELECT e.seq, e.client_id, e.payload,
                        EXISTS(SELECT 1 FROM focus f WHERE f.client_id = e.client_id
                            AND f.account = e.account AND f.conversation = json_extract(e.payload, '$.conversation')
                            AND f.expires_at > unixepoch() AND e.seq > f.after_seq) AS focused,
                        EXISTS(SELECT 1 FROM watches w WHERE w.client_id = e.client_id AND w.account = e.account
                            AND w.conversation = json_extract(e.payload, '$.conversation')
                            AND w.actor = json_extract(e.payload, '$.actor')
                            AND e.seq > w.after_seq AND w.expires_at > unixepoch()) AS watched
                 FROM pending_events p JOIN events e ON p.seq = e.seq
             )
             SELECT seq, client_id, payload, focused, watched FROM candidates
             WHERE ? OR focused OR watched OR json_extract(payload, '$.hint') IN ('wake', 'interactive')
             ORDER BY CASE WHEN json_extract(payload, '$.hint') = 'wake' THEN 0
                           WHEN json_extract(payload, '$.hint') = 'interactive' THEN 1
                           WHEN watched THEN 2 WHEN focused THEN 3 ELSE 4 END, seq
             LIMIT 1",
        ).bind(proactive_due).fetch_optional(&self.0).await?;
        row.map(|(seq, client_id, payload, focused, watched)| {
            let event =
                serde_json::from_str(&payload).map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
            Ok((
                PendingEvent {
                    seq,
                    client_id,
                    event,
                },
                focused,
                watched,
            ))
        })
        .transpose()
    }

    pub(crate) async fn recent_context(
        &self,
        current: &PendingEvent,
    ) -> Result<Vec<Event>, sqlx::Error> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT e.payload FROM events e JOIN turns t ON t.event_seq = e.seq
             WHERE e.client_id = ? AND e.account = ? AND e.seq < ?
               AND json_extract(e.payload, '$.conversation') = ?
             ORDER BY e.seq DESC LIMIT 8",
        )
        .bind(&current.client_id)
        .bind(&current.event.account)
        .bind(current.seq)
        .bind(&current.event.conversation)
        .fetch_all(&self.0)
        .await?;
        let mut remaining = 16 * 1024;
        let mut context = Vec::new();
        for payload in rows {
            if payload.len() > remaining {
                break;
            }
            remaining -= payload.len();
            context.push(
                serde_json::from_str(&payload).map_err(|e| sqlx::Error::Decode(Box::new(e)))?,
            );
        }
        context.reverse();
        Ok(context)
    }

    pub(crate) async fn finish_turn(
        &self,
        seq: i64,
        input_tokens: Option<u64>,
        output_tokens: Option<u64>,
        action: Option<&crate::turn::Action>,
        keep_focus: bool,
        watch: Option<&crate::turn::Watch>,
    ) -> Result<(), sqlx::Error> {
        let mut txn = self.0.begin().await?;
        sqlx::query("INSERT INTO turns VALUES (?, ?, ?, ?)")
            .bind(seq)
            .bind(if action.is_some() {
                "action_recorded"
            } else {
                "silent"
            })
            .bind(input_tokens.and_then(|n| i64::try_from(n).ok()))
            .bind(output_tokens.and_then(|n| i64::try_from(n).ok()))
            .execute(&mut *txn)
            .await?;
        if let Some(action) = action {
            let payload =
                serde_json::to_string(action).map_err(|e| sqlx::Error::Encode(Box::new(e)))?;
            sqlx::query("INSERT INTO actions VALUES (?, ?, 'unknown')")
                .bind(seq)
                .bind(payload)
                .execute(&mut *txn)
                .await?;
        }
        sqlx::query(
            "DELETE FROM watches WHERE expires_at <= unixepoch() OR EXISTS(
              SELECT 1 FROM events e WHERE e.seq = ? AND e.seq > watches.after_seq
                AND e.client_id = watches.client_id AND e.account = watches.account
                AND json_extract(e.payload, '$.conversation') = watches.conversation
                AND json_extract(e.payload, '$.actor') = watches.actor)",
        )
        .bind(seq)
        .execute(&mut *txn)
        .await?;
        if let Some(watch) = watch {
            sqlx::query(
                "INSERT INTO watches
                 SELECT client_id, account, json_extract(payload, '$.conversation'), ?, seq, unixepoch() + ?
                 FROM events WHERE seq = ?
                 ON CONFLICT(client_id, account, conversation, actor) DO UPDATE SET
                   after_seq = excluded.after_seq, expires_at = excluded.expires_at",
            ).bind(&watch.actor).bind(watch.seconds).bind(seq).execute(&mut *txn).await?;
            sqlx::query("DELETE FROM focus WHERE slot = 1")
                .execute(&mut *txn)
                .await?;
        } else if keep_focus {
            sqlx::query(
                "INSERT INTO focus(slot, client_id, account, conversation, expires_at, after_seq)
                 SELECT 1, client_id, account, json_extract(payload, '$.conversation'), unixepoch() + 120, seq
                 FROM events WHERE seq = ?
                 ON CONFLICT(slot) DO UPDATE SET
                   client_id = excluded.client_id, account = excluded.account,
                   conversation = excluded.conversation, expires_at = excluded.expires_at, after_seq = excluded.after_seq",
            ).bind(seq).execute(&mut *txn).await?;
        }
        sqlx::query("DELETE FROM pending_events WHERE seq = ?")
            .bind(seq)
            .execute(&mut *txn)
            .await?;
        txn.commit().await?;
        Ok(())
    }

    pub(crate) async fn record_action(
        &self,
        id: i64,
        status: crate::turn::ActionStatus,
    ) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE actions SET status = ? WHERE event_seq = ?")
            .bind(status.as_str())
            .bind(id)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    pub async fn reserve_cloud_call(
        &self,
        utc_day: &str,
        proactive: bool,
        budget: &crate::config::Budget,
    ) -> Result<bool, sqlx::Error> {
        let units = i64::from(proactive);
        let result = sqlx::query(
            "INSERT INTO cloud_usage(utc_day, total, proactive)
             SELECT ?, 1, ? WHERE ? > 0 AND ? <= ?
             ON CONFLICT(utc_day) DO UPDATE SET
               total = cloud_usage.total + 1,
               proactive = cloud_usage.proactive + excluded.proactive
             WHERE cloud_usage.total < ?
               AND (excluded.proactive = 0 OR cloud_usage.proactive < ?)",
        )
        .bind(utc_day)
        .bind(units)
        .bind(budget.total_cloud_calls_per_day)
        .bind(units)
        .bind(budget.proactive_cloud_calls_per_day)
        .bind(budget.total_cloud_calls_per_day)
        .bind(budget.proactive_cloud_calls_per_day)
        .execute(&self.0)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn close(&self) {
        self.0.close().await;
    }
}
