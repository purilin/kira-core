use crate::{
    catalog::Scope,
    config::{Attention, LegacyDelivery},
    context::{HistoryItem, ToolExchange},
    turn::{Action, ActionStatus, Effect, ModelStep, RequestedCall, StepCommit, ToolDecision},
};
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
    #[serde(default, flatten)]
    pub conversation_options: ConversationOptions,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ConversationOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_kind: Option<ConversationKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<Delivery>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relates_to: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationKind {
    Direct,
    Group,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    Immediate,
    Conversational,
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

pub(crate) struct Continuation {
    pub trigger: PendingEvent,
    pub batch: Vec<PendingEvent>,
    pub proactive: bool,
    pub exchanges: Vec<ToolExchange>,
    pub attempts: usize,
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
        let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
        let version: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&mut *transaction)
            .await?;
        if version > 5 {
            return Err(sqlx::Error::Protocol(format!(
                "database schema version {version} is newer than this host"
            )));
        }
        if version == 0 {
            sqlx::raw_sql(include_str!("../migrations/0001_inbox.sql"))
                .execute(&mut *transaction)
                .await?;
        }
        if version < 2 {
            sqlx::raw_sql(include_str!("../migrations/0002_ordered_actions.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 2")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 3 {
            sqlx::raw_sql(include_str!("../migrations/0003_conversation_batches.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 3")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 4 {
            sqlx::raw_sql(include_str!("../migrations/0004_platform_tools.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 4")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 5 {
            sqlx::raw_sql(include_str!("../migrations/0005_turn_continuations.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 5")
                .execute(&mut *transaction)
                .await?;
        }
        transaction.commit().await?;
        Ok(Self(pool))
    }

    pub async fn publish(&self, client_id: &str, event: &Event) -> Result<Receipt, sqlx::Error> {
        let payload =
            serde_json::to_string(event).map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
        let mut transaction = self.0.begin().await?;
        let inserted = sqlx::query_scalar::<_, i64>(
            "INSERT INTO events(client_id, account, external_id, payload, received_ms) VALUES (?, ?, ?, ?, CAST(unixepoch('subsec') * 1000 AS INTEGER))              ON CONFLICT(client_id, account, external_id) DO NOTHING RETURNING seq",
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

    pub async fn client_label(&self, id: &str) -> Result<Option<String>, sqlx::Error> {
        sqlx::query_scalar("SELECT label FROM clients WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.0)
            .await
    }

    pub async fn client_id(&self, label: &str) -> Result<Option<String>, sqlx::Error> {
        sqlx::query_scalar("SELECT id FROM clients WHERE label = ?")
            .bind(label)
            .fetch_optional(&self.0)
            .await
    }

    pub async fn set_tool_grant(
        &self,
        origin: &Scope,
        target: &Scope,
        tool: &str,
        enabled: bool,
    ) -> Result<(), sqlx::Error> {
        let statement = if enabled {
            "INSERT OR IGNORE INTO tool_grants VALUES (?, ?, ?, ?, ?, ?, ?)"
        } else {
            "DELETE FROM tool_grants WHERE from_client = ? AND from_account = ? AND from_conversation = ?
                AND to_client = ? AND to_account = ? AND to_conversation = ? AND tool = ?"
        };
        sqlx::query(statement)
            .bind(&origin.client_id)
            .bind(&origin.account)
            .bind(&origin.conversation)
            .bind(&target.client_id)
            .bind(&target.account)
            .bind(&target.conversation)
            .bind(tool)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    pub async fn tool_grants(&self, origin: &Scope) -> Result<Vec<(Scope, String)>, sqlx::Error> {
        let rows: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT to_client, to_account, to_conversation, tool FROM tool_grants
             WHERE from_client = ? AND from_account = ? AND from_conversation = ?
             ORDER BY to_client, to_account, to_conversation, tool LIMIT 128",
        )
        .bind(&origin.client_id)
        .bind(&origin.account)
        .bind(&origin.conversation)
        .fetch_all(&self.0)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(client_id, account, conversation, tool)| {
                (
                    Scope {
                        client_id,
                        account,
                        conversation,
                    },
                    tool,
                )
            })
            .collect())
    }

    pub async fn unread_count(&self, target: &Scope) -> Result<u32, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT count(*) FROM events e JOIN pending_events p ON p.seq = e.seq
             WHERE e.client_id = ? AND e.account = ? AND json_extract(e.payload, '$.conversation') = ?",
        ).bind(&target.client_id).bind(&target.account).bind(&target.conversation)
            .fetch_one(&self.0).await
    }

    pub async fn tool_allowed(
        &self,
        origin: &Scope,
        target: &Scope,
        tool: &str,
    ) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM tool_grants WHERE from_client = ? AND from_account = ?
            AND from_conversation = ? AND to_client = ? AND to_account = ? AND to_conversation = ? AND tool = ?)")
            .bind(&origin.client_id).bind(&origin.account).bind(&origin.conversation)
            .bind(&target.client_id).bind(&target.account).bind(&target.conversation).bind(tool)
            .fetch_one(&self.0).await
    }

    pub(crate) async fn next_for_turn(
        &self,
        proactive_due: bool,
        options: &Attention,
    ) -> Result<Option<(PendingEvent, Vec<PendingEvent>, bool, bool)>, sqlx::Error> {
        let mut txn = self.0.begin().await?;
        let row: Option<(i64, String, String, bool, bool, bool)> = sqlx::query_as(
            "WITH messages AS (
                SELECT e.*, json_extract(payload, '$.conversation') AS room,
                    json_extract(payload, '$.hint') AS hint,
                    COALESCE(json_extract(payload, '$.delivery'),
                        CASE WHEN ?1 AND json_extract(payload, '$.kind') = 'message'
                            THEN 'conversational' ELSE 'immediate' END) = 'conversational' AS batchable
                FROM pending_events p JOIN events e ON p.seq = e.seq
             ), candidates AS (
                SELECT m.*,
                    EXISTS(SELECT 1 FROM focus f WHERE f.client_id = m.client_id
                        AND f.account = m.account AND f.conversation = m.room
                        AND f.expires_at > unixepoch() AND m.seq > f.after_seq) AS focused,
                    EXISTS(SELECT 1 FROM watches w WHERE w.client_id = m.client_id
                        AND w.account = m.account AND w.conversation = m.room
                        AND w.actor = json_extract(m.payload, '$.actor')
                        AND (w.event_kind IS NULL OR w.event_kind = json_extract(m.payload, '$.kind'))
                        AND m.seq > w.after_seq AND w.expires_at > unixepoch()) AS watched,
                    max(received_ms) OVER room_window AS last_ms,
                    first_value(CASE WHEN json_extract(payload, '$.conversation_kind') = 'direct'
                        THEN ?3 ELSE ?4 END) OVER room_window AS quiet_time,
                    count(*) OVER room_window AS batch_size
                FROM messages m WINDOW room_window AS (
                  PARTITION BY client_id, account, room, batchable
                  ORDER BY seq DESC ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING)
             )
             SELECT seq, client_id, payload, focused, watched, batchable FROM candidates
             WHERE (?2 OR focused OR watched OR hint IN ('wake', 'interactive'))
               AND (NOT batchable OR batch_size >= 32 OR received_ms = 0
                    OR min(last_ms + quiet_time, received_ms + ?5)
                        <= CAST(unixepoch('subsec') * 1000 AS INTEGER))
             ORDER BY CASE WHEN NOT batchable AND hint IN ('wake', 'interactive') THEN 0
                           WHEN hint IN ('wake','interactive') THEN 1 WHEN watched THEN 2
                           WHEN focused THEN 3 ELSE 4 END, seq LIMIT 1",
        )
        .bind(options.legacy_message_delivery == LegacyDelivery::Conversational)
        .bind(proactive_due).bind(options.direct_quiet_ms).bind(options.group_quiet_ms)
        .bind(options.max_batch_wait_ms).fetch_optional(&mut *txn).await?;
        let Some((seq, client_id, payload, focused, watched, batchable)) = row else {
            return Ok(None);
        };
        let trigger = Self::decode_pending(seq, client_id, &payload)?;
        let mut batch = if batchable {
            let rows: Vec<(i64, String, String)> = sqlx::query_as(
                "SELECT e.seq, e.client_id, e.payload FROM pending_events p JOIN events e ON p.seq = e.seq
                 WHERE e.client_id = ?1 AND e.account = ?2 AND json_extract(e.payload, '$.conversation') = ?3
                   AND (e.seq = ?4 OR json_extract(e.payload, '$.hint') = 'background'
                     OR COALESCE(json_extract(e.payload, '$.delivery'),
                         CASE WHEN ?5 AND json_extract(e.payload, '$.kind')='message'
                              THEN 'conversational' ELSE 'immediate' END) = 'conversational')
                 ORDER BY e.seq != ?4, abs(e.seq - ?4), e.seq LIMIT 32",
            ).bind(&trigger.client_id).bind(&trigger.event.account).bind(&trigger.event.conversation)
                .bind(seq).bind(options.legacy_message_delivery == LegacyDelivery::Conversational)
                .fetch_all(&mut *txn).await?;
            rows.into_iter()
                .map(|(seq, client, payload)| Self::decode_pending(seq, client, &payload))
                .collect::<Result<Vec<_>, _>>()?
        } else {
            vec![Self::decode_pending(
                seq,
                trigger.client_id.clone(),
                &payload,
            )?]
        };
        batch.sort_unstable_by_key(|entry| entry.seq);
        txn.commit().await?;
        Ok(Some((trigger, batch, focused, watched)))
    }

    fn decode_pending(
        seq: i64,
        client_id: String,
        payload: &str,
    ) -> Result<PendingEvent, sqlx::Error> {
        let event = serde_json::from_str(payload).map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
        Ok(PendingEvent {
            seq,
            client_id,
            event,
        })
    }

    pub(crate) async fn recent_context(
        &self,
        current: &PendingEvent,
    ) -> Result<Vec<HistoryItem>, sqlx::Error> {
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "WITH scoped_events AS (
                SELECT te.rowid AS position, te.turn_id, e.payload
                FROM events e JOIN turn_events te ON te.event_seq = e.seq
                WHERE e.client_id = ?1 AND e.account = ?2 AND json_extract(e.payload, '$.conversation') = ?3
                  AND te.turn_id != ?4
             ), timeline AS (
                 SELECT position, 0 AS outgoing, 0 AS step_no, 0 AS ordinal, payload FROM scoped_events
                 UNION ALL
                 SELECT s.position, 1, a.step_no, a.ordinal, a.payload
                 FROM (SELECT max(position) AS position, turn_id FROM scoped_events GROUP BY turn_id) s
                 JOIN actions a ON a.event_seq = s.turn_id
                 WHERE a.status = 'succeeded' AND json_extract(a.payload, '$.tool') IS NULL
                 UNION ALL
                 SELECT s.position, 2, a.step_no, a.ordinal,
                     json_object('capability',json_extract(a.payload, '$.tool'),'status',a.status,
                         'account',json_extract(a.payload, '$.account'),
                         'conversation',json_extract(a.payload, '$.conversation'),
                         'data', CASE WHEN length(a.result_data) <= 2048 AND (
                            json_extract(a.payload, '$.client_id') LIKE 'plugin:%'
                            OR g.tool IS NOT NULL) THEN json(a.result_data) END)
                 FROM (SELECT max(position) AS position, turn_id FROM scoped_events GROUP BY turn_id) s
                 JOIN actions a ON a.event_seq = s.turn_id
                 LEFT JOIN tool_grants g ON g.from_client = ?1 AND g.from_account = ?2 AND g.from_conversation = ?3
                    AND g.to_client = json_extract(a.payload, '$.client_id')
                    AND g.to_account = json_extract(a.payload, '$.account')
                    AND g.to_conversation = json_extract(a.payload, '$.conversation')
                    AND g.tool = json_extract(a.payload, '$.tool')
                 WHERE json_extract(a.payload, '$.effect') = 'read'
                    AND a.status NOT IN ('pending','in_flight')
                    AND (json_extract(a.payload, '$.client_id') LIKE 'plugin:%' OR g.tool IS NOT NULL)
             )
             SELECT outgoing, payload FROM timeline ORDER BY position DESC, step_no DESC, ordinal DESC, outgoing DESC LIMIT 8",
        ).bind(&current.client_id).bind(&current.event.account).bind(&current.event.conversation).bind(current.seq)
            .fetch_all(&self.0).await?;
        let mut remaining = 16 * 1024;
        let mut history = Vec::new();
        for (outgoing, payload) in rows {
            let content = if payload.len() <= remaining {
                remaining -= payload.len();
                serde_json::from_str::<Value>(&payload)
                    .map_err(|e| sqlx::Error::Decode(Box::new(e)))?
            } else {
                serde_json::json!({"omitted": "message exceeded history size limit"})
            };
            history.push(HistoryItem {
                role: match outgoing {
                    1 => "assistant",
                    2 => "tool",
                    _ => "participant",
                },
                content: if outgoing == 1 {
                    content.get("text").cloned().unwrap_or(content)
                } else {
                    content
                },
            });
        }
        history.reverse();
        Ok(history)
    }

    pub(crate) async fn finish_turn(
        &self,
        pending: &PendingEvent,
        batch: &[PendingEvent],
        step: &ModelStep,
        decisions: &[ToolDecision<'_>],
        commit: StepCommit,
    ) -> Result<(), sqlx::Error> {
        let StepCommit {
            step_no,
            proactive,
            keep_focus,
            continue_turn,
            provider_failed,
        } = commit;
        let seq = pending.seq;
        let last = batch.last().map_or(seq, |event| event.seq);
        let mut txn = self.0.begin().await?;
        let has_actions = decisions
            .iter()
            .any(|decision| matches!(decision.effect, Effect::Send(_) | Effect::External(_)));
        let has_watch = decisions
            .iter()
            .any(|decision| matches!(decision.effect, Effect::Watch(_)));
        sqlx::query("INSERT INTO turns VALUES (?, ?, ?, ?)
            ON CONFLICT(event_seq) DO UPDATE SET
            outcome = CASE WHEN excluded.outcome = 'silent' THEN turns.outcome ELSE excluded.outcome END,
            input_tokens = COALESCE(turns.input_tokens + excluded.input_tokens, turns.input_tokens, excluded.input_tokens),
            output_tokens = COALESCE(turns.output_tokens + excluded.output_tokens, turns.output_tokens, excluded.output_tokens)")
            .bind(seq)
            .bind(if provider_failed {
                "provider_failed"
            } else if step.incomplete {
                "incomplete"
            } else if has_actions {
                "action_recorded"
            } else if has_watch {
                "waiting"
            } else {
                "silent"
            })
            .bind(step.input_tokens.and_then(|n| i64::try_from(n).ok()))
            .bind(step.output_tokens.and_then(|n| i64::try_from(n).ok()))
            .execute(&mut *txn)
            .await?;
        for (ordinal, decision) in decisions.iter().enumerate() {
            let data = match &decision.effect {
                Effect::Found(results) => Some(results.to_string()),
                _ => None,
            };
            sqlx::query("INSERT INTO tool_calls(event_seq, step_no, ordinal, call_id, name, status, result_data, arguments)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?)")
                .bind(seq).bind(step_no).bind(ordinal as i64).bind(&decision.request.id)
                .bind(&decision.request.name).bind(decision.effect.status()).bind(data)
                .bind(decision.request.arguments.as_ref().map(Value::to_string))
                .execute(&mut *txn).await?;
            let payload = match &decision.effect {
                Effect::Send(text) => Some(serde_json::json!({
                    "client_id": pending.client_id, "account": pending.event.account,
                    "conversation": pending.event.conversation, "text": text
                })),
                Effect::External(external) => {
                    let (tool, arguments) = external.as_ref();
                    Some(serde_json::json!({
                        "client_id": tool.target.client_id, "account": tool.target.account,
                        "conversation": tool.target.conversation, "tool": tool.spec.id,
                        "arguments": arguments, "effect": tool.spec.effect,
                        "origin": Scope {
                            client_id: pending.client_id.clone(), account: pending.event.account.clone(),
                            conversation: pending.event.conversation.clone(),
                        }
                    }))
                }
                _ => None,
            };
            if let Some(payload) = payload {
                sqlx::query("INSERT INTO actions(event_seq, step_no, ordinal, payload, status) VALUES (?, ?, ?, ?, 'pending')")
                    .bind(seq).bind(step_no).bind(ordinal as i64).bind(payload.to_string()).execute(&mut *txn).await?;
            }
        }
        if step_no == 0 {
            for event in batch {
                sqlx::query("INSERT INTO turn_events(turn_id, event_seq) VALUES (?, ?)")
                    .bind(seq)
                    .bind(event.seq)
                    .execute(&mut *txn)
                    .await?;
                sqlx::query("DELETE FROM pending_events WHERE seq = ?")
                    .bind(event.seq)
                    .execute(&mut *txn)
                    .await?;
            }
            sqlx::query(
            "DELETE FROM watches WHERE expires_at <= unixepoch() OR EXISTS(
              SELECT 1 FROM turn_events te JOIN events e ON e.seq = te.event_seq
              WHERE te.turn_id = ? AND e.seq > watches.after_seq AND e.client_id = watches.client_id
                AND e.account = watches.account AND json_extract(e.payload, '$.conversation') = watches.conversation
                AND json_extract(e.payload, '$.actor') = watches.actor
                AND (watches.event_kind IS NULL OR watches.event_kind = json_extract(e.payload, '$.kind')))",
        ).bind(seq).execute(&mut *txn).await?;
        }
        let mut waiting = false;
        for watch in decisions.iter().filter_map(|d| match &d.effect {
            Effect::Watch(watch) => Some(watch),
            _ => None,
        }) {
            waiting = true;
            sqlx::query(
                "INSERT INTO watches(client_id, account, conversation, actor, after_seq, expires_at, event_kind)
                 SELECT client_id, account, json_extract(payload, '$.conversation'), ?, ?, unixepoch() + ?, ?
                 FROM events WHERE seq = ?
                 ON CONFLICT(client_id, account, conversation, actor) DO UPDATE SET
                   after_seq = excluded.after_seq, expires_at = excluded.expires_at, event_kind = excluded.event_kind",
            ).bind(&watch.actor).bind(last).bind(watch.seconds).bind(&watch.event_kind).bind(seq).execute(&mut *txn).await?;
        }
        if waiting {
            sqlx::query("DELETE FROM focus WHERE slot = 1")
                .execute(&mut *txn)
                .await?;
        } else if step_no == 0 && keep_focus {
            sqlx::query(
                "INSERT INTO focus(slot, client_id, account, conversation, expires_at, after_seq)
                 SELECT 1, client_id, account, json_extract(payload, '$.conversation'), unixepoch() + 120, ?
                 FROM events WHERE seq = ?
                 ON CONFLICT(slot) DO UPDATE SET
                   client_id = excluded.client_id, account = excluded.account,
                   conversation = excluded.conversation, expires_at = excluded.expires_at, after_seq = excluded.after_seq",
            ).bind(last).bind(seq).execute(&mut *txn).await?;
        }
        if continue_turn {
            sqlx::query("INSERT INTO turn_continuations(turn_id, next_step, attempts, proactive)
                VALUES (?, ?, 1, ?) ON CONFLICT(turn_id) DO UPDATE SET next_step = excluded.next_step")
                .bind(seq).bind(step_no + 1).bind(proactive).execute(&mut *txn).await?;
        } else {
            sqlx::query("DELETE FROM turn_continuations WHERE turn_id = ?")
                .bind(seq)
                .execute(&mut *txn)
                .await?;
        }
        txn.commit().await?;
        Ok(())
    }

    pub(crate) async fn continuation(&self) -> Result<Option<Continuation>, sqlx::Error> {
        let row: Option<(i64, i64, i64, bool)> = sqlx::query_as(
            "SELECT turn_id, next_step, attempts, proactive FROM turn_continuations ORDER BY turn_id LIMIT 1",
        ).fetch_optional(&self.0).await?;
        let Some((id, next_step, attempts, proactive)) = row else {
            return Ok(None);
        };
        let rows: Vec<(i64, String, String)> = sqlx::query_as(
            "SELECT e.seq, e.client_id, e.payload FROM turn_events te JOIN events e ON e.seq = te.event_seq
             WHERE te.turn_id = ? ORDER BY e.seq",
        ).bind(id).fetch_all(&self.0).await?;
        let mut trigger = None;
        let mut batch = Vec::new();
        for (seq, client_id, payload) in rows {
            if seq == id {
                trigger = Some(Self::decode_pending(seq, client_id.clone(), &payload)?);
            }
            batch.push(Self::decode_pending(seq, client_id, &payload)?);
        }
        let trigger = trigger.ok_or(sqlx::Error::RowNotFound)?;
        let mut exchanges = Vec::new();
        for step_no in 0..next_step {
            let calls: Vec<(Option<String>, String, Option<String>)> = sqlx::query_as(
                "SELECT call_id, name, arguments FROM tool_calls WHERE event_seq = ? AND step_no = ? ORDER BY ordinal",
            ).bind(id).bind(step_no).fetch_all(&self.0).await?;
            let calls = calls
                .into_iter()
                .map(|(id, name, args)| {
                    let arguments = args
                        .map(|args| serde_json::from_str(&args))
                        .transpose()
                        .map_err(|error| sqlx::Error::Decode(Box::new(error)))?;
                    Ok::<_, sqlx::Error>(RequestedCall {
                        id,
                        name,
                        arguments,
                    })
                })
                .collect::<Result<_, _>>()?;
            let results = self.tool_results(id, step_no).await?;
            exchanges.push(ToolExchange { calls, results });
        }
        Ok(Some(Continuation {
            trigger,
            batch,
            proactive,
            exchanges,
            attempts: attempts as usize,
        }))
    }

    pub(crate) async fn count_continuation_attempt(&self, id: i64) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE turn_continuations SET attempts = attempts + 1 WHERE turn_id = ?")
            .bind(id)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    pub(crate) async fn abandon_continuation(&self, id: i64) -> Result<(), sqlx::Error> {
        sqlx::query("DELETE FROM turn_continuations WHERE turn_id = ?")
            .bind(id)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    pub(crate) async fn tool_results(
        &self,
        turn_id: i64,
        step_no: i64,
    ) -> Result<Vec<Value>, sqlx::Error> {
        let rows: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT t.status, COALESCE(t.result_data, a.result_data)
             FROM tool_calls t LEFT JOIN actions a USING(event_seq, step_no, ordinal)
             WHERE t.event_seq = ? AND t.step_no = ? ORDER BY t.ordinal",
        )
        .bind(turn_id)
        .bind(step_no)
        .fetch_all(&self.0)
        .await?;
        rows.into_iter()
            .map(|(status, data)| {
                let data = data
                    .map(|data| serde_json::from_str::<Value>(&data))
                    .transpose()
                    .map_err(|error| sqlx::Error::Decode(Box::new(error)))?;
                Ok(serde_json::json!({"status":status,"data":data}))
            })
            .collect()
    }

    pub async fn recover_actions(&self) -> Result<(), sqlx::Error> {
        let mut txn = self.0.begin().await?;
        sqlx::query("UPDATE actions SET status = 'unknown' WHERE status = 'in_flight'")
            .execute(&mut *txn)
            .await?;
        Self::sync_action_results(&mut txn).await?;
        txn.commit().await
    }

    pub(crate) async fn claim_action(
        &self,
    ) -> Result<Option<(i64, i64, i64, Action)>, sqlx::Error> {
        let pending: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM actions WHERE status = 'pending')")
                .fetch_one(&self.0)
                .await?;
        if !pending {
            return Ok(None);
        }
        let mut txn = self.0.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query(
            "UPDATE actions AS a SET status = 'superseded'
            WHERE a.status = 'pending'
              AND (json_extract(a.payload, '$.effect') IS NULL OR json_extract(a.payload, '$.effect') = 'write')
              AND EXISTS (
                SELECT 1 FROM turn_events te JOIN events original ON original.seq = te.event_seq
                JOIN events newer ON newer.client_id = original.client_id AND newer.account = original.account
                  AND json_extract(newer.payload, '$.conversation') = json_extract(original.payload, '$.conversation')
                WHERE te.turn_id = a.event_seq
                  AND newer.seq > (SELECT max(event_seq) FROM turn_events WHERE turn_id = te.turn_id)
                  AND (
                    (json_extract(newer.payload, '$.relates_to') = original.external_id
                      AND json_extract(newer.payload, '$.kind') IN ('message.edit','message.retract','interaction.cancel'))
                    OR (json_extract(newer.payload, '$.actor') = json_extract(original.payload, '$.actor')
                      AND json_extract(newer.payload, '$.kind') = 'message'
                      AND json_extract(newer.payload, '$.hint') IN ('wake','interactive')
                      AND trim(json_extract(newer.payload, '$.content.text')) IN ('算了','不用了','先别发','cancel','never mind'))
                  )
              )",
        ).execute(&mut *txn).await?;
        sqlx::query(
            "UPDATE actions AS a SET status = 'skipped_predecessor'
            WHERE a.status = 'pending' AND json_extract(a.payload, '$.tool') IS NULL AND EXISTS (
                SELECT 1 FROM actions p WHERE p.event_seq = a.event_seq AND p.step_no = a.step_no
                    AND p.ordinal < a.ordinal AND json_extract(p.payload, '$.tool') IS NULL
                    AND p.status IN ('rejected', 'unknown', 'skipped_predecessor'))",
        )
        .execute(&mut *txn)
        .await?;
        Self::sync_action_results(&mut txn).await?;
        let row: Option<(i64, i64, i64, String)> = sqlx::query_as(
            "UPDATE actions SET status = 'in_flight' WHERE action_id = (
                SELECT a.action_id FROM actions a
                WHERE a.status = 'pending' AND NOT EXISTS (
                    SELECT 1 FROM actions p WHERE p.event_seq = a.event_seq AND p.step_no = a.step_no
                      AND p.ordinal < a.ordinal AND p.status IN ('pending', 'in_flight'))
                ORDER BY a.action_id LIMIT 1
            ) RETURNING event_seq, step_no, ordinal, json_set(payload, '$.action_id', action_id)")
            .fetch_optional(&mut *txn).await?;
        let parsed = row
            .map(|(turn_id, step, ordinal, payload)| {
                serde_json::from_str(&payload)
                    .map(|action| (turn_id, step, ordinal, action))
                    .map_err(|error| sqlx::Error::Decode(Box::new(error)))
            })
            .transpose()?;
        txn.commit().await?;
        Ok(parsed)
    }

    pub(crate) async fn record_action(
        &self,
        id: i64,
        status: &ActionStatus,
    ) -> Result<(), sqlx::Error> {
        let mut txn = self.0.begin().await?;
        sqlx::query("UPDATE actions SET status = ?, result_data = ? WHERE action_id = ? AND status = 'in_flight'")
            .bind(status.as_str())
            .bind(status.data().map(Value::to_string))
            .bind(id)
            .execute(&mut *txn)
            .await?;
        Self::sync_action_results(&mut txn).await?;
        txn.commit().await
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
