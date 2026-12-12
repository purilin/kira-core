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
    Option<String>,
);
type TurnDetailRow = (
    String,
    Option<i64>,
    Option<i64>,
    i64,
    String,
    String,
    String,
    Option<String>,
);
type ActionRow = (i64, i64, i64, String, Option<i64>, Option<String>);

impl Inbox {
    pub async fn runtime_status(
        &self,
        day: &str,
        config: &crate::config::Config,
    ) -> Result<Value, sqlx::Error> {
        let (total, proactive, observations, memory, images, searches):(u32,u32,u32,u32,u32,u32)=sqlx::query_as(
            "SELECT coalesce(c.total,0),coalesce(c.proactive,0),coalesce(c.observations,0),coalesce(m.count,0),
             (SELECT count(*) FROM image_generation_usage WHERE utc_day=?1),
             (SELECT count(*) FROM web_search_usage WHERE utc_day=?1)
             FROM (SELECT ?1 AS utc_day) d LEFT JOIN cloud_usage c USING(utc_day) LEFT JOIN memory_semantic_usage m USING(utc_day)")
            .bind(day).fetch_one(&self.0).await?;
        let latest: Option<(String, i64)> =
            sqlx::query_as("SELECT result,ended_ms FROM turn_attempts ORDER BY rowid DESC LIMIT 1")
                .fetch_optional(&self.0)
                .await?;
        let meter = |used: u32, limit: u32| json!({"used":used,"limit":limit,"remaining":limit.saturating_sub(used)});
        Ok(
            json!({"utc_day":day,"total":meter(total,config.budget.total_cloud_calls_per_day),
            "proactive":meter(proactive,config.budget.proactive_cloud_calls_per_day),
            "group_observation":meter(observations,config.attention.group_observation_calls_per_day),
            "memory":meter(memory,config.memory.semantic_calls_per_day),
            "drawing":meter(images,config.image_generation.daily_limit),"drawing_enabled":config.image_generation.available() && config.workspace.enabled,
            "drawing_provider":config.image_generation.provider,"web_search":meter(searches,20),"search_enabled":config.tools.web_search_enabled,
            "latest_chat_attempt":latest.map(|(result,at)|json!({"result":result,"at_ms":at})),"current_chat_provider":config.model.provider,"provider_balance":"unknown",
            "usage":"本次快照只反映 Core 本地配额，群巡检计入主动，主动及记忆计入总量。功能开关不保证凭据、权限或服务可用。"}),
        )
    }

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
        let usage: Option<(i64, i64, i64)> = sqlx::query_as(
            "SELECT total, proactive, observations FROM cloud_usage WHERE utc_day = ?",
        )
        .bind(utc_day)
        .fetch_optional(&self.0)
        .await?;
        let (total, proactive, observations) = usage.unwrap_or_default();
        let semantic: Option<i64> =
            sqlx::query_scalar("SELECT count FROM memory_semantic_usage WHERE utc_day=?")
                .bind(utc_day)
                .fetch_optional(&self.0)
                .await?;
        Ok(json!({
            "unread_count": count, "oldest_pending_received_ms": oldest_ms,
            "queued_actions": queued, "in_flight_actions": in_flight,
            "budget": {"utc_day": utc_day, "used": total, "proactive_used": proactive, "observation_used":observations, "memory_used":semantic.unwrap_or_default()}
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
        self.admin_find_turns(before, limit, None, None, [None; 3], [None; 2])
            .await
    }

    pub async fn admin_find_turns(
        &self,
        before: Option<i64>,
        limit: u32,
        platform: Option<&str>,
        conversation: Option<&str>,
        scope: [Option<&str>; 3],
        time: [Option<i64>; 2],
    ) -> Result<Value, sqlx::Error> {
        let limit = limit.clamp(1, 100) as usize;
        let rows: Vec<TurnSummaryRow> = sqlx::query_as(
            "SELECT t.event_seq,e.received_ms,t.outcome,t.input_tokens,t.output_tokens,
                    coalesce(c.label,e.client_id),e.account,coalesce(json_extract(e.payload,'$.conversation'),''),
                    e.payload ->> '$.conversation_title'
             FROM turns t JOIN events e ON e.seq=t.event_seq LEFT JOIN clients c ON c.id=e.client_id
             WHERE (?1 IS NULL OR t.event_seq < ?1)
               AND (?3 IS NULL OR instr(lower(coalesce(c.label,e.client_id)),lower(?3))>0
                    OR e.client_id=?3)
               AND (?4 IS NULL OR instr(lower(json_extract(e.payload,'$.conversation')),lower(?4))>0)
               AND (?5 IS NULL OR e.client_id=?5) AND (?6 IS NULL OR e.account=?6)
               AND (?7 IS NULL OR e.payload ->> '$.conversation'=?7)
               AND (?8 IS NULL OR e.received_ms>=?8) AND (?9 IS NULL OR e.received_ms<?9)
             ORDER BY t.event_seq DESC LIMIT ?2",
        )
        .bind(before)
        .bind((limit + 1) as i64)
        .bind(platform)
        .bind(conversation)
        .bind(scope[0]).bind(scope[1]).bind(scope[2]).bind(time[0]).bind(time[1])
        .fetch_all(&self.0)
        .await?;
        let more = rows.len() > limit;
        let next = more.then(|| rows[limit - 1].0);
        let items: Vec<_> = rows
            .into_iter()
            .take(limit)
            .map(
                |(
                    id,
                    received_ms,
                    outcome,
                    input,
                    output,
                    platform,
                    account,
                    conversation,
                    title,
                )| {
                    json!({"id": id, "trigger_received_ms": received_ms, "outcome": outcome,
                "input_tokens": input, "output_tokens": output, "platform":platform,
                "account":account,"conversation":conversation,"title":title})
                },
            )
            .collect();
        Ok(json!({"items": items, "next_cursor": next}))
    }

    pub async fn admin_turn(&self, event_seq: i64) -> Result<Option<Value>, sqlx::Error> {
        let row: Option<TurnDetailRow> = sqlx::query_as(
            "SELECT t.outcome,t.input_tokens,t.output_tokens,e.received_ms,
                    coalesce(c.label,e.client_id),e.account,coalesce(json_extract(e.payload,'$.conversation'),''), e.payload ->> '$.conversation_title'
             FROM turns t JOIN events e ON e.seq=t.event_seq LEFT JOIN clients c ON c.id=e.client_id
             WHERE t.event_seq=?",
        )
        .bind(event_seq)
        .fetch_optional(&self.0)
        .await?;
        let Some((outcome, input, output, received_ms, platform, account, conversation, title)) =
            row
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
        let attempts: Vec<(i64, i64, i64, String)> = sqlx::query_as(
            "SELECT attempt,step_no,ended_ms,result FROM turn_attempts WHERE turn_id=? ORDER BY attempt",
        ).bind(event_seq).fetch_all(&self.0).await?;
        let attempts: Vec<_> = attempts.into_iter().map(|(attempt, step, ended_ms, result)| {
            json!({"attempt":attempt,"step":step,"ended_ms":ended_ms,"result":result})
        }).collect();
        Ok(Some(json!({
            "id": event_seq, "trigger_received_ms": received_ms, "outcome": outcome,
            "input_tokens": input, "output_tokens": output, "event_seqs": events,
            "platform":platform,"account":account,"conversation":conversation,"title":title,
            "action_ids": actions, "tools": tools, "model_attempts": attempts,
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

impl Inbox {
    pub async fn admin_activity(
        &self,
        since: i64,
        until: i64,
        bucket: i64,
        scope: [Option<&str>; 3],
        selected: Option<i64>,
    ) -> Result<Value, sqlx::Error> {
        let rows: Vec<(i64, String, String, String, String, i64, i64)> = sqlx::query_as(
            "WITH activity AS (
                SELECT (e.received_ms - ?1) / ?3 AS slot, e.client_id, e.account,
                    e.payload ->> '$.conversation' AS room,
                    e.payload ->> '$.conversation_title' AS title, 1 AS incoming
                FROM events e WHERE e.received_ms >= ?1 AND e.received_ms < ?2
                    AND e.payload ->> '$.kind' = 'message'
                UNION ALL
                SELECT (a.completed_ms - ?1) / ?3, coalesce(a.payload ->> '$.client_id', e.client_id),
                    coalesce(a.payload ->> '$.account',e.account),
                    coalesce(a.payload ->> '$.conversation', e.payload ->> '$.conversation'),
                    e.payload ->> '$.conversation_title', 0
                FROM actions a JOIN events e ON e.seq = a.event_seq
                WHERE a.completed_ms >= ?1 AND a.completed_ms < ?2
                    AND a.status = 'succeeded' AND a.payload ->> '$.tool' IS NULL
            ), scoped AS (
                SELECT * FROM activity WHERE room IS NOT NULL
                    AND (?4 IS NULL OR client_id = ?4)
                    AND (?5 IS NULL OR account = ?5)
                    AND (?6 IS NULL OR room = ?6)
            ), rooms AS (
                SELECT -1 AS slot, s.client_id, s.account, s.room,
                    coalesce(max(nullif(s.title,'')), s.room) AS title,
                    sum(incoming) AS received, sum(1-incoming) AS sent
                FROM scoped s WHERE ?7 IS NULL OR s.slot = ?7
                GROUP BY s.client_id, s.account, s.room
                ORDER BY count(*) DESC, s.client_id, s.account, s.room LIMIT 30
            )
            SELECT slot, '', '', '', '', sum(incoming), sum(1-incoming) FROM scoped GROUP BY slot
            UNION ALL
            SELECT -1, rooms.client_id, account, room,
                coalesce(clients.label, rooms.client_id) || char(31) || title, received, sent
            FROM rooms LEFT JOIN clients ON clients.id = rooms.client_id"
        ).bind(since).bind(until).bind(bucket).bind(scope[0]).bind(scope[1]).bind(scope[2]).bind(selected)
            .fetch_all(&self.0).await?;
        let mut points: Vec<_> = (0..(until - since) / bucket)
            .map(|i| {
                json!({
                    "start_ms":since + i*bucket, "received":0, "sent":0
                })
            })
            .collect();
        let mut conversations = Vec::new();
        for (slot, client, account, room, display, received, sent) in rows {
            if slot == -1 {
                let (platform, title) = display.split_once('\u{1f}').unwrap_or((&client, &room));
                conversations.push(
                    json!({"client_id":client,"platform":platform,"account":account,
                    "conversation":room,"title":title,"received":received,"sent":sent}),
                );
            } else if let Some(point) = points.get_mut(slot as usize) {
                point["received"] = json!(received);
                point["sent"] = json!(sent);
            }
        }
        Ok(
            json!({"points":points,"conversations":conversations,"bucket_ms":bucket,"since":since,"until":until}),
        )
    }
}

impl Inbox {
    pub async fn admin_log_contexts(
        &self,
        links: &Value,
    ) -> Result<Vec<(i64, i64, String, String, String, String, Option<String>)>, sqlx::Error> {
        sqlx::query_as(
            "SELECT CAST(l.key AS INTEGER), e.seq, e.client_id, coalesce(c.label,e.client_id),
                    e.account, e.payload ->> '$.conversation', e.payload ->> '$.conversation_title'
             FROM json_each(?1) l
             LEFT JOIN actions a ON a.action_id=l.value ->> '$.action_id'
             JOIN events e ON e.seq=coalesce(l.value ->> '$.turn_id',l.value ->> '$.event_seq',a.event_seq)
             LEFT JOIN clients c ON c.id=e.client_id WHERE json_type(e.payload,'$.conversation')='text'"
        ).bind(links.to_string()).fetch_all(&self.0).await
    }
}
