use super::{Inbox, PendingEvent};
use crate::{
    config::{Attention, LegacyDelivery},
    event::Delivery,
};

const MAX_BATCH: usize = 32;

impl Inbox {
    /// Only a contiguous prefix can join a running conversation. Once a tool has
    /// run, keep its results with the actors and authority that requested it.
    pub(super) async fn new_chat(
        conn: &mut sqlx::SqliteConnection,
        trigger: &PendingEvent,
        batch: &[PendingEvent],
        has_exchanges: bool,
        snapshot_seq: i64,
        limit: usize,
    ) -> Result<Vec<PendingEvent>, sqlx::Error> {
        if !(trigger.event.is_conversational_event()
            || (trigger.event.kind == "attachment" && trigger.event.content["parts"].is_array()))
            || (matches!(
                trigger.event.conversation_options.delivery,
                Some(Delivery::Immediate)
            ) && (!has_exchanges || trigger.event.kind == "interaction"))
            || batch.len() >= MAX_BATCH
        {
            return Ok(Vec::new());
        }
        let last = batch.last().map_or(trigger.seq, |e| e.seq);
        let rows: Vec<(i64, String, String, i64)> = sqlx::query_as(
            "SELECT e.seq, e.client_id, e.projected_payload, e.received_ms
             FROM events_model_projection e JOIN pending_events p ON e.seq=p.seq
             WHERE e.client_id=?1 AND e.account=?2 AND json_extract(e.payload,'$.conversation')=?3
               AND e.seq > ?4 AND e.payload ->> '$.delivery' IS NOT 'immediate' AND e.payload ->> '$.kind' IN ('message','interaction')
               AND EXISTS (SELECT 1 FROM events newer JOIN pending_events n ON newer.seq=n.seq
                   WHERE newer.client_id=?1 AND newer.account=?2 AND json_extract(newer.payload,'$.conversation')=?3
                     AND newer.seq > ?6 AND newer.payload ->> '$.delivery' IS NOT 'immediate' AND newer.payload ->> '$.kind' IN ('message','interaction'))
             ORDER BY e.seq LIMIT ?5",
        )
        .bind(&trigger.client_id)
        .bind(&trigger.event.account)
        .bind(&trigger.event.conversation)
        .bind(last)
        .bind(limit.min(MAX_BATCH - batch.len()) as i64)
        .bind(snapshot_seq)
        .fetch_all(conn)
        .await?;
        let mut additions = Vec::new();
        for (seq, client, payload, received) in rows {
            let entry = Self::decode_pending(seq, client, &payload, received)?;
            let kind = entry.event.conversation_options.conversation_kind;
            let same_authority = |old: &PendingEvent| {
                old.event.actor == entry.event.actor
                    && old.event.conversation_options.conversation_kind == kind
                    && authority(&old.event) == authority(&entry.event)
            };
            let fresh_group = !has_exchanges && kind == Some(crate::event::ConversationKind::Group);
            if kind != trigger.event.conversation_options.conversation_kind
                || (!fresh_group && !batch.iter().any(same_authority))
            {
                break;
            }
            additions.push(entry);
        }
        Ok(additions)
    }

    pub(crate) async fn has_new_chat(
        &self,
        trigger: &PendingEvent,
        batch: &[PendingEvent],
    ) -> Result<bool, sqlx::Error> {
        let mut conn = self.0.acquire().await?;
        Ok(!Self::new_chat(
            &mut conn,
            trigger,
            batch,
            true,
            batch.last().map_or(trigger.seq, |e| e.seq),
            1,
        )
        .await?
        .is_empty())
    }

    pub(crate) async fn next_for_turn(
        &self,
        proactive_due: bool,
        options: &Attention,
    ) -> Result<Option<(PendingEvent, Vec<PendingEvent>, bool, bool, i64)>, sqlx::Error> {
        let mut txn = if options.group_sleep_minutes > 0 {
            let mut txn = self.0.begin_with("BEGIN IMMEDIATE").await?;
            Self::drop_sleeping_backlog(&mut txn).await?;
            txn
        } else {
            self.0.begin().await?
        };
        let row: Option<(i64, String, String, i64, bool, bool, bool)> = sqlx::query_as(
            "WITH messages AS (
                SELECT e.*, json_extract(payload, '$.conversation') AS room,
                    CASE WHEN json_extract(payload, '$.kind') IN ('message','interaction')
                         AND json_extract(payload, '$.conversation_kind') = 'direct'
                         AND COALESCE(json_extract(payload, '$.hint'), 'background') = 'background' THEN 'interactive'
                         ELSE json_extract(payload, '$.hint') END AS hint,
                    COALESCE(json_extract(payload, '$.delivery'),
                        CASE WHEN json_extract(payload, '$.kind') IN ('message','interaction') AND (?1 OR
                            (json_extract(payload, '$.conversation_kind') = 'direct' AND COALESCE(json_extract(payload, '$.hint'), 'background') = 'background')
                            OR COALESCE(a.focus_until_ms,0)>unixepoch('subsec')*1000
                            OR (json_extract(payload,'$.conversation_kind')='group' AND COALESCE(json_extract(payload,'$.hint'),'background')='background'))
                            THEN 'conversational' ELSE 'immediate' END) = 'conversational' AS batchable,
                    COALESCE(a.focus_until_ms,0)>unixepoch('subsec')*1000 AS attention_focus
                FROM pending_events p JOIN events e ON p.seq = e.seq
                LEFT JOIN conversation_attention a ON a.client_id=e.client_id AND a.account=e.account
                    AND a.conversation=e.payload ->> '$.conversation'
                WHERE (e.payload ->> '$.kind' NOT IN ('message','interaction')
                       OR e.payload ->> '$.delivery' = 'immediate')
                   OR NOT EXISTS (
                    SELECT 1 FROM turn_continuations active JOIN events origin ON origin.seq=active.turn_id
                    WHERE origin.client_id=e.client_id AND origin.account=e.account
                      AND origin.payload ->> '$.conversation'=e.payload ->> '$.conversation'
                      AND (origin.payload ->> '$.kind' = 'message'
                        OR (origin.payload ->> '$.kind' = 'interaction' AND origin.payload ->> '$.delivery' IS NOT 'immediate')
                        OR (origin.payload ->> '$.kind'='attachment' AND json_type(origin.payload,'$.content.parts')='array')))
             ), candidates AS (
                SELECT m.*,
                    (m.attention_focus AND m.hint='background' OR EXISTS(SELECT 1 FROM focus f WHERE f.client_id = m.client_id
                        AND f.account = m.account AND f.conversation = m.room
                        AND f.expires_at > unixepoch() AND m.seq > f.after_seq)) AS focused,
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
        if options.group_sleep_minutes > 0
            && trigger.event.conversation_options.conversation_kind
                == Some(crate::event::ConversationKind::Group)
            && (trigger.event.hint != crate::event::Hint::Background || watched)
        {
            Self::wake_group(&mut txn, &trigger).await?;
        }
        let mut batch = if batchable && trigger.event.is_conversational_event() {
            let rows: Vec<(i64, String, String, i64)> = sqlx::query_as(
                "SELECT e.seq, e.client_id,
                     (SELECT projected_payload FROM events_model_projection WHERE seq = e.seq), e.received_ms
                 FROM pending_events p JOIN events e ON p.seq = e.seq
                 WHERE e.client_id = ?1 AND e.account = ?2 AND json_extract(e.payload, '$.conversation') = ?3
                   AND (e.seq = ?4 OR (e.payload ->> '$.delivery' IS NOT 'immediate' AND (json_extract(e.payload, '$.hint') = 'background'
                     OR COALESCE(json_extract(e.payload, '$.delivery'),
                         CASE WHEN json_extract(e.payload, '$.kind') IN ('message','interaction') AND (?5 OR (json_extract(e.payload, '$.conversation_kind')='direct' AND COALESCE(json_extract(e.payload, '$.hint'), 'background')='background'))
                              THEN 'conversational' ELSE 'immediate' END) = 'conversational')))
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
        let snapshot_seq = sqlx::query_scalar("SELECT max(seq) FROM events")
            .fetch_one(&mut *txn)
            .await?;
        txn.commit().await?;
        Ok(Some((trigger, batch, focused, watched, snapshot_seq)))
    }
}

impl Inbox {
    pub async fn has_interactive_work(&self) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM turn_continuations UNION ALL
            SELECT 1 FROM pending_events p JOIN events e ON e.seq=p.seq
            WHERE e.payload ->> '$.hint' IN ('interactive','wake')
                OR (e.payload ->> '$.kind' IN ('message','interaction') AND e.payload ->> '$.conversation_kind'='direct'))")
            .fetch_one(&self.0).await
    }
}

fn authority(event: &crate::event::Event) -> Option<(crate::permissions::Role, &str)> {
    event
        .conversation_options
        .authz
        .as_ref()
        .map(|auth| (auth.role, auth.revision.as_str()))
}
