use super::{Inbox, PendingEvent};
use crate::config::{Attention, LegacyDelivery};

impl Inbox {
    pub(crate) async fn next_for_turn(
        &self,
        proactive_due: bool,
        options: &Attention,
    ) -> Result<Option<(PendingEvent, Vec<PendingEvent>, bool, bool)>, sqlx::Error> {
        let mut txn = self.0.begin().await?;
        let row: Option<(i64, String, String, i64, bool, bool, bool)> = sqlx::query_as(
            "WITH messages AS (
                SELECT e.*, json_extract(payload, '$.conversation') AS room,
                    CASE WHEN json_extract(payload, '$.kind') = 'message'
                         AND json_extract(payload, '$.conversation_kind') = 'direct'
                         AND COALESCE(json_extract(payload, '$.hint'), 'background') = 'background' THEN 'interactive'
                         ELSE json_extract(payload, '$.hint') END AS hint,
                    COALESCE(json_extract(payload, '$.delivery'),
                        CASE WHEN json_extract(payload, '$.kind') = 'message' AND (?1 OR (json_extract(payload, '$.conversation_kind') = 'direct' AND COALESCE(json_extract(payload, '$.hint'), 'background') = 'background'))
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
             SELECT seq, client_id, (SELECT projected_payload FROM events_model_projection WHERE seq = candidates.seq),
                 received_ms, focused, watched, batchable FROM candidates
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
        let Some((seq, client_id, payload, received_ms, focused, watched, batchable)) = row else {
            return Ok(None);
        };
        let trigger = Self::decode_pending(seq, client_id, &payload, received_ms)?;
        let mut batch = if batchable {
            let rows: Vec<(i64, String, String, i64)> = sqlx::query_as(
                "SELECT e.seq, e.client_id,
                     (SELECT projected_payload FROM events_model_projection WHERE seq = e.seq), e.received_ms
                 FROM pending_events p JOIN events e ON p.seq = e.seq
                 WHERE e.client_id = ?1 AND e.account = ?2 AND json_extract(e.payload, '$.conversation') = ?3
                   AND (e.seq = ?4 OR json_extract(e.payload, '$.hint') = 'background'
                     OR COALESCE(json_extract(e.payload, '$.delivery'),
                         CASE WHEN json_extract(e.payload, '$.kind')='message' AND (?5 OR (json_extract(e.payload, '$.conversation_kind')='direct' AND COALESCE(json_extract(e.payload, '$.hint'), 'background')='background'))
                              THEN 'conversational' ELSE 'immediate' END) = 'conversational')
                 ORDER BY e.seq != ?4, abs(e.seq - ?4), e.seq LIMIT 32",
            ).bind(&trigger.client_id).bind(&trigger.event.account).bind(&trigger.event.conversation)
                .bind(seq).bind(options.legacy_message_delivery == LegacyDelivery::Conversational)
                .fetch_all(&mut *txn).await?;
            rows.into_iter()
                .map(|(seq, client, payload, received)| {
                    Self::decode_pending(seq, client, &payload, received)
                })
                .collect::<Result<Vec<_>, _>>()?
        } else {
            vec![Self::decode_pending(
                seq,
                trigger.client_id.clone(),
                &payload,
                received_ms,
            )?]
        };
        batch.sort_unstable_by_key(|entry| entry.seq);
        txn.commit().await?;
        Ok(Some((trigger, batch, focused, watched)))
    }
}

impl Inbox {
    pub async fn has_interactive_work(&self) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM turn_continuations UNION ALL
            SELECT 1 FROM pending_events p JOIN events e ON e.seq=p.seq
            WHERE e.payload ->> '$.hint' IN ('interactive','wake')
                OR (e.payload ->> '$.kind'='message' AND e.payload ->> '$.conversation_kind'='direct'))")
            .fetch_one(&self.0).await
    }
}
