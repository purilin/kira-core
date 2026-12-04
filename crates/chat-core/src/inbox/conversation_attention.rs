use super::{Inbox, PendingEvent};
use crate::catalog::Scope;
use serde_json::{Value, json};
use sqlx::SqliteConnection;

impl Inbox {
    /// Conversation titles are presentation data. Only match scopes already
    /// visible to this turn, or groups the requesting actor has spoken in.
    pub(crate) async fn focus_targets(
        &self,
        origin: &Scope,
        actor: Option<&str>,
        granted: &[Scope],
        query: &str,
    ) -> Result<Vec<Value>, sqlx::Error> {
        let granted =
            serde_json::to_string(granted).map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
        let rows: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
            "WITH visible AS (
                SELECT ?1 AS client_id, ?2 AS account, ?3 AS conversation
                UNION SELECT value ->> '$.client_id', value ->> '$.account',
                    value ->> '$.conversation' FROM json_each(?4)
                UNION SELECT e.client_id, e.account, json_extract(e.payload, '$.conversation')
                FROM events e WHERE e.client_id=?1 AND e.account=?2
                    AND e.payload ->> '$.actor'=?5
                    AND e.payload ->> '$.conversation_kind'='group'
            ), rooms AS (
                SELECT v.*, (SELECT e.payload ->> '$.conversation_title' FROM events e
                    WHERE e.client_id=v.client_id AND e.account=v.account
                      AND json_extract(e.payload, '$.conversation')=v.conversation
                      AND e.payload ->> '$.conversation_title' IS NOT NULL
                    ORDER BY e.seq DESC LIMIT 1) AS title
                FROM visible v
            )
            SELECT client_id,account,conversation,title FROM rooms
            WHERE (?6='' AND client_id=?1 AND account=?2 AND conversation=?3)
                OR (?6!='' AND (conversation=?6 OR instr(lower(title),lower(?6))>0))
            ORDER BY client_id,account,conversation LIMIT 8",
        )
        .bind(&origin.client_id)
        .bind(&origin.account)
        .bind(&origin.conversation)
        .bind(granted)
        .bind(actor)
        .bind(query)
        .fetch_all(&self.0)
        .await?;
        Ok(rows.into_iter().map(|(client_id,account,conversation,title)| {
            json!({"target":Scope{client_id,account,conversation},"title":title})
        }).collect())
    }

    pub(super) async fn set_conversation_focus(
        conn: &mut SqliteConnection,
        target: &Scope,
        now: i64,
        seconds: u32,
    ) -> Result<Value, sqlx::Error> {
        let until = if seconds == 0 {
            0
        } else {
            now + i64::from(seconds) * 1000
        };
        sqlx::query(
            "INSERT INTO conversation_attention(client_id,account,conversation,focus_until_ms)
             VALUES(?1,?2,?3,?4)
             ON CONFLICT(client_id,account,conversation) DO UPDATE SET
                focus_until_ms=?4,
                sleep_until_ms=CASE WHEN ?4>0 THEN 0 ELSE sleep_until_ms END,
                uninterested=CASE WHEN ?4>0 THEN 0 ELSE uninterested END",
        )
        .bind(&target.client_id)
        .bind(&target.account)
        .bind(&target.conversation)
        .bind(until)
        .execute(conn)
        .await?;
        tracing::info!(event = "attention.focus_changed", ?target, until_ms = until);
        Ok(json!({
            "target":target,
            "focused_until_ms":(until > 0).then_some(until),
            "focused_for_seconds":seconds,
        }))
    }

    pub(super) async fn wake_group(
        conn: &mut SqliteConnection,
        trigger: &PendingEvent,
    ) -> Result<(), sqlx::Error> {
        let (client, account, room) = (
            &trigger.client_id,
            &trigger.event.account,
            &trigger.event.conversation,
        );
        let now = jiff::Timestamp::now().as_millisecond();
        let woken = sqlx::query(
            "UPDATE conversation_attention SET sleep_until_ms=0, uninterested=0
             WHERE client_id=?1 AND account=?2 AND conversation=?3 AND sleep_until_ms>?4",
        )
        .bind(client)
        .bind(account)
        .bind(room)
        .bind(now)
        .execute(&mut *conn)
        .await?;
        if woken.rows_affected() != 0 {
            tracing::info!(
                event = "attention.group_woke",
                client,
                account,
                conversation = room
            );
        }
        Ok(())
    }

    pub(super) async fn record_group_attention(
        conn: &mut SqliteConnection,
        group: &PendingEvent,
        uninterested: bool,
        now: i64,
        minutes: u32,
    ) -> Result<(), sqlx::Error> {
        let target = &group.event;
        let (client, account, room) = (&group.client_id, &target.account, &target.conversation);
        if !uninterested {
            sqlx::query(
                "UPDATE conversation_attention SET uninterested=0
                         WHERE client_id=?1 AND account=?2 AND conversation=?3 AND uninterested!=0",
            )
            .bind(client)
            .bind(account)
            .bind(room)
            .execute(conn)
            .await?;
            return Ok(());
        }
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM (SELECT 1 FROM events
             WHERE client_id=?1 AND account=?2 AND payload ->> '$.conversation'=?3
                AND received_ms>?4 AND payload ->> '$.kind'='message'
                AND payload ->> '$.hint'='background'
                AND payload ->> '$.delivery' IS NOT 'immediate' LIMIT 30)",
        )
        .bind(client)
        .bind(account)
        .bind(room)
        .bind(now - 300_000)
        .fetch_one(&mut *conn)
        .await?;
        if count < 30 {
            return Ok(());
        }
        let streak: Option<i64> = sqlx::query_scalar(
            "INSERT INTO conversation_attention(client_id,account,conversation,uninterested,last_uninterested_ms)
             VALUES(?1,?2,?3,1,?4)
             ON CONFLICT(client_id,account,conversation) DO UPDATE SET
                uninterested=CASE WHEN last_uninterested_ms>=?4-1800000 THEN uninterested+1 ELSE 1 END,
                last_uninterested_ms=?4
             WHERE focus_until_ms<=?4 RETURNING uninterested",
        ).bind(client).bind(account).bind(room).bind(now).fetch_optional(&mut *conn).await?;
        if streak.unwrap_or_default() < 3 {
            return Ok(());
        }
        let until = now + i64::from(minutes) * 60_000;
        sqlx::query(
            "UPDATE conversation_attention SET sleep_until_ms=?4, uninterested=0
                     WHERE client_id=?1 AND account=?2 AND conversation=?3",
        )
        .bind(client)
        .bind(account)
        .bind(room)
        .bind(until)
        .execute(&mut *conn)
        .await?;
        Self::drop_sleeping_backlog(conn).await?;
        tracing::info!(
            event = "attention.group_slept",
            client,
            account,
            conversation = room,
            until_ms = until
        );
        Ok(())
    }

    pub(super) async fn sleep_cleanup_needed(
        conn: &mut SqliteConnection,
    ) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar(&format!(
            "SELECT EXISTS(SELECT 1 FROM conversation_attention WHERE sleep_until_ms>0
                AND sleep_until_ms<=unixepoch('subsec')*1000) OR EXISTS({SLEEPING_BACKLOG})"
        ))
        .fetch_one(conn)
        .await
    }

    pub(super) async fn drop_sleeping_backlog(
        conn: &mut SqliteConnection,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(&format!(
            "DELETE FROM pending_events WHERE seq IN ({SLEEPING_BACKLOG})"
        ))
        .execute(&mut *conn)
        .await?;
        sqlx::query(
            "UPDATE conversation_attention SET sleep_until_ms=0
             WHERE sleep_until_ms>0 AND sleep_until_ms<=unixepoch('subsec')*1000",
        )
        .execute(conn)
        .await?;
        Ok(())
    }
}

const SLEEPING_BACKLOG: &str = "SELECT p.seq FROM conversation_attention a
                CROSS JOIN pending_inputs p ON p.client_id=a.client_id AND p.account=a.account AND p.room=a.conversation
                CROSS JOIN events e ON e.seq=p.seq
                WHERE a.sleep_until_ms>0 AND e.received_ms<=a.sleep_until_ms
                    AND p.conversation_kind='group' AND p.kind IN ('message','interaction')
                    AND p.hint='background' AND p.delivery IS NOT 'immediate'
                    AND NOT EXISTS(SELECT 1 FROM watches w
                        WHERE w.client_id=a.client_id AND w.account=a.account
                            AND w.conversation=a.conversation AND w.actor=p.actor
                            AND (w.event_kind IS NULL OR w.event_kind=p.kind)
                            AND p.seq>w.after_seq AND w.expires_at>unixepoch())";
