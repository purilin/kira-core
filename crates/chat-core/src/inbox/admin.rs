//! Metadata-only queries shared by the CLI and the management application.
use super::Inbox;
use serde_json::{Value, json};

type TurnSummaryRow = (
    i64,
    i64,
    String,
    Option<i64>,
    Option<i64>,
    String,
    String,
    String,
);
type TurnDetailRow = (
    String,
    Option<i64>,
    Option<i64>,
    i64,
    String,
    String,
    String,
);
type ActionRow = (i64, i64, i64, String, Option<i64>, Option<String>);

impl Inbox {
    pub async fn admin_status(&self, utc_day: &str) -> Result<Value, sqlx::Error> {
        let (count, oldest_ms, queued, in_flight): (i64, Option<i64>, i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM pending_events),
                    (SELECT min(e.received_ms) FROM pending_events p JOIN events e ON e.seq = p.seq
                     WHERE e.received_ms > 0),
                    (SELECT count(*) FROM actions WHERE status = 'pending'),
                    (SELECT count(*) FROM actions WHERE status = 'in_flight')",
        )
        .fetch_one(&self.0)
        .await?;
        let usage: Option<(i64, i64)> =
            sqlx::query_as("SELECT total, proactive FROM cloud_usage WHERE utc_day = ?")
                .bind(utc_day)
                .fetch_optional(&self.0)
                .await?;
        let (total, proactive) = usage.unwrap_or_default();
        let semantic: Option<i64> =
            sqlx::query_scalar("SELECT count FROM memory_semantic_usage WHERE utc_day=?")
                .bind(utc_day)
                .fetch_optional(&self.0)
                .await?;
        Ok(json!({
            "unread_count": count, "oldest_pending_received_ms": oldest_ms,
            "queued_actions": queued, "in_flight_actions": in_flight,
            "budget": {"utc_day": utc_day, "used": total, "proactive_used": proactive, "memory_used":semantic.unwrap_or_default()}
        }))
    }

    pub async fn admin_event(&self, seq: i64) -> Result<Option<Value>, sqlx::Error> {
        let row: Option<(i64, Option<i64>, bool)> = sqlx::query_as(
            "SELECT e.received_ms, te.turn_id, EXISTS(SELECT 1 FROM pending_events p WHERE p.seq=e.seq)
             FROM events e LEFT JOIN turn_events te ON te.event_seq=e.seq WHERE e.seq=?",
        ).bind(seq).fetch_optional(&self.0).await?;
        Ok(row.map(|(received_ms, turn_id, pending)| json!({
            "seq":seq,"received_ms":received_ms,"turn_id":turn_id,"pending":pending,
            "state": if turn_id.is_some() { "selected" } else if pending { "waiting" } else { "recorded" }
        })))
    }

    pub async fn admin_turns(&self, before: Option<i64>, limit: u32) -> Result<Value, sqlx::Error> {
        self.admin_find_turns(before, limit, None, None).await
    }

    pub async fn admin_find_turns(
        &self,
        before: Option<i64>,
        limit: u32,
        platform: Option<&str>,
        conversation: Option<&str>,
    ) -> Result<Value, sqlx::Error> {
        let limit = limit.clamp(1, 100) as usize;
        let rows: Vec<TurnSummaryRow> = sqlx::query_as(
            "SELECT t.event_seq,e.received_ms,t.outcome,t.input_tokens,t.output_tokens,
                    coalesce(c.label,e.client_id),e.account,coalesce(json_extract(e.payload,'$.conversation'),'')
             FROM turns t JOIN events e ON e.seq=t.event_seq LEFT JOIN clients c ON c.id=e.client_id
             WHERE (?1 IS NULL OR t.event_seq < ?1)
               AND (?3 IS NULL OR instr(lower(coalesce(c.label,e.client_id)),lower(?3))>0
                    OR e.client_id=?3)
               AND (?4 IS NULL OR instr(lower(json_extract(e.payload,'$.conversation')),lower(?4))>0)
             ORDER BY t.event_seq DESC LIMIT ?2",
        )
        .bind(before)
        .bind((limit + 1) as i64)
        .bind(platform)
        .bind(conversation)
        .fetch_all(&self.0)
        .await?;
        let more = rows.len() > limit;
        let next = more.then(|| rows[limit - 1].0);
        let items: Vec<_> = rows
            .into_iter()
            .take(limit)
            .map(
                |(id, received_ms, outcome, input, output, platform, account, conversation)| {
                    json!({"id": id, "trigger_received_ms": received_ms, "outcome": outcome,
                "input_tokens": input, "output_tokens": output, "platform":platform,
                "account":account,"conversation":conversation})
                },
            )
            .collect();
        Ok(json!({"items": items, "next_cursor": next}))
    }

    pub async fn admin_turn(&self, event_seq: i64) -> Result<Option<Value>, sqlx::Error> {
        let row: Option<TurnDetailRow> = sqlx::query_as(
            "SELECT t.outcome,t.input_tokens,t.output_tokens,e.received_ms,
                    coalesce(c.label,e.client_id),e.account,coalesce(json_extract(e.payload,'$.conversation'),'')
             FROM turns t JOIN events e ON e.seq=t.event_seq LEFT JOIN clients c ON c.id=e.client_id
             WHERE t.event_seq=?",
        )
        .bind(event_seq)
        .fetch_optional(&self.0)
        .await?;
        let Some((outcome, input, output, received_ms, platform, account, conversation)) = row
        else {
            return Ok(None);
        };
        let events: Vec<i64> = sqlx::query_scalar(
            "SELECT event_seq FROM turn_events WHERE turn_id=? ORDER BY event_seq",
        )
        .bind(event_seq)
        .fetch_all(&self.0)
        .await?;
        let actions: Vec<i64> = sqlx::query_scalar(
            "SELECT action_id FROM actions WHERE event_seq=? ORDER BY step_no,ordinal",
        )
        .bind(event_seq)
        .fetch_all(&self.0)
        .await?;
        let tools: Vec<(i64, i64, String, String)> = sqlx::query_as(
            "SELECT step_no,ordinal,name,status FROM tool_calls WHERE event_seq=? ORDER BY step_no,ordinal",
        ).bind(event_seq).fetch_all(&self.0).await?;
        let tools: Vec<_> = tools.into_iter().map(|(step, ordinal, name, status)| {
            json!({"step":step,"ordinal":ordinal,"name":name,"status":status})
        }).collect();
        Ok(Some(json!({
            "id": event_seq, "trigger_received_ms": received_ms, "outcome": outcome,
            "input_tokens": input, "output_tokens": output, "event_seqs": events,
            "platform":platform,"account":account,"conversation":conversation,
            "action_ids": actions, "tools": tools,
        })))
    }

    pub async fn admin_action(&self, id: i64) -> Result<Option<Value>, sqlx::Error> {
        let row: Option<ActionRow> = sqlx::query_as(
            "SELECT event_seq,step_no,ordinal,status,completed_ms,
                    json_extract(payload,'$.tool') FROM actions WHERE action_id=?",
        )
        .bind(id)
        .fetch_optional(&self.0)
        .await?;
        Ok(row.map(|(turn_id, step, ordinal, status, completed_ms, tool)| json!({
            "id": id, "turn_id": turn_id, "step": step, "ordinal": ordinal, "status": status,
            "completed_ms": completed_ms, "tool": tool.as_deref().unwrap_or("message.send"),
        })))
    }
}

impl Inbox {
    pub async fn admin_changes(
        &self,
        after: i64,
    ) -> Result<(Option<i64>, Vec<Value>), sqlx::Error> {
        let mut txn = self.0.begin().await?;
        let (oldest, latest): (Option<i64>, Option<i64>) =
            sqlx::query_as("SELECT min(id),max(id) FROM admin_events")
                .fetch_one(&mut *txn)
                .await?;
        if oldest.is_some_and(|id| after != 0 && after < id - 1) || after > latest.unwrap_or(0) {
            return Ok((Some(latest.unwrap_or(0)), Vec::new()));
        }
        type ChangeRow = (i64, String, Option<i64>, String, i64);
        let rows: Vec<ChangeRow> = sqlx::query_as(
            "SELECT id,kind,object_id,state,recorded_ms FROM admin_events
             WHERE id > ? ORDER BY id LIMIT 100",
        )
        .bind(after)
        .fetch_all(&mut *txn)
        .await?;
        txn.commit().await?;
        Ok((None, rows.into_iter().map(|(id, kind, object_id, state, recorded_ms)| {
            json!({"id":id,"type":kind,"object_id":object_id,"state":state,"recorded_ms":recorded_ms})
        }).collect()))
    }

    pub async fn admin_record_mutation(
        &self,
        kind: &str,
        object: Option<i64>,
        changed: bool,
    ) -> Result<(), sqlx::Error> {
        sqlx::query("INSERT INTO admin_events(kind,object_id,state) VALUES (?,?,?)")
            .bind(kind)
            .bind(object)
            .bind(if changed { "changed" } else { "unchanged" })
            .execute(&self.0)
            .await?;
        Ok(())
    }
}
