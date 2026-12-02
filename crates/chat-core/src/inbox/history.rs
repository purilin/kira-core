use super::{Inbox, PendingEvent};
use crate::context::HistoryItem;
use serde_json::Value;

impl Inbox {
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
}
