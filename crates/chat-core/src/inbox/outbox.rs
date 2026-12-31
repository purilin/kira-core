use super::{Inbox, MemoryDependencies, PendingEvent};
use crate::{
    media::MAX_PARTS_PER_EVENT,
    turn::{Action, ActionStatus},
};
use serde_json::Value;
use std::{sync::LazyLock, time::Duration};

// Includes authorization, transfer (up to 120s), dispatch and receipt persistence.
const ACTION_LEASE_MS: i64 = 300_000;

// Unary + removes SQLite TEXT affinity without coercing the value. It lets the
// three JSON expressions seek the existing sent_message_scope index.
const OUTBOX_TIMING: &str = "WITH pending AS MATERIALIZED (
                SELECT a.*, trigger.client_id, trigger.account,
                    trigger.payload ->> '$.conversation' AS conversation,
                    a.payload ->> '$.tool' IS NULL AS message,
                    NOT EXISTS (SELECT 1 FROM contact_claims WHERE event_seq=a.event_seq)
                        AND trigger.payload ->> '$.kind' IN ('message','interaction')
                        AND COALESCE(trigger.payload ->> '$.delivery',
                            (SELECT delivery FROM turn_attempts WHERE turn_id=a.event_seq AND attempt=1),
                            CASE WHEN ?2 OR (trigger.payload ->> '$.conversation_kind' = 'direct'
                                AND COALESCE(trigger.payload ->> '$.hint','background') = 'background')
                            THEN 'conversational' ELSE 'immediate' END) = 'conversational' AS paced
                FROM actions a JOIN events trigger ON trigger.seq=a.event_seq
                WHERE a.status='pending'
            ), timing AS MATERIALIZED (
                SELECT a.*, CASE WHEN ?1 AND a.message AND a.paced AND a.enqueued_ms IS NOT NULL
                    THEN max(a.enqueued_ms, COALESCE((
                        SELECT max(prior.completed_ms) FROM actions prior
                        WHERE prior.status='succeeded' AND prior.action_id<a.action_id
                          AND json_extract(prior.payload,'$.tool') IS NULL
                          AND json_extract(prior.payload,'$.client_id')=+a.client_id
                          AND json_extract(prior.payload,'$.account')=+a.account
                          AND json_extract(prior.payload,'$.conversation')=+a.conversation
                    ), 0)) + min(2500, 800 + 30 * length(a.payload ->> '$.text'))
                    ELSE 0 END AS ready_ms
                FROM pending a
            )";

// Recheck the same inputs after slow media preparation as at outbox claim.
const CANCELLED_INPUT: &str = "EXISTS (
                SELECT 1 FROM turn_events te JOIN events original ON original.seq = te.event_seq
                JOIN events newer ON newer.client_id = original.client_id AND newer.account = original.account
                  AND json_extract(newer.payload, '$.conversation') = json_extract(original.payload, '$.conversation')
                WHERE te.turn_id = a.event_seq
                  AND newer.seq > original.seq
                  AND newer.seq >= (SELECT max(event_seq) FROM turn_events WHERE turn_id=te.turn_id)
                  AND (
                    (json_extract(newer.payload, '$.relates_to') = original.external_id
                      AND NOT EXISTS (SELECT 1 FROM turn_events seen WHERE seen.turn_id=te.turn_id AND seen.event_seq=newer.seq)
                      AND json_extract(newer.payload, '$.kind') IN ('message.edit','message.retract','interaction.cancel'))
                    OR (json_extract(newer.payload, '$.actor') = json_extract(original.payload, '$.actor')
                      AND json_extract(newer.payload, '$.kind') = 'message'
                      AND json_extract(newer.payload, '$.hint') IN ('wake','interactive')
                      AND trim(COALESCE((
                        SELECT group_concat(text, ' ' ORDER BY part_index)
                        FROM (
                          SELECT part.key AS part_index,
                            CASE WHEN part.type = 'object' THEN
                              CASE WHEN part.value ->> 'type' = 'text'
                                AND json_type(part.value, '$.text') = 'text'
                                THEN trim(part.value ->> 'text', char(9, 10, 13, 32))
                              END
                            END AS text
                          FROM json_each(newer.payload, '$.content.parts') part
                          WHERE json_type(newer.payload, '$.content.parts') = 'array' AND part.key < ?
                        ) WHERE text <> ''
                      ), json_extract(newer.payload, '$.content.text'))) IN ('算了','不用了','先别发','cancel','never mind'))
                  )
              ) OR EXISTS (
                SELECT 1 FROM turn_image_sources source
                JOIN invalidated_image_sources invalid ON invalid.seq = source.source_seq
                WHERE source.turn_id = a.event_seq AND source.used
              )";

impl Inbox {
    pub(crate) async fn contact_current(&self, turn: i64) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT NOT EXISTS (SELECT 1 FROM blocked_contact_claims WHERE event_seq = ?)",
        )
        .bind(turn)
        .fetch_one(&self.0)
        .await
    }

    /// The adapter session can receive a new message while the action waits in its dispatch channel.
    pub async fn message_superseded(&self, action_id: i64) -> Result<bool, sqlx::Error> {
        static SUPERSEDED: LazyLock<String> = LazyLock::new(|| {
            format!(
            "SELECT EXISTS (SELECT 1 FROM actions a
                WHERE a.action_id = ? AND (EXISTS (SELECT 1 FROM blocked_contact_claims b WHERE b.event_seq=a.event_seq)
                    OR EXISTS (SELECT 1 FROM blocked_conversations b
                       WHERE b.client_id=a.payload ->> '$.client_id' AND b.account=a.payload ->> '$.account'
                         AND b.conversation=a.payload ->> '$.conversation')
                    OR ((a.payload ->> '$.voice' OR a.payload ->> '$.sticker_id' IS NOT NULL)
                        AND ({CANCELLED_INPUT}))
                    OR EXISTS (SELECT 1 FROM invalid_context invalid WHERE invalid.turn_id=a.event_seq)))",
        )
        });
        sqlx::query_scalar(&SUPERSEDED)
            .bind(action_id)
            .bind(MAX_PARTS_PER_EVENT as i64)
            .fetch_one(&self.0)
            .await
    }

    pub(crate) async fn finish_contact(
        &self,
        trigger: &PendingEvent,
        step: Option<&crate::model::ModelStep>,
        send: Option<(&str, crate::turn::OutgoingMessage)>,
        wait: Option<super::chat_wait::Wait>,
        dependencies: &MemoryDependencies,
    ) -> Result<&'static str, sqlx::Error> {
        let mut txn = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let current: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM contact_claims c JOIN turns t ON t.event_seq = c.event_seq
               WHERE c.event_seq = ? AND t.outcome = 'contact_claimed'
               AND NOT EXISTS (SELECT 1 FROM blocked_contact_claims b WHERE b.event_seq=c.event_seq)
               AND NOT EXISTS(SELECT 1 FROM blocked_conversations b JOIN events e ON e.seq=c.event_seq
                   WHERE b.client_id=e.client_id AND b.account=e.account
                     AND b.conversation=e.payload ->> '$.conversation'))",
        ).bind(trigger.seq).fetch_one(&mut *txn).await?;
        let mut outcome = match step {
            _ if !current => "superseded",
            None => "provider_failed",
            Some(s) if s.incomplete => "incomplete",
            Some(_) if send.is_none() && wait.is_some() => "waiting",
            Some(s) if send.is_none() && (!s.calls.is_empty() || !s.text.trim().is_empty()) => {
                "invalid_contact_reply"
            }
            _ => "silent",
        };
        let mut recorded = false;
        if current && (send.is_some() || wait.is_some()) {
            Self::record_memory_dependencies(&mut txn, trigger.seq, dependencies).await?;
            if Self::has_invalid_memory(&mut txn, trigger.seq).await? {
                sqlx::query("UPDATE turns SET outcome='memory_source_invalid' WHERE event_seq=?")
                    .bind(trigger.seq)
                    .execute(&mut *txn)
                    .await?;
                txn.commit().await?;
                self.notify_admin("turn", Some(trigger.seq), "memory_source_invalid");
                return Ok("memory_source_invalid");
            }
            if let Some(wait) = wait {
                wait.extend(&mut txn, trigger.seq, send.is_some()).await?;
            }
        }
        if let Some((id, message)) = send.filter(|_| current) {
            let payload = serde_json::json!({
                "client_id": trigger.client_id, "account": trigger.event.account,
                "conversation": trigger.event.conversation, "text": message.text, "sticker_id":message.sticker_id
            });
            sqlx::query("INSERT INTO tool_calls(event_seq, step_no, ordinal, call_id, name, status, arguments)
                         VALUES (?, 0, 0, ?, 'message_send', 'pending', ?)")
                .bind(trigger.seq).bind(id).bind(serde_json::json!({"text": message.text,"sticker_id":message.sticker_id}).to_string())
                .execute(&mut *txn).await?;
            sqlx::query(
                "INSERT INTO actions(event_seq, step_no, ordinal, payload, status)
                         VALUES (?, 0, 0, ?, 'pending')",
            )
            .bind(trigger.seq)
            .bind(payload.to_string())
            .execute(&mut *txn)
            .await?;
            outcome = "action_recorded";
            recorded = true;
        }
        sqlx::query(
            "UPDATE turns SET outcome = ?, input_tokens = ?, output_tokens = ?
                     WHERE event_seq = ? AND outcome = 'contact_claimed'",
        )
        .bind(outcome)
        .bind(
            step.and_then(|s| s.input_tokens)
                .and_then(|v| i64::try_from(v).ok()),
        )
        .bind(
            step.and_then(|s| s.output_tokens)
                .and_then(|v| i64::try_from(v).ok()),
        )
        .bind(trigger.seq)
        .execute(&mut *txn)
        .await?;
        if !recorded && current && !matches!(outcome, "silent" | "waiting") {
            sqlx::query("UPDATE direct_follow_ups SET state='open',retries=retries+1,claimed_seq=NULL,ended_ms=NULL,due_ms=?2
                WHERE claimed_seq=?1 AND state='claimed' AND retries=0 AND expires_ms>?2")
                .bind(trigger.seq).bind(jiff::Timestamp::now().as_millisecond()+300_000).execute(&mut *txn).await?;
        }
        txn.commit().await?;
        self.notify_admin("turn", Some(trigger.seq), outcome);
        if recorded {
            self.notify_admin("action", None, "pending");
            self.1.outbox.notify_one();
        }
        Ok(outcome)
    }

    pub async fn recover_actions(&self) -> Result<(), sqlx::Error> {
        let mut txn = self.0.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query(
            "UPDATE turns SET outcome = 'contact_interrupted' WHERE outcome = 'contact_claimed'",
        )
        .execute(&mut *txn)
        .await?;
        sqlx::query("UPDATE actions SET status = 'unknown' WHERE status = 'in_flight'")
            .execute(&mut *txn)
            .await?;
        Self::sync_action_results(&mut txn).await?;
        txn.commit().await
    }

    pub(crate) async fn claim_action(
        &self,
        attention: &crate::config::Attention,
    ) -> Result<Option<(i64, i64, i64, Action, Option<String>)>, sqlx::Error> {
        self.claim_action_at(attention, jiff::Timestamp::now().as_millisecond())
            .await
    }

    async fn claim_action_at(
        &self,
        attention: &crate::config::Attention,
        now_ms: i64,
    ) -> Result<Option<(i64, i64, i64, Action, Option<String>)>, sqlx::Error> {
        let pending: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM actions WHERE status = 'pending')")
                .fetch_one(&self.0)
                .await?;
        if !pending {
            return Ok(None);
        }
        let mut txn = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let mut settled = sqlx::query("UPDATE actions SET status = 'superseded'
                     WHERE status = 'pending' AND EXISTS (SELECT 1 FROM blocked_contact_claims b WHERE b.event_seq=actions.event_seq)")
            .execute(&mut *txn)
            .await?
            .rows_affected();
        static CANCEL_PENDING: LazyLock<String> = LazyLock::new(|| {
            format!(
            "UPDATE actions AS a SET status = 'superseded'
            WHERE a.status = 'pending'
              AND (json_extract(a.payload, '$.effect') IS NULL OR json_extract(a.payload, '$.effect') = 'write')
              AND ({CANCELLED_INPUT} OR EXISTS (
                SELECT 1 FROM invalid_context invalid WHERE invalid.turn_id=a.event_seq
              ))",
        )
        });
        settled += sqlx::query(&CANCEL_PENDING)
            .bind(MAX_PARTS_PER_EVENT as i64)
            .execute(&mut *txn)
            .await?
            .rows_affected();
        settled += sqlx::query(
            "UPDATE actions AS a SET status = 'skipped_predecessor'
            WHERE a.status = 'pending' AND json_extract(a.payload, '$.tool') IS NULL AND EXISTS (
                SELECT 1 FROM actions p WHERE p.event_seq = a.event_seq AND p.step_no = a.step_no
                    AND p.ordinal < a.ordinal AND json_extract(p.payload, '$.tool') IS NULL
                    AND p.status IN ('rejected', 'unknown', 'skipped_predecessor')
                    AND NOT (p.status='rejected' AND p.payload ->> '$.sticker_id' IS NOT NULL
                             AND trim(coalesce(p.payload ->> '$.text',''))=''))",
        )
        .execute(&mut *txn)
        .await?
        .rows_affected();
        settled += sqlx::query(
            "UPDATE actions AS a SET status = 'skipped_predecessor'
             WHERE a.status = 'pending' AND json_extract(a.payload, '$.client_id') = 'host:workspace'
               AND json_extract(a.payload, '$.tool') = 'workspace.upload'
               AND (SELECT p.status FROM actions p WHERE p.event_seq = a.event_seq
                   AND (p.step_no, p.ordinal) < (a.step_no, a.ordinal)
                   AND json_extract(p.payload, '$.client_id') = 'host:workspace'
                   AND json_extract(p.payload, '$.tool') IN ('workspace.write','workspace.edit','workspace.save_attachment','workspace.move')
                   AND COALESCE(
                       CASE WHEN json_extract(p.payload, '$.tool') = 'workspace.move'
                            THEN json_extract(p.payload, '$.arguments.to')
                            ELSE json_extract(p.payload, '$.arguments.path') END,
                       ''
                   ) = json_extract(a.payload, '$.arguments.path')
                   ORDER BY p.step_no DESC, p.ordinal DESC LIMIT 1)
                   NOT IN ('succeeded', 'pending', 'in_flight')",
        )
        .execute(&mut *txn)
        .await?
        .rows_affected();
        let legacy =
            attention.legacy_message_delivery == crate::config::LegacyDelivery::Conversational;
        static CLAIM: LazyLock<String> = LazyLock::new(|| {
            format!("{OUTBOX_TIMING}
            UPDATE actions SET status = 'in_flight', claimed_ms=?3 WHERE action_id = (
                SELECT a.action_id FROM timing a
                WHERE a.ready_ms <= ?3 AND NOT EXISTS (
                    SELECT 1 FROM actions p WHERE p.event_seq = a.event_seq AND p.step_no = a.step_no
                      AND p.ordinal < a.ordinal AND p.status IN ('pending', 'in_flight'))
                AND (SELECT count(*) FROM actions active
                      WHERE active.status = 'in_flight'
                        AND active.payload ->> '$.client_id'=a.payload ->> '$.client_id') < 2
                AND (NOT a.message OR (
                    NOT EXISTS (
                        SELECT 1 FROM actions active WHERE active.status='in_flight'
                          AND active.payload ->> '$.tool' IS NULL
                          AND active.payload ->> '$.client_id'=a.client_id
                          AND active.payload ->> '$.account'=a.account
                          AND active.payload ->> '$.conversation'=a.conversation
                    ) AND NOT EXISTS (
                        SELECT 1 FROM timing queued
                        WHERE queued.action_id<a.action_id AND queued.message
                          AND queued.client_id=a.client_id AND queued.account=a.account
                          AND queued.conversation=a.conversation
                          AND (a.paced OR queued.ready_ms<=?3 OR queued.event_seq=a.event_seq)
                    )
                ))
                ORDER BY a.action_id LIMIT 1
            ) RETURNING event_seq, step_no, ordinal, json_set(payload, '$.action_id', action_id),
                (SELECT CASE WHEN c.check_no>0 THEN 'chat_wait:' || c.check_no ELSE person_key END
                    FROM contact_claims c WHERE c.event_seq = actions.event_seq)")
        });
        let row: Option<(i64, i64, i64, String, Option<String>)> = sqlx::query_as(&CLAIM)
            .bind(attention.pace_replies)
            .bind(legacy)
            .bind(now_ms)
            .fetch_optional(&mut *txn)
            .await?;
        let parsed = row
            .map(|(turn_id, step, ordinal, payload, person)| {
                serde_json::from_str::<Action>(&payload)
                    .map(|action| (turn_id, step, ordinal, action, person))
                    .map_err(|error| sqlx::Error::Decode(Box::new(error)))
            })
            .transpose()?;
        txn.commit().await?;
        if settled > 0 {
            self.1.turns.notify_one();
            self.notify_admin("action", None, "superseded");
        }
        if let Some((_, _, _, ref action, _)) = parsed {
            self.notify_admin("action", Some(action.action_id), "in_flight");
        }
        Ok(parsed)
    }

    pub async fn next_paced_delay(
        &self,
        attention: &crate::config::Attention,
    ) -> Result<Option<std::time::Duration>, sqlx::Error> {
        if !attention.pace_replies {
            return Ok(None);
        }
        let now = jiff::Timestamp::now().as_millisecond();
        let legacy =
            attention.legacy_message_delivery == crate::config::LegacyDelivery::Conversational;
        static NEXT_READY: LazyLock<String> = LazyLock::new(|| {
            format!(
                "{OUTBOX_TIMING}
            SELECT min(ready_ms) FROM timing WHERE ready_ms>?3"
            )
        });
        let next: Option<i64> = sqlx::query_scalar(&NEXT_READY)
            .bind(true)
            .bind(legacy)
            .bind(now)
            .fetch_one(&self.0)
            .await?;
        Ok(next.map(|deadline| std::time::Duration::from_millis((deadline - now) as u64)))
    }

    pub async fn has_delivery_backlog(&self) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM actions WHERE status IN ('pending','in_flight'))",
        )
        .fetch_one(&self.0)
        .await
    }

    pub(crate) async fn has_open_actions(&self, turn: i64) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM actions WHERE event_seq = ? AND status IN ('pending', 'in_flight'))")
            .bind(turn).fetch_one(&self.0).await
    }

    pub const WEB_SEARCH_DAILY_LIMIT: u32 = 20;

    pub async fn reserve_search(&self, action_id: i64, day: &str) -> Result<bool, sqlx::Error> {
        let changed = sqlx::query(
            "INSERT INTO web_search_usage(action_id, utc_day)
             SELECT a.action_id, ?2 FROM actions a WHERE a.action_id=?1 AND a.status='in_flight'
             AND (SELECT count(*) FROM web_search_usage WHERE utc_day=?2) < ?3
             AND NOT EXISTS (SELECT 1 FROM web_search_usage u JOIN actions earlier ON earlier.action_id=u.action_id
                             WHERE earlier.event_seq=a.event_seq)
             ON CONFLICT DO NOTHING"
        ).bind(action_id).bind(day).bind(Self::WEB_SEARCH_DAILY_LIMIT).execute(&self.0).await?;
        Ok(changed.rows_affected() == 1)
    }

    pub async fn release_search(&self, action_id: i64) -> Result<(), sqlx::Error> {
        sqlx::query("DELETE FROM web_search_usage WHERE action_id=?1")
            .bind(action_id)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    pub async fn reserve_image_generation(
        &self,
        action_id: i64,
        day: &str,
        limit: u32,
    ) -> Result<bool, sqlx::Error> {
        let changed = sqlx::query(
            "INSERT INTO image_generation_usage(action_id,utc_day)
             SELECT action_id,?2 FROM actions WHERE action_id=?1 AND status='in_flight'
               AND (SELECT count(*) FROM image_generation_usage WHERE utc_day=?2) < ?3
             ON CONFLICT DO NOTHING",
        )
        .bind(action_id)
        .bind(day)
        .bind(limit)
        .execute(&self.0)
        .await?;
        Ok(changed.rows_affected() == 1)
    }

    pub async fn release_image_generation(&self, action_id: i64) -> Result<(), sqlx::Error> {
        sqlx::query("DELETE FROM image_generation_usage WHERE action_id=?1")
            .bind(action_id)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    pub async fn image_generation_used(&self, day: &str) -> Result<u32, sqlx::Error> {
        sqlx::query_scalar("SELECT count(*) FROM image_generation_usage WHERE utc_day=?")
            .bind(day)
            .fetch_one(&self.0)
            .await
    }

    pub async fn record_action(&self, id: i64, status: &ActionStatus) -> Result<(), sqlx::Error> {
        if matches!(status, ActionStatus::Deferred) {
            return Ok(());
        }
        let receipts = &self.1.receipts;
        *receipts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(id)
            .or_default() += 1;
        let _pending = PendingReceipt { receipts, id };
        let mut delay = Duration::from_millis(50);
        let data = status.data().map(Value::to_string);
        loop {
            // The status trigger updates the matching tool call in this same statement.
            let written = sqlx::query("UPDATE actions SET status=?, result_data=?, completed_ms=CAST(unixepoch('subsec')*1000 AS INTEGER)
                WHERE action_id=? AND status='in_flight'")
                .bind(status.as_str()).bind(&data).bind(id).execute(&self.0).await;
            match written {
                Ok(result) => {
                    if result.rows_affected() > 0 {
                        self.notify_admin("action", Some(id), status.as_str());
                        self.1.turns.notify_one();
                        self.1.outbox.notify_one();
                    } else {
                        tracing::debug!(event = "outbox.late_receipt", action_id = id);
                    }
                    return Ok(());
                }
                Err(error) if sqlite_contention(&error) => {
                    tracing::warn!(event="outbox.receipt_retry", action_id=id, %error);
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(Duration::from_secs(2));
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Close abandoned claims even if no new actions arrive and maintenance is busy.
    pub async fn expire_action_claims(&self) -> Result<u64, sqlx::Error> {
        let cutoff = jiff::Timestamp::now().as_millisecond() - ACTION_LEASE_MS;
        let due: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM actions WHERE status='in_flight' AND claimed_ms<=?)",
        )
        .bind(cutoff)
        .fetch_one(&self.0)
        .await?;
        if !due {
            return Ok(0);
        }
        let mut txn = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let expired: Vec<i64> = sqlx::query_scalar(
            "SELECT action_id FROM actions WHERE status='in_flight' AND claimed_ms<=?",
        )
        .bind(cutoff)
        .fetch_all(&mut *txn)
        .await?;
        let abandoned = {
            let receipts = self.1.receipts.lock().unwrap_or_else(|e| e.into_inner());
            expired
                .into_iter()
                .filter(|id| !receipts.contains_key(id))
                .collect::<Vec<_>>()
        };
        let count = sqlx::query("UPDATE actions SET status='unknown', completed_ms=CAST(unixepoch('subsec')*1000 AS INTEGER)
            WHERE action_id IN (SELECT value FROM json_each(?))")
            .bind(serde_json::json!(abandoned).to_string()).execute(&mut *txn).await?.rows_affected();
        txn.commit().await?;
        if count > 0 {
            for id in abandoned {
                self.notify_admin("action", Some(id), "unknown");
            }
            tracing::warn!(event = "outbox.claims_expired", count);
            self.1.turns.notify_one();
            self.1.outbox.notify_one();
        }
        Ok(count)
    }

    async fn sync_action_results(
        txn: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE tool_calls AS t SET status = a.status FROM actions a
            WHERE t.event_seq = a.event_seq AND t.step_no = a.step_no AND t.ordinal = a.ordinal
                AND t.status != a.status AND a.status != 'in_flight'",
        )
        .execute(&mut **txn)
        .await?;
        Ok(())
    }
}

// Release the registry entry even if the receipt task is cancelled.
struct PendingReceipt<'a> {
    receipts: &'a std::sync::Mutex<std::collections::HashMap<i64, usize>>,
    id: i64,
}

impl Drop for PendingReceipt<'_> {
    fn drop(&mut self) {
        let mut receipts = self.receipts.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = receipts.get_mut(&self.id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                receipts.remove(&self.id);
            }
        }
    }
}

fn sqlite_contention(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(|error| error.code())
        .and_then(|code| code.parse::<i32>().ok())
        .is_some_and(|code| matches!(code & 0xff, 5 | 6)) // SQLITE_BUSY / SQLITE_LOCKED, including extended codes
}

#[cfg(test)]
mod pacing_tests {
    use super::*;

    #[tokio::test]
    async fn busy_receipt_survives_and_abandoned_claim_releases_its_turn() {
        use sqlx::sqlite::SqliteConnectOptions;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("claims.db");
        let inbox = Inbox::open(&path).await.unwrap();
        let pool = sqlx::SqlitePool::connect_with(
            SqliteConnectOptions::new()
                .filename(&path)
                .busy_timeout(Duration::from_millis(5)),
        )
        .await
        .unwrap();
        let inbox = Inbox(pool, inbox.1);
        let mut ids = Vec::new();
        for room in ["receipt", "abandoned", "fresh"] {
            let event = serde_json::from_value(serde_json::json!({
                "account":"bot","conversation":room,"actor":"person","external_event_id":room,
                "kind":"message","hint":"interactive","content":{}
            }))
            .unwrap();
            let seq = inbox.publish("client", &event).await.unwrap().seq;
            sqlx::query("INSERT INTO turns(event_seq,outcome) VALUES (?,'action_recorded')")
                .bind(seq)
                .execute(&inbox.0)
                .await
                .unwrap();
            sqlx::query("INSERT INTO turn_events(turn_id,event_seq) VALUES (?,?)")
                .bind(seq)
                .bind(seq)
                .execute(&inbox.0)
                .await
                .unwrap();
            sqlx::query("DELETE FROM pending_events WHERE seq=?")
                .bind(seq)
                .execute(&inbox.0)
                .await
                .unwrap();
            sqlx::query("INSERT INTO turn_continuations(turn_id,next_step,attempts,proactive) VALUES (?,1,1,0)")
                .bind(seq).execute(&inbox.0).await.unwrap();
            sqlx::query("INSERT INTO tool_calls(event_seq,step_no,ordinal,call_id,name,status) VALUES (?,0,0,'read','platform_call','pending')")
                .bind(seq).execute(&inbox.0).await.unwrap();
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO actions(event_seq,step_no,ordinal,payload,status,claimed_ms)
                VALUES (?,0,0,json_object('client_id','host:test','account','bot','conversation',?,'tool','read','effect','read'),'in_flight',?) RETURNING action_id",
            )
            .bind(seq)
            .bind(room)
            .bind(if room == "fresh" {
                jiff::Timestamp::now().as_millisecond()
            } else {
                1
            })
            .fetch_one(&inbox.0)
            .await
            .unwrap();
            ids.push((seq, id));
        }
        let event = serde_json::from_value(serde_json::json!({
            "account":"bot","conversation":"receipt","actor":"person","external_event_id":"followup",
            "kind":"message","hint":"interactive","content":{}
        })).unwrap();
        inbox.publish("client", &event).await.unwrap();
        assert!(
            inbox
                .continuation(None, &Default::default())
                .await
                .unwrap()
                .is_none()
        );

        let write_lock = inbox.0.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let writer = inbox.clone();
        let (turn, action) = ids[0];
        let reply = tokio::spawn(async move {
            writer
                .record_action(
                    action,
                    &ActionStatus::SucceededWith(serde_json::json!({"value":42})),
                )
                .await
                .unwrap();
        });
        // Longer than busy_timeout, shorter than the first retry. Recovery can run first.
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!reply.is_finished());
        assert!(inbox.1.receipts.lock().unwrap().contains_key(&action));
        write_lock.commit().await.unwrap();
        assert_eq!(inbox.expire_action_claims().await.unwrap(), 1);
        reply.await.unwrap();

        let resumed = inbox
            .continuation(Some(turn), &Default::default())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resumed.exchanges[0].results[0]["data"]["value"], 42);
        assert_eq!(resumed.batch[1].event.external_event_id, "followup");
        let (abandoned_turn, abandoned_action) = ids[1];
        inbox
            .record_action(abandoned_action, &ActionStatus::Succeeded)
            .await
            .unwrap();
        let resumed = inbox
            .continuation(Some(abandoned_turn), &Default::default())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resumed.exchanges[0].results[0]["status"], "unknown");
        assert!(
            inbox
                .continuation(Some(ids[2].0), &Default::default())
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn image_generation_quota_is_atomic_and_idempotent_by_action() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = Inbox::open(&dir.path().join("quota.sqlite")).await.unwrap();
        let event = serde_json::from_value(serde_json::json!({
            "account":"bot","conversation":"room","actor":"alice","external_event_id":"draw",
            "kind":"message","content":{"text":"draw"}
        }))
        .unwrap();
        let seq = inbox.publish("client", &event).await.unwrap().seq;
        sqlx::query("INSERT INTO turns(event_seq,outcome) VALUES (?,'action_recorded')")
            .bind(seq)
            .execute(&inbox.0)
            .await
            .unwrap();
        let mut ids = Vec::new();
        for ordinal in 0..3 {
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO actions(event_seq,step_no,ordinal,payload,status)
                    VALUES (?,0,?,'{}','in_flight') RETURNING action_id",
            )
            .bind(seq)
            .bind(ordinal)
            .fetch_one(&inbox.0)
            .await
            .unwrap();
            ids.push(id);
        }
        let day = "2026-12-11";
        let (a, b) = tokio::join!(
            inbox.reserve_image_generation(ids[0], day, 1),
            inbox.reserve_image_generation(ids[1], day, 1)
        );
        let a = a.unwrap();
        assert_ne!(a, b.unwrap());
        assert_eq!(inbox.image_generation_used(day).await.unwrap(), 1);
        assert!(
            !inbox
                .reserve_image_generation(if a { ids[0] } else { ids[1] }, "2026-12-12", 1)
                .await
                .unwrap()
        );
        assert!(
            inbox
                .reserve_image_generation(ids[2], "2026-12-12", 1)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn first_reply_waits_and_an_immediate_action_can_pass_it() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = Inbox::open(&dir.path().join("pacing.db")).await.unwrap();
        for (id, delivery) in [("ordinary", "conversational"), ("urgent", "immediate")] {
            let event = serde_json::from_value(serde_json::json!({
                "account":"bot","conversation":"room","actor":"person","external_event_id":id,
                "kind":"message","delivery":delivery,"content":{}
            }))
            .unwrap();
            let receipt = inbox.publish("client", &event).await.unwrap();
            sqlx::query(
                "INSERT INTO actions(event_seq,step_no,ordinal,payload,status,enqueued_ms)
                VALUES (?,0,0,?,'pending',10000)",
            )
            .bind(receipt.seq)
            .bind(
                serde_json::json!({"client_id":"client","account":"bot","conversation":"room",
                    "text":if id == "ordinary" { "字".repeat(100) } else { id.into() }})
                .to_string(),
            )
            .execute(&inbox.0)
            .await
            .unwrap();
        }
        let options = crate::config::Attention::default();
        let (_, _, _, urgent, _) = inbox
            .claim_action_at(&options, 10_000)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(urgent.text, "urgent");
        inbox
            .record_action(urgent.action_id, &ActionStatus::Succeeded)
            .await
            .unwrap();
        assert!(
            inbox
                .claim_action_at(&options, 12_499)
                .await
                .unwrap()
                .is_none()
        );
        let (_, _, _, ordinary, _) = inbox
            .claim_action_at(&options, 12_500)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ordinary.text.chars().count(), 100);
    }
}

#[cfg(test)]
mod reply_media_tests {
    use super::*;
    #[tokio::test]
    async fn withdrawal_during_synthesis_and_unavailable_sticker_before_text() {
        let dir = tempfile::tempdir().unwrap();
        let db = Inbox::open(&dir.path().join("media.db")).await.unwrap();
        sqlx::raw_sql(r#"
          INSERT INTO events VALUES(1,'c','bot','q1','{"conversation":"one","actor":"u","kind":"message"}',1);
          INSERT INTO events VALUES(2,'c','bot','q2','{"conversation":"two","actor":"u","kind":"message"}',2);
          INSERT INTO turns(event_seq,outcome) VALUES(1,'action_recorded'),(2,'action_recorded');
          INSERT INTO turn_events(turn_id,event_seq) VALUES(1,1),(2,2);
          INSERT INTO actions(event_seq,step_no,ordinal,payload,status) VALUES
           (1,0,0,'{"client_id":"c","account":"bot","conversation":"one","text":"hi","voice":true}','in_flight'),
           (2,0,0,'{"client_id":"c","account":"bot","conversation":"two","text":"","sticker_id":12}','rejected'),
           (2,0,1,'{"client_id":"c","account":"bot","conversation":"two","text":"still here"}','pending');
        "#).execute(&db.0).await.unwrap();
        assert!(!db.message_superseded(1).await.unwrap());
        sqlx::query(r#"INSERT INTO events VALUES(3,'c','bot','r','{"kind":"message.retract","actor":"u","conversation":"one","relates_to":"q1"}',3)"#)
            .execute(&db.0).await.unwrap();
        assert!(db.message_superseded(1).await.unwrap());
        let (_, _, _, action, _) = db.claim_action(&Default::default()).await.unwrap().unwrap();
        assert_eq!(action.text, "still here");
    }
}
