use super::{Inbox, PendingEvent};
use crate::{
    attention::Candidate,
    config::{Attention, LegacyDelivery},
    event::Delivery,
};

const MAX_BATCH: usize = 32;

pub(crate) struct SelectedBatch {
    pub trigger: PendingEvent,
    pub entries: Vec<PendingEvent>,
    pub candidate: Candidate,
    pub batchable: bool,
    pub snapshot_seq: i64,
}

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
        attention: &Attention,
    ) -> Result<Vec<PendingEvent>, sqlx::Error> {
        // An immediate UI interaction is self-contained. A chat message
        // running a tool can still accept conversational clarifications
        // (e.g. the filename for an attachment); incoming immediates never join.
        let standalone = matches!(
            trigger.event.conversation_options.delivery,
            Some(Delivery::Immediate)
        ) && (!has_exchanges || trigger.event.kind != "message");
        if !(trigger.event.is_conversational_event()
            || (trigger.event.kind == "attachment" && trigger.event.content["parts"].is_array()))
            || standalone
            || batch.len() >= MAX_BATCH
        {
            return Ok(Vec::new());
        }
        let last = batch.last().map_or(trigger.seq, |e| e.seq);
        let rows: Vec<(i64, String, String, i64)> = sqlx::query_as(
            "SELECT e.seq, e.client_id, e.projected_payload, e.received_ms
             FROM pending_inputs p CROSS JOIN events_model_projection e ON e.seq=p.seq
             WHERE p.client_id=?1 AND p.account=?2 AND p.room=?3
               AND (?7 OR p.conversation_kind IS NOT 'group' OR p.hint<>'background')
               AND p.seq > ?4 AND p.delivery IS NOT 'immediate' AND p.kind IN ('message','interaction')
               AND EXISTS (SELECT 1 FROM pending_inputs n WHERE n.client_id=?1 AND n.account=?2 AND n.room=?3
                     AND (?7 OR n.conversation_kind IS NOT 'group' OR n.hint<>'background')
                     AND n.seq > ?6 AND n.delivery IS NOT 'immediate' AND n.kind IN ('message','interaction'))
             ORDER BY p.seq LIMIT ?5",
        )
        .bind(&trigger.client_id)
        .bind(&trigger.event.account)
        .bind(&trigger.event.conversation)
        .bind(last)
        .bind(limit.min(MAX_BATCH - batch.len()) as i64)
        .bind(snapshot_seq)
        .bind(attention.group_observation_calls_per_day > 0)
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
            let fresh_group = !has_exchanges
                && kind == Some(crate::event::ConversationKind::Group)
                && authority(&entry.event) == authority(&trigger.event);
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
        attention: &Attention,
    ) -> Result<bool, sqlx::Error> {
        let mut conn = self.0.acquire().await?;
        Ok(!Self::new_chat(
            &mut conn,
            trigger,
            batch,
            true,
            batch.last().map_or(trigger.seq, |e| e.seq),
            1,
            attention,
        )
        .await?
        .is_empty())
    }

    pub(crate) async fn next_for_turn(
        &self,
        proactive_due: bool,
        options: &Attention,
    ) -> Result<Option<SelectedBatch>, sqlx::Error> {
        // A notification arriving just after this probe is retained by Notify.
        if !self.has_pending_inputs().await? {
            return Ok(None);
        }
        // Ordinary polls only need a WAL read snapshot, even with group sleep enabled.
        let cap = options.group_observation_calls_per_day;
        // Discard only scheduling work. Explicit wakes reconstruct a short
        // history from events, even if this bounded cleanup is still catching up.
        if cap == 0 {
            const DROP_SQL: &str = "FROM pending_inputs WHERE conversation_kind='group' AND hint='background' AND kind IN ('message','interaction') LIMIT 512";
            static CHECK: std::sync::LazyLock<String> =
                std::sync::LazyLock::new(|| format!("SELECT EXISTS(SELECT 1 {DROP_SQL})"));
            static DELETE: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
                format!("DELETE FROM pending_events WHERE seq IN (SELECT seq {DROP_SQL})")
            });
            if sqlx::query_scalar::<_, bool>(&CHECK)
                .fetch_one(&self.0)
                .await?
            {
                sqlx::query(&DELETE).execute(&self.0).await?;
            }
        }
        let mut txn = self.0.begin().await?;
        if options.group_sleep_minutes > 0 && Self::sleep_cleanup_needed(&mut txn).await? {
            txn.commit().await?;
            txn = self.0.begin_with("BEGIN IMMEDIATE").await?;
            Self::drop_sleeping_backlog(&mut txn).await?;
            // Keep this exceptional snapshot consistent with the queue we just pruned.
        }
        let row: Option<(i64, bool, bool, bool)> =
            sqlx::query_as(include_str!("sql/next_batch.sql"))
                .bind(options.legacy_message_delivery == LegacyDelivery::Conversational)
                .bind(proactive_due)
                .bind(options.direct_quiet_ms)
                .bind(options.group_quiet_ms)
                .bind(options.max_batch_wait_ms)
                .bind(self.active_rooms())
                .bind(cap > 0)
                .fetch_optional(&mut *txn)
                .await?;
        let Some((seq, focused, watched, batchable)) = row else {
            txn.commit().await?;
            return Ok(None);
        };
        let (client_id, payload, received_ms): (String,String,i64) = sqlx::query_as(
            "SELECT client_id,projected_payload,received_ms FROM events_model_projection WHERE seq=?")
            .bind(seq).fetch_one(&mut *txn).await?;
        let trigger = Self::decode_pending(seq, client_id, &payload, received_ms)?;
        let mut batch = if batchable && trigger.event.is_conversational_event() {
            let rows: Vec<(i64, String, String, i64)> =
                sqlx::query_as(include_str!("sql/nearby_inputs.sql"))
                    .bind(&trigger.client_id)
                    .bind(&trigger.event.account)
                    .bind(&trigger.event.conversation)
                    .bind(seq)
                    .bind(options.legacy_message_delivery == LegacyDelivery::Conversational)
                    .bind(cap > 0)
                    .fetch_all(&mut *txn)
                    .await?;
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
        // An unrelated speaker must neither downgrade nor borrow the trigger's
        // authority. Leave other role/revision cohorts pending for their own turn.
        batch.retain(|entry| {
            authority(&entry.event) == authority(&trigger.event)
                && entry.event.conversation_options.conversation_kind
                    == trigger.event.conversation_options.conversation_kind
        });
        batch.sort_unstable_by_key(|entry| entry.seq);
        let snapshot_seq = sqlx::query_scalar("SELECT max(seq) FROM events")
            .fetch_one(&mut *txn)
            .await?;
        let wake = options.group_sleep_minutes > 0
            && trigger.event.conversation_options.conversation_kind
                == Some(crate::event::ConversationKind::Group)
            && (trigger.event.hint != crate::event::Hint::Background || watched)
            && sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM conversation_attention WHERE client_id=? AND account=? AND conversation=? AND sleep_until_ms>unixepoch('subsec')*1000)")
                .bind(&trigger.client_id).bind(&trigger.event.account).bind(&trigger.event.conversation)
                .fetch_one(&mut *txn).await?;
        txn.commit().await?;
        if wake {
            Self::wake_group(&mut *self.0.acquire().await?, &trigger).await?;
        }
        let candidate = Candidate::for_event(&trigger.event, watched, focused);
        Ok(Some(SelectedBatch {
            trigger,
            entries: batch,
            candidate,
            batchable,
            snapshot_seq,
        }))
    }
}

impl Inbox {
    pub async fn has_pending_inputs(&self) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pending_inputs)")
            .fetch_one(&self.0)
            .await
    }

    pub async fn has_interactive_work(&self) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM turn_continuations UNION ALL
            SELECT 1 FROM pending_inputs WHERE hint IN ('interactive','wake') OR (kind IN ('message','interaction') AND conversation_kind='direct'))")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn group_turn_and_refresh_keep_other_roles_pending() {
        let dir = tempfile::tempdir().unwrap();
        let db = Inbox::open(&dir.path().join("role.db")).await.unwrap();
        let post = |actor: &str, role: &str, hint: &str| {
            serde_json::from_value(serde_json::json!({
            "account":"bot","conversation":"group","actor":actor,"external_event_id":actor,
            "kind":"message","conversation_kind":"group","delivery":"conversational","hint":hint,
            "authz":{"role":role,"revision":"1"},"content":{"text":"hello"}
        })).unwrap()
        };
        db.publish("app", &post("one", "guest", "background"))
            .await
            .unwrap();
        db.publish("app", &post("two", "admin", "wake"))
            .await
            .unwrap();
        let options = Attention {
            group_quiet_ms: 0,
            ..Attention::default()
        };
        let chosen = db.next_for_turn(false, &options).await.unwrap().unwrap();
        assert_eq!(chosen.entries.len(), 1);
        assert_eq!(chosen.entries[0].event.actor, "two");
        db.publish("app", &post("three", "guest", "interactive"))
            .await
            .unwrap();
        let mut conn = db.0.acquire().await.unwrap();
        assert!(
            Inbox::new_chat(
                &mut conn,
                &chosen.trigger,
                &chosen.entries,
                false,
                chosen.snapshot_seq,
                32,
                &options
            )
            .await
            .unwrap()
            .is_empty()
        );
        assert_eq!(db.pending(10).await.unwrap().len(), 3);
    }

    #[tokio::test]
    async fn immediate_interaction_cannot_absorb_later_chat_after_tools() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = Inbox::open(&dir.path().join("queue.db")).await.unwrap();
        let event = |id: &str, kind: &str, delivery: &str| {
            serde_json::from_value(serde_json::json!({
                "account":"bot","conversation":"room","actor":"me","external_event_id":id,
                "kind":kind,"hint":"wake","delivery":delivery,
                "conversation_kind":"direct","content":{"text":"hello"}
            }))
            .unwrap()
        };
        inbox
            .publish("app", &event("1", "interaction", "immediate"))
            .await
            .unwrap();
        let selected = inbox
            .next_for_turn(false, &Attention::default())
            .await
            .unwrap()
            .unwrap();
        inbox
            .publish("app", &event("2", "message", "conversational"))
            .await
            .unwrap();
        assert!(
            !inbox
                .has_new_chat(&selected.trigger, &selected.entries, &Attention::default())
                .await
                .unwrap()
        );
        assert!(
            Inbox::new_chat(
                &mut inbox.0.acquire().await.unwrap(),
                &selected.trigger,
                &selected.entries,
                true,
                selected.snapshot_seq,
                31,
                &Attention::default()
            )
            .await
            .unwrap()
            .is_empty()
        );
    }

    #[tokio::test]
    async fn nearby_batch_contains_late_wake_and_only_its_nearest_31_neighbours() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = Inbox::open(&dir.path().join("queue.db")).await.unwrap();
        let mut ids = Vec::new();
        for i in 0..100 {
            let event=serde_json::from_value(serde_json::json!({
              "account":"bot","conversation":"room","actor":"me","external_event_id":i.to_string(),
              "kind":"message","hint":if i==70 {"wake"} else {"background"},"delivery":"conversational",
              "conversation_kind":"group","content":{"text":"hello"}
            })).unwrap();
            ids.push(inbox.publish("app", &event).await.unwrap().seq);
        }
        let batch = inbox
            .next_for_turn(false, &Attention::default())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(batch.trigger.seq, ids[70]);
        assert_eq!(
            batch
                .entries
                .iter()
                .map(|entry| entry.seq)
                .collect::<Vec<_>>(),
            ids[54..86]
        );
    }

    #[tokio::test]
    async fn upgraded_pending_group_can_be_selected_while_another_connection_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queue.db");
        let legacy = crate::inbox::migration_tests::legacy_pool(&path, 25).await;
        let payload = serde_json::json!({
            "account":"bot","conversation":"room","actor":"person","external_event_id":"group",
            "kind":"message","hint":"interactive","conversation_kind":"group","content":{"text":"hello"}
        });
        let seq: i64 = sqlx::query_scalar(
            "INSERT INTO events(client_id,account,external_id,payload)
            VALUES ('client','bot','group',?) RETURNING seq",
        )
        .bind(payload.to_string())
        .fetch_one(&legacy)
        .await
        .unwrap();
        sqlx::query("INSERT INTO pending_events(seq) VALUES (?)")
            .bind(seq)
            .execute(&legacy)
            .await
            .unwrap();
        legacy.close().await;

        let inbox = Inbox::open(&path).await.unwrap();
        let lock = inbox.0.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let options = Attention {
            group_sleep_minutes: 10,
            group_quiet_ms: 0,
            ..Attention::default()
        };
        let batch = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            inbox.next_for_turn(false, &options),
        )
        .await
        .expect("group selection must not need a writer")
        .unwrap()
        .unwrap();
        assert_eq!(batch.trigger.seq, seq);
        lock.rollback().await.unwrap();
    }
}
