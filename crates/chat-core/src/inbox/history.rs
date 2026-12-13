use super::{Inbox, PendingEvent};
use crate::context::HistoryItem;
use serde_json::Value;

impl Inbox {
    pub(crate) async fn recent_context(
        &self,
        current: &PendingEvent,
        timezone: &str,
        settings: &crate::config::Turn,
        recover: bool,
        attention: &crate::config::Attention,
    ) -> Result<Vec<HistoryItem>, sqlx::Error> {
        let mut rows: Vec<(i64, i64, String)> = sqlx::query_as(
            // Only project the last N participant entries and intervening actions.
            // Synthetic contact events contribute outgoing messages but cannot
            // count towards the N-entry cutoff. Position is processing order.
            "WITH room AS MATERIALIZED (
                SELECT id FROM history_rooms WHERE client_id=?1 AND account=?2 AND room=?3
             ), scoped_events AS MATERIALIZED (
                SELECT te.rowid AS position, te.turn_id,
                    json_set(e.projected_payload, '$.source_seq', e.seq, '$.received_ms', e.received_ms) AS payload,
                    e.seq, e.received_ms
                FROM turn_events te CROSS JOIN events_model_projection e ON te.event_seq = e.seq
                WHERE te.history_room=(SELECT id FROM room) AND te.turn_id<>?4
                  AND te.rowid>=COALESCE((
                    SELECT t.rowid FROM turn_events t
                    WHERE t.history_room=(SELECT id FROM room) AND t.turn_id<>?4
                      AND NOT EXISTS (SELECT 1 FROM contact_claims c WHERE c.event_seq=t.turn_id)
                    ORDER BY t.rowid DESC LIMIT 1 OFFSET (?5-1)
                  ),0)
             ), timeline AS (
                 SELECT position, seq AS anchor, 0 AS outgoing, 0 AS step_no, 0 AS ordinal,
                    CASE WHEN ?6 AND received_ms>=?7 AND seq<?4
                        AND payload ->> '$.conversation_kind'='direct' AND payload ->> '$.actor'=?8
                        AND payload ->> '$.kind' IN ('message','message.edit')
                        AND EXISTS (SELECT 1 FROM turns t WHERE t.event_seq=turn_id AND t.outcome='provider_failed')
                        AND NOT EXISTS (SELECT 1 FROM invalidated_image_sources i WHERE i.seq=scoped_events.seq)
                        AND NOT EXISTS (
                            SELECT 1 FROM events newer JOIN turn_events seen ON seen.event_seq=newer.seq
                            WHERE newer.client_id=?1 AND newer.account=?2
                              AND json_extract(newer.payload,'$.conversation')=?3
                              AND newer.seq>scoped_events.seq AND newer.seq<?4 AND seen.model_seen=1
                        )
                    THEN json_set(payload,'$.recovery_candidate',json('true')) ELSE payload END AS payload
                 FROM scoped_events
                 WHERE NOT EXISTS (SELECT 1 FROM contact_claims c WHERE c.event_seq=scoped_events.turn_id)
                 UNION ALL
                 SELECT s.position, s.anchor, 1, a.step_no, a.ordinal, json_set(a.payload, '$.completed_ms', a.completed_ms, '$.status', a.status, '$.sent', json(a.result_data))
                 FROM (SELECT max(position) AS position, max(seq) AS anchor, turn_id FROM scoped_events GROUP BY turn_id) s
                 CROSS JOIN actions a ON a.event_seq = s.turn_id
                 WHERE a.status IN ('succeeded','pending','in_flight','rejected','unknown') AND json_extract(a.payload, '$.tool') IS NULL
                 UNION ALL
                 SELECT s.position, s.anchor, 2, a.step_no, a.ordinal,
                     json_object('capability',json_extract(a.payload, '$.tool'),'status',a.status,
                         'account',json_extract(a.payload, '$.account'),
                         'conversation',json_extract(a.payload, '$.conversation'),
                         'data', CASE WHEN length(a.result_data) <= 2048 AND (
                            json_extract(a.payload, '$.client_id') LIKE 'plugin:%'
                            OR g.tool IS NOT NULL OR local.tool IS NOT NULL) THEN json(a.result_data) END)
                 FROM (SELECT max(position) AS position, max(seq) AS anchor, turn_id FROM scoped_events GROUP BY turn_id) s
                 CROSS JOIN actions a ON a.event_seq = s.turn_id
                 LEFT JOIN tool_grants g ON g.from_client = ?1 AND g.from_account = ?2 AND g.from_conversation = ?3
                    AND g.to_client = json_extract(a.payload, '$.client_id')
                    AND g.to_account = json_extract(a.payload, '$.account')
                    AND g.to_conversation = json_extract(a.payload, '$.conversation')
                    AND g.tool = json_extract(a.payload, '$.tool')
                 LEFT JOIN same_scope_reads local ON local.client_id = ?1 AND local.account = ?2
                    AND local.tool = json_extract(a.payload,'$.tool')
                    AND json_extract(a.payload,'$.client_id') = ?1 AND json_extract(a.payload,'$.account') = ?2
                    AND json_extract(a.payload,'$.conversation') = ?3
                 WHERE json_extract(a.payload, '$.effect') = 'read'
                    AND a.status NOT IN ('pending','in_flight')
                    AND (json_extract(a.payload, '$.client_id') LIKE 'plugin:%' OR g.tool IS NOT NULL OR local.tool IS NOT NULL)
             )
             SELECT anchor, outgoing, payload FROM timeline ORDER BY position DESC, step_no DESC, ordinal DESC, outgoing DESC LIMIT ?5",
        ).bind(&current.client_id).bind(&current.event.account).bind(&current.event.conversation).bind(current.seq).bind(settings.history_items)
            .bind(recover && current.event.conversation_options.conversation_kind == Some(crate::event::ConversationKind::Direct)
                && !matches!(current.event.conversation_options.delivery, Some(crate::event::Delivery::Immediate))
                && current.event.kind == "message")
            .bind(jiff::Timestamp::now().as_millisecond() - 120_000)
            .bind(&current.event.actor)
            .fetch_all(&self.0).await?;
        // Background entries are history only. Never make their senders
        // principals for this turn, or mark them as handled/model_seen.
        if attention.group_observation_calls_per_day == 0
            && current.event.conversation_options.conversation_kind
                == Some(crate::event::ConversationKind::Group)
            && current.event.is_conversational_event()
            && matches!(
                current.event.hint,
                crate::event::Hint::Wake | crate::event::Hint::Interactive
            )
            && let Some(received) = current.event.conversation_options.received_ms
        {
            let background: Vec<(i64, String)> =
                sqlx::query_as(include_str!("sql/group_wake_context.sql"))
                    .bind(&current.client_id)
                    .bind(&current.event.account)
                    .bind(&current.event.conversation)
                    .bind(current.seq)
                    .bind(settings.history_items)
                    .bind(received)
                    .fetch_all(&self.0)
                    .await?;
            // Preserve the processing order of actual turns, including replies
            // and tool results. Insert only the missing participant entries.
            for (seq, payload) in background {
                let index = rows
                    .iter()
                    .position(|(anchor, _, _)| *anchor < seq)
                    .unwrap_or(rows.len());
                rows.insert(index, (seq, 0, payload));
            }
            rows.truncate(settings.history_items as usize);
        }
        let mut remaining = settings.history_bytes;
        let mut history = Vec::new();
        for (_, outgoing, payload) in rows {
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
                    serde_json::json!({"text": content["text"], "delivery_status":content["status"], "delivered": content["sent"], "message_time":crate::model::time_value((content["status"] == "succeeded").then(|| content["completed_ms"].as_i64()).flatten(), "receipt", timezone)})
                } else {
                    content
                },
            });
        }
        history.reverse();
        Ok(history)
    }
}

/// Search only the caller's conversation. The cursor sorts newest messages first.
#[derive(Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HistoryQuery {
    pub query: Option<String>,
    pub actor: Option<String>,
    pub from_ms: Option<i64>,
    pub to_ms: Option<i64>,
    pub attachments_only: bool,
    pub limit: Option<u32>,
    pub before: Option<String>,
}

impl Inbox {
    pub async fn search_history(
        &self,
        scope: &crate::catalog::Scope,
        filters: &HistoryQuery,
    ) -> Result<Value, sqlx::Error> {
        self.search_history_in_timezone(scope, filters, "system")
            .await
    }

    pub async fn search_history_in_timezone(
        &self,
        scope: &crate::catalog::Scope,
        filters: &HistoryQuery,
        timezone: &str,
    ) -> Result<Value, sqlx::Error> {
        let (before_seq, before_action) = match &filters.before {
            Some(cursor) => cursor
                .split_once(':')
                .and_then(|(seq, action)| {
                    Some((seq.parse::<i64>().ok()?, action.parse::<i64>().ok()?))
                })
                .filter(|(seq, action)| *seq > 0 && *action >= 0)
                .ok_or_else(|| sqlx::Error::Protocol("invalid_history_cursor".into()))?,
            None => (i64::MAX, i64::MAX),
        };
        let limit = filters.limit.unwrap_or(8).clamp(1, 20);
        // Match the expression index exactly. Unary + aligns the two UNION arms'
        // affinities so SQLite can merge ordered results and stop after one page.
        let rows: Vec<(i64, i64, i64, String)> = sqlx::query_as(
            "WITH scoped AS NOT MATERIALIZED (
               SELECT seq, external_id, received_ms, payload FROM events
               WHERE client_id = ?1 AND account = ?2
                 AND json_extract(payload,'$.conversation') = ?3 AND seq<=?4
             ), timeline AS (
               SELECT e.seq, 0 AS action, +e.received_ms AS received_ms, +e.payload AS payload
               FROM scoped e
               WHERE e.payload ->> '$.kind' IN ('message', 'message.edit', 'attachment', 'interaction')
                 AND (e.payload ->> '$.kind' != 'message.edit' OR EXISTS (
                   SELECT 1 FROM scoped original WHERE original.external_id = e.payload ->> '$.relates_to'
                     AND original.seq < e.seq AND original.payload ->> '$.kind' = 'message'
                 ))
                 AND NOT EXISTS (SELECT 1 FROM invalidated_image_sources invalid WHERE invalid.seq = e.seq)
               UNION ALL
               SELECT e.seq, +a.action_id, COALESCE(a.completed_ms, e.received_ms),
                   json_object('actor','assistant','confirmed',a.completed_ms IS NOT NULL,'sent',json(a.result_data),'content',json_object('text',a.payload ->> '$.text'))
               FROM scoped e CROSS JOIN actions a ON e.seq = a.event_seq
               WHERE a.status = 'succeeded' AND a.payload ->> '$.tool' IS NULL
             )
             SELECT seq, action, received_ms, payload FROM timeline
             WHERE (seq, action) < (?4, ?5)
               AND (?6 IS NULL OR payload ->> '$.actor' = ?6)
               AND (?7 IS NULL OR received_ms >= ?7)
               AND (?8 IS NULL OR received_ms <= ?8)
               AND (NOT ?9 OR (json_type(payload,'$.content.parts')='array' AND EXISTS (SELECT 1 FROM json_each(payload, '$.content.parts') part
                    WHERE part.key < 32 AND CASE WHEN part.type = 'object' THEN
                       part.value ->> 'type' IN ('image', 'audio', 'file', 'attachment') OR
                       (part.value ->> 'type' NOT IN ('text','mention')
                        AND json_type(part.value, '$.media_ref') = 'text') END)))
               AND (?10 IS NULL OR instr(COALESCE(payload ->> '$.content.text',''), ?10) > 0
                   OR (json_type(payload,'$.content.parts')='array' AND EXISTS (SELECT 1 FROM json_each(payload, '$.content.parts') part
                    WHERE part.key < 32 AND instr(CASE WHEN part.type = 'object' THEN
                       CASE
                           WHEN part.value ->> 'type' = 'text' THEN CAST(part.value ->> 'text' AS BLOB)
                           WHEN part.value ->> 'type' = 'audio' THEN CASE WHEN part.value ->> '$.transcript.source' IN ('adapter_asr','platform')
                               AND json_type(part.value, '$.transcript.text') = 'text'
                               THEN substr(CAST(part.value ->> '$.transcript.text' AS BLOB), 1, 1400) END
                           WHEN part.value ->> 'type' IN ('file','attachment') THEN CASE WHEN part.value ->> '$.excerpt.source' IN ('adapter','platform')
                               AND json_type(part.value, '$.excerpt.text') = 'text'
                               THEN substr(CAST(part.value ->> '$.excerpt.text' AS BLOB), 1, 1400) END
                       END
                    END, CAST(?10 AS BLOB)) > 0)))
             ORDER BY seq DESC, action DESC LIMIT ?11"
        )
        .bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation)
        .bind(before_seq).bind(before_action)
        .bind(&filters.actor).bind(filters.from_ms).bind(filters.to_ms)
        .bind(filters.attachments_only).bind(&filters.query).bind(limit + 1)
        .fetch_all(&self.0).await?;

        let mut entries = Vec::new();
        let mut cursor = None;
        let mut remaining = 15 * 1024;
        let mut more = false;
        for (seq, action, received_ms, payload) in rows {
            if entries.len() == limit as usize {
                more = true;
                break;
            }
            let payload: Value = serde_json::from_str(&payload)
                .map_err(|error| sqlx::Error::Decode(Box::new(error)))?;
            let content = &payload["content"];
            let mut text_parts = Vec::new();
            let mut attachments = Vec::new();
            if let Some(parts) = content["parts"].as_array() {
                for (index, part) in parts
                    .iter()
                    .take(crate::media::MAX_PARTS_PER_EVENT)
                    .enumerate()
                {
                    if let Some(mut metadata) = crate::media::attachment_metadata(part, seq, index)
                    {
                        if matches!(part["type"].as_str(), Some("audio" | "file" | "attachment")) {
                            metadata["text_available"] =
                                crate::media::derived_text(part).is_some().into();
                        }
                        attachments.push(metadata);
                    }
                    if part["type"] == "text" {
                        text_parts.extend(
                            part["text"]
                                .as_str()
                                .filter(|t| !t.trim().is_empty())
                                .map(std::borrow::Cow::Borrowed),
                        );
                    } else {
                        text_parts.extend(
                            crate::media::descriptive_part(part).map(std::borrow::Cow::Owned),
                        );
                    }
                }
            }
            let text = if text_parts.is_empty() {
                content["text"].as_str().unwrap_or_default().to_owned()
            } else {
                text_parts.join("\n")
            };
            let text_end = text.floor_char_boundary(text.len().min(1024));
            let actor = payload["actor"].as_str().unwrap_or_default();
            let event_id = payload["external_event_id"].as_str().unwrap_or_default();
            let mut entry = serde_json::json!({
                "actor": &actor[..actor.floor_char_boundary(actor.len().min(256))],
                "time_ms": received_ms,
                "delivered": payload["sent"],
                "actor_name":payload["actor_name"],
                "message_time": if action == 0 { crate::model::message_time(payload["sent_at_ms"].as_i64(), Some(received_ms), timezone) } else { crate::model::time_value((payload["confirmed"] == 1).then_some(received_ms), "receipt", timezone) },
                "time_source": if action == 0 { "received" } else if payload["confirmed"] == 1 {"confirmed"} else { "turn_trigger" },
                "id": if action == 0 { format!("event_{seq}") } else { format!("action_{action}") },
                "external_event_id": if action == 0 && event_id.len() <= 256 { Some(event_id) } else { payload["sent"]["message_id"].as_str() },
                "text": &text[..text_end], "text_truncated": text.len() > text_end,
                "attachments": attachments
            });
            // Edits refer to the original message even after subsequent revisions.
            for (field, reference) in [
                ("reply_to", &content["reply_to"]),
                ("edited_from", &payload["relates_to"]),
            ] {
                if (field == "reply_to" || payload["kind"] == "message.edit")
                    && let Some(id) = reference
                        .as_str()
                        .filter(|id| !id.is_empty() && id.len() <= 256)
                {
                    entry[field] = serde_json::json!(id);
                }
            }
            if payload["kind"] == "interaction" {
                entry["kind"] = serde_json::json!("interaction");
                entry["interaction"] = crate::event::interaction_description(content);
            }
            let size = entry.to_string().len() + 1;
            if size > remaining {
                more = true;
                break;
            }
            remaining -= size;
            cursor = Some(format!("{seq}:{action}"));
            entries.push(entry);
        }
        Ok(serde_json::json!({"entries":entries,"next_before":cursor.filter(|_| more)}))
    }
}

impl Inbox {
    pub async fn actor_display_name(
        &self,
        scope: &crate::catalog::Scope,
        actor: &str,
    ) -> Result<Option<String>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT e.payload ->> '$.actor_name' FROM events e
            WHERE e.client_id=?1 AND e.account=?2 AND json_extract(e.payload,'$.conversation')=?3
              AND e.payload ->> '$.actor'=?4 AND e.payload ->> '$.kind'='message'
              AND json_type(e.payload,'$.actor_name')='text'
              AND NOT EXISTS (SELECT 1 FROM invalidated_image_sources i WHERE i.seq=e.seq)
            ORDER BY e.seq DESC LIMIT 1",
        )
        .bind(&scope.client_id)
        .bind(&scope.account)
        .bind(&scope.conversation)
        .bind(actor)
        .fetch_optional(&self.0)
        .await
    }

    pub async fn can_quote(
        &self,
        scope: &crate::catalog::Scope,
        id: &str,
    ) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT EXISTS (
            SELECT 1 FROM events e WHERE e.client_id=?1 AND e.account=?2
                AND json_extract(e.payload,'$.conversation')=?3 AND e.external_id=?4
                AND e.payload ->> '$.kind'='message'
                AND NOT EXISTS (SELECT 1 FROM events r WHERE r.client_id=e.client_id AND r.account=e.account
                    AND json_extract(r.payload,'$.conversation')=?3 AND r.seq > e.seq
                    AND r.payload ->> '$.kind'='message.retract' AND r.payload ->> '$.relates_to'=?4)
            UNION ALL
            SELECT 1 FROM actions a WHERE a.status='succeeded' AND a.payload ->> '$.tool' IS NULL
                AND a.payload ->> '$.client_id'=?1 AND a.payload ->> '$.account'=?2
                AND a.payload ->> '$.conversation'=?3 AND a.result_data ->> '$.message_id'=?4
                AND NOT EXISTS (SELECT 1 FROM events r WHERE r.client_id=?1 AND r.account=?2
                    AND json_extract(r.payload,'$.conversation')=?3
                    AND r.payload ->> '$.kind'='message.retract' AND r.payload ->> '$.relates_to'=?4)
        )").bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation).bind(id).fetch_one(&self.0).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        catalog::Scope,
        config::{Attention, Turn},
        event::Event,
    };
    use serde_json::json;

    fn chat(id: &str) -> Event {
        serde_json::from_value(json!({
            "kind":"message","conversation_kind":"group","conversation":"room","account":"bot",
            "external_event_id":id,"actor":id,"content":{"text":id}
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn group_background_is_bounded_scoped_and_respects_visibility() {
        let dir = tempfile::tempdir().unwrap();
        let db = Inbox::open(&dir.path().join("room.db")).await.unwrap();
        let scope = Scope {
            client_id: "app".into(),
            account: "bot".into(),
            conversation: "room".into(),
        };
        db.publish("app", &chat("before block")).await.unwrap();
        db.set_conversation_blocked(&scope, true).await.unwrap();
        db.publish("app", &chat("while blocked")).await.unwrap();
        db.set_conversation_blocked(&scope, false).await.unwrap();

        let old = db.publish("app", &chat("expired")).await.unwrap();
        db.publish("app", &chat("first")).await.unwrap();
        db.publish("app", &chat("withdrawn")).await.unwrap();
        let mut retract = chat("retraction");
        retract.kind = "message.retract".into();
        retract.conversation_options.relates_to = Some("withdrawn".into());
        db.publish("app", &retract).await.unwrap();
        let hidden = db.publish("app", &chat("forgotten")).await.unwrap();
        sqlx::query("INSERT INTO memory_suppressions(client_id,account,conversation,actor,topic_key,through_seq)
            VALUES ('app','bot','room','forgotten','*',?)")
            .bind(hidden.seq).execute(&db.0).await.unwrap();
        db.publish("other", &chat("other platform")).await.unwrap();
        let mut other = chat("other account");
        other.account = "other".into();
        db.publish("app", &other).await.unwrap();
        let mut other = chat("other room");
        other.conversation = "other".into();
        db.publish("app", &other).await.unwrap();
        let mut last = chat("last");
        last.kind = "interaction".into();
        db.publish("app", &last).await.unwrap();
        let mut wake = chat("wake");
        wake.hint = crate::event::Hint::Wake;
        let seq = db.publish("app", &wake).await.unwrap().seq;
        db.publish("app", &chat("after wake")).await.unwrap();
        let mut current = db
            .pending(32)
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.seq == seq)
            .unwrap();
        let received = current.event.conversation_options.received_ms.unwrap();
        sqlx::query("UPDATE events SET received_ms=? WHERE seq=?")
            .bind(received - 300001)
            .bind(old.seq)
            .execute(&db.0)
            .await
            .unwrap();
        let attention = Attention {
            group_observation_calls_per_day: 0,
            ..Default::default()
        };
        let mut settings = Turn {
            history_items: 32,
            ..Default::default()
        };
        let recent = db
            .recent_context(&current, "UTC", &settings, true, &attention)
            .await
            .unwrap();
        let ids: Vec<_> = recent
            .iter()
            .map(|h| h.content["external_event_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["first", "last"]);
        assert!(
            recent
                .iter()
                .all(|h| h.role == "participant" && h.content["background_context"] == true)
        );
        assert!(
            db.recent_context(&current, "UTC", &settings, true, &Attention::default())
                .await
                .unwrap()
                .is_empty()
        );
        settings.history_items = 1;
        let recent = db
            .recent_context(&current, "UTC", &settings, true, &attention)
            .await
            .unwrap();
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].content["external_event_id"], "last");
        current.event.conversation_options.conversation_kind =
            Some(crate::event::ConversationKind::Direct);
        assert!(
            db.recent_context(&current, "UTC", &settings, true, &attention)
                .await
                .unwrap()
                .is_empty()
        );
    }
}
