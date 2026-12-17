use super::{Inbox, PendingEvent};
use crate::{
    catalog::Scope,
    model::{ModelStep, RequestedCall, ToolExchange},
    turn::{Effect, StepCommit, ToolDecision},
};
use serde_json::Value;

pub(crate) struct Continuation {
    pub trigger: PendingEvent,
    pub batch: Vec<PendingEvent>,
    pub proactive: bool,
    pub exchanges: Vec<ToolExchange>,
    pub attempts: usize,
    pub has_actions: bool,
    pub snapshot_seq: i64,
    pub committed_inputs: usize,
    pub refreshed: bool,
}

pub(crate) enum StepResult {
    Applied,
    Refresh,
    Stopped,
}

impl Inbox {
    pub(crate) async fn finish_turn(
        &self,
        pending: &PendingEvent,
        batch: &[PendingEvent],
        step: &ModelStep,
        decisions: &[ToolDecision<'_>],
        commit: StepCommit<'_>,
    ) -> Result<StepResult, sqlx::Error> {
        let StepCommit {
            timing,
            step_no,
            attempts,
            can_refresh,
            refreshed,
            attention,
            snapshot_seq,
            proactive,
            keep_focus,
            continue_turn,
            provider_failure,
            image_sources,
            memory_dependencies,
            contact_person,
            presented_thought,
        } = commit;
        let group_sleep_minutes = attention.group_sleep_minutes;
        let provider_failed = provider_failure.is_some();
        let seq = pending.seq;
        let last = batch.last().map_or(seq, |event| event.seq);
        // Serialize the final inbox check with publishing input and enqueuing effects.
        let mut txn = self.0.begin_with("BEGIN IMMEDIATE").await?;
        // Blocking drops both queues. An already-running model step must not
        // restore work if the operator unblocks before the model responds.
        let still_queued: bool = sqlx::query_scalar(
            "SELECT EXISTS(
            SELECT 1 FROM pending_events WHERE seq=?1
            UNION ALL SELECT 1 FROM turn_continuations WHERE turn_id=?1)",
        )
        .bind(seq)
        .fetch_one(&mut *txn)
        .await?;
        if !still_queued {
            return Ok(StepResult::Stopped);
        }
        let stale = can_refresh
            && !refreshed
            && !continue_turn
            && !provider_failed
            && !Self::new_chat(
                &mut txn,
                pending,
                batch,
                step_no > 0,
                snapshot_seq,
                1,
                attention,
            )
            .await?
            .is_empty();
        let decisions = if stale { &[] } else { decisions };
        let has_actions = decisions
            .iter()
            .any(|decision| matches!(decision.effect, Effect::Send(_) | Effect::External(_)));
        let has_watch = decisions
            .iter()
            .any(|decision| matches!(decision.effect, Effect::Watch(_)));
        sqlx::query("INSERT INTO turns VALUES (?, ?, ?, ?)
            ON CONFLICT(event_seq) DO UPDATE SET
            outcome = CASE WHEN excluded.outcome = 'silent' AND turns.outcome <> 'superseded'
                           THEN turns.outcome ELSE excluded.outcome END,
            input_tokens = COALESCE(turns.input_tokens + excluded.input_tokens, turns.input_tokens, excluded.input_tokens),
            output_tokens = COALESCE(turns.output_tokens + excluded.output_tokens, turns.output_tokens, excluded.output_tokens)")
            .bind(seq)
            .bind(if provider_failed {
                "provider_failed"
            } else if stale {
                "superseded"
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
        for source in image_sources.iter().filter(|_| !stale) {
            sqlx::query(
                "INSERT INTO turn_image_sources(turn_id, source_seq, part_index, used) VALUES (?, ?, ?, ?)
                 ON CONFLICT(turn_id, source_seq, part_index) DO UPDATE SET used = max(used, excluded.used)",
            )
            .bind(seq).bind(source.seq).bind(source.part_index).bind(source.used)
            .execute(&mut *txn).await?;
        }
        if !stale {
            Self::record_memory_dependencies(&mut txn, seq, memory_dependencies).await?;
        }
        let memory_invalid = if !memory_dependencies.observations.is_empty()
            || !memory_dependencies.global_events.is_empty()
            || !memory_dependencies.self_activity.is_empty()
            || memory_dependencies.guidance.is_some()
            || !memory_dependencies.facts.is_empty()
            || memory_dependencies.summary.is_some()
            || !memory_dependencies.episodes.is_empty()
            || step_no > 0
        {
            Self::has_invalid_memory(&mut txn, seq).await?
        } else {
            false
        };
        if memory_invalid {
            sqlx::query("UPDATE turns SET outcome='memory_source_invalid' WHERE event_seq=?1")
                .bind(seq)
                .execute(&mut *txn)
                .await?;
        }
        let refresh = stale && !memory_invalid;
        let continue_turn = refresh || (!stale && continue_turn && !memory_invalid);
        if let Some(thought) = presented_thought.filter(|_| !memory_invalid && !stale) {
            sqlx::query(
                "INSERT INTO turn_experience(turn_id,reason,thought_seq) VALUES (?,'thought',?)
                ON CONFLICT(turn_id) DO UPDATE SET thought_seq=excluded.thought_seq",
            )
            .bind(seq)
            .bind(thought)
            .execute(&mut *txn)
            .await?;
        }
        let now_ms = jiff::Timestamp::now().as_millisecond();
        for (ordinal, decision) in decisions.iter().enumerate() {
            let effect = if memory_invalid {
                &Effect::Skip("memory_source_invalid")
            } else {
                &decision.effect
            };
            let mut status = effect.status();
            match (effect, contact_person) {
                (Effect::Memory(proposal), _) => {
                    if !Self::remember_from_turn(&mut txn, pending, batch, proposal, now_ms).await?
                    {
                        status = "memory_not_saved";
                    }
                }
                (Effect::FollowUp(intent), _) => {
                    if !Self::save_follow_up(&mut txn, seq, intent, contact_person, now_ms).await? {
                        status = "follow_up_not_saved";
                    }
                }
                (Effect::FollowUpClose(id), _) => {
                    if !Self::complete_follow_up(&mut txn, seq, *id, now_ms).await? {
                        status = "follow_up_not_closed";
                    }
                }
                (Effect::Remember { thought, hours }, Some(person)) => {
                    Self::save_contact_thought(
                        &mut txn,
                        person,
                        seq,
                        thought,
                        now_ms + i64::from(*hours) * 3_600_000,
                    )
                    .await?;
                }
                (Effect::Relationship { reason, invited }, Some(person)) => {
                    if !Self::save_relationship(&mut txn, person, seq, reason, *invited).await? {
                        status = "relationship_not_saved";
                    }
                }
                (Effect::Preference(pref), Some(person)) => {
                    Self::set_contact_preference(&mut txn, person, pref, now_ms).await?;
                }
                _ => {}
            }
            let data = match effect {
                Effect::Focus { target, .. }
                    if Self::conversation_blocked_on(&mut txn, target).await? =>
                {
                    status = "conversation_unavailable";
                    None
                }
                Effect::Focus { target, seconds } => Some(
                    Self::set_conversation_focus(&mut txn, target, now_ms, *seconds)
                        .await?
                        .to_string(),
                ),
                Effect::Activity(c, zone, current_only) => {
                    let result = if stale {
                        None
                    } else {
                        Self::apply_activity(&mut txn, c, now_ms, zone, *current_only).await?
                    };
                    if result.is_none() {
                        status = "schedule_changed_or_invalid";
                    }
                    result.map(|v| v.to_string())
                }
                Effect::Found(results) | Effect::FailedWith(_, results) => {
                    Some(results.to_string())
                }
                _ => None,
            };
            sqlx::query("INSERT INTO tool_calls(event_seq, step_no, ordinal, call_id, name, status, result_data, arguments)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?)")
                .bind(seq).bind(step_no).bind(ordinal as i64).bind(&decision.request.id)
                .bind(&decision.request.name).bind(status).bind(data)
                .bind(decision.request.arguments.as_ref().map(Value::to_string))
                .execute(&mut *txn).await?;
            let payload = match effect {
                Effect::Send(message) => Some(serde_json::json!({
                    "client_id": pending.client_id, "account": pending.event.account,
                    "conversation": pending.event.conversation, "text": message.text,
                    "parts":message.parts, "reply_to":message.reply_to, "sticker_id":message.sticker_id,"voice":message.voice,
                    "voice_script":message.voice_script
                })),
                Effect::External(external) => {
                    let (tool, arguments) = external.as_ref();
                    Some(serde_json::json!({
                        "client_id": tool.target.client_id, "account": tool.target.account,
                        "conversation": tool.target.conversation, "tool": tool.spec.id,
                        "arguments": arguments, "effect": tool.spec.effect,
                        "activity_kind": tool.is_adapter().then_some(tool.spec.activity_kind).flatten(),
                        "operation_ref": (decision.request.name == crate::platform_api::CALL)
                            .then(|| decision.request.arguments.as_ref().and_then(|args| args["operation"].as_str())).flatten(),
                        "origin": Scope {
                            client_id: pending.client_id.clone(), account: pending.event.account.clone(),
                            conversation: pending.event.conversation.clone(),
                        }
                    }))
                }
                _ => None,
            };
            if let Some(payload) = payload {
                sqlx::query("INSERT INTO actions(event_seq, step_no, ordinal, payload, status, enqueued_ms) VALUES (?, ?, ?, ?, 'pending', ?)")
                    .bind(seq).bind(step_no).bind(ordinal as i64).bind(payload.to_string()).bind(now_ms).execute(&mut *txn).await?;
            }
        }
        if !continue_turn
            && !memory_invalid
            && !proactive
            && !step.incomplete
            && attention.continuation_enabled
            && let Some(send) = decisions
                .iter()
                .rev()
                .find(|d| matches!(d.effect, Effect::Send(_)))
            && let Some(wait) =
                super::chat_wait::Wait::from_send(send.request, attention.wait_minutes)
        {
            wait.schedule(&mut txn, last, seq, contact_person, now_ms)
                .await?;
        }
        let model_seen = !provider_failed && !step.incomplete && !stale && !memory_invalid;
        let attempt_result = provider_failure.unwrap_or(if step.incomplete {
            "incomplete"
        } else {
            "completed"
        });
        Self::record_model_attempt(
            &mut txn,
            seq,
            attempts,
            step_no,
            now_ms,
            attempt_result,
            timing,
        )
        .await?;
        // Only consume input that was actually presented to this model step.
        let mut added = false;
        for event in batch {
            let inserted = sqlx::query(
                "INSERT INTO turn_events(turn_id, event_seq, model_seen) SELECT ?1, ?2, ?3
                 WHERE NOT EXISTS (SELECT 1 FROM turn_events WHERE turn_id=?1 AND event_seq=?2)",
            )
            .bind(seq)
            .bind(event.seq)
            .bind(model_seen)
            .execute(&mut *txn)
            .await?;
            if inserted.rows_affected() > 0 {
                sqlx::query("DELETE FROM pending_events WHERE seq=?")
                    .bind(event.seq)
                    .execute(&mut *txn)
                    .await?;
                added = true;
            }
        }
        if model_seen {
            sqlx::query("UPDATE turn_events SET model_seen=1 WHERE turn_id=? AND model_seen=0")
                .bind(seq)
                .execute(&mut *txn)
                .await?;
        }
        if group_sleep_minutes > 0
            && !stale
            && !memory_invalid
            && pending.event.conversation_options.conversation_kind
                == Some(crate::event::ConversationKind::Group)
            && (!proactive || (!continue_turn && !provider_failed && !step.incomplete))
        {
            let disengaged = proactive
                && !has_actions
                && !has_watch
                && (decisions
                    .iter()
                    .any(|decision| matches!(decision.effect, Effect::Disengage))
                    || (step.calls.is_empty() && step.text.trim().is_empty()));
            Self::record_group_attention(
                &mut txn,
                pending,
                disengaged,
                now_ms,
                group_sleep_minutes,
            )
            .await?;
        }
        if added {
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
            Effect::Watch(watch) if !memory_invalid => Some(watch),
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
            sqlx::query("DELETE FROM focus WHERE slot = 1 AND client_id=? AND account=? AND conversation=? AND after_seq<=?")
                .bind(&pending.client_id).bind(&pending.event.account).bind(&pending.event.conversation).bind(last)
                .execute(&mut *txn)
                .await?;
        } else if step_no == 0 && keep_focus && !memory_invalid {
            sqlx::query(
                "INSERT INTO focus(slot, client_id, account, conversation, expires_at, after_seq)
                 SELECT 1, client_id, account, json_extract(payload, '$.conversation'), unixepoch() + 120, ?
                 FROM events WHERE seq = ?
                 ON CONFLICT(slot) DO UPDATE SET
                   client_id = excluded.client_id, account = excluded.account,
                   conversation = excluded.conversation, expires_at = excluded.expires_at, after_seq = excluded.after_seq
                   WHERE excluded.after_seq>=focus.after_seq OR focus.expires_at<=unixepoch()",
            ).bind(last).bind(seq).execute(&mut *txn).await?;
        }
        if continue_turn {
            sqlx::query(
                "INSERT INTO turn_continuations(turn_id, next_step, attempts, proactive, refreshed, refresh_pending)
                VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT(turn_id) DO UPDATE SET
                    next_step=excluded.next_step, attempts=excluded.attempts,
                    refreshed=excluded.refreshed, refresh_pending=excluded.refresh_pending",
            )
            .bind(seq)
            .bind(if refresh { step_no } else { step_no + 1 })
            .bind(attempts as i64)
            .bind(proactive)
            .bind(refreshed || refresh)
            .bind(refresh)
            .execute(&mut *txn)
            .await?;
        } else {
            sqlx::query("DELETE FROM turn_continuations WHERE turn_id = ?")
                .bind(seq)
                .execute(&mut *txn)
                .await?;
        }
        if !continue_turn
            && !stale
            && !memory_invalid
            && !provider_failed
            && !step.incomplete
            && pending.event.conversation_options.conversation_kind
                == Some(crate::event::ConversationKind::Group)
        {
            Self::record_viewed_activity(&mut txn, pending, now_ms).await?;
        }
        txn.commit().await?;
        let turn_state = if memory_invalid {
            "memory_source_invalid"
        } else if provider_failed {
            "provider_failed"
        } else if stale {
            "superseded"
        } else if step.incomplete {
            "incomplete"
        } else if has_actions {
            "action_recorded"
        } else if continue_turn {
            "in_progress"
        } else if has_watch {
            "waiting"
        } else {
            "completed"
        };
        self.notify_admin("turn", Some(seq), turn_state);
        if stale {
            tracing::info!(
                event = "turn.stale_step_discarded",
                turn_id = seq,
                step_no,
                will_refresh = refresh
            );
        }
        if has_actions && !memory_invalid {
            self.notify_admin("action", None, "pending");
            self.1.outbox.notify_one();
        }
        Ok(if refresh {
            StepResult::Refresh
        } else if stale || memory_invalid {
            StepResult::Stopped
        } else {
            StepResult::Applied
        })
    }

    pub(crate) async fn continuation(
        &self,
        turn_id: Option<i64>,
        attention: &crate::config::Attention,
    ) -> Result<Option<Continuation>, sqlx::Error> {
        let row: Option<(i64, i64, i64, bool, bool, bool, bool)> = sqlx::query_as(
            "SELECT turn_id, next_step, attempts, proactive,
                 EXISTS(SELECT 1 FROM actions WHERE event_seq=t.turn_id), refreshed, refresh_pending
             FROM turn_continuations AS t
             WHERE (?1 IS NULL OR turn_id=?1)
               AND (?1 IS NOT NULL OR NOT EXISTS (
                  SELECT 1 FROM events e JOIN json_each(?2) busy
                    ON (e.client_id,e.account,e.payload ->> '$.conversation')=
                       (busy.value ->> '$.client_id', busy.value ->> '$.account', busy.value ->> '$.conversation')
                  WHERE e.seq=t.turn_id))
               AND NOT EXISTS (SELECT 1 FROM actions a WHERE a.event_seq = t.turn_id
                AND a.status IN ('pending', 'in_flight')) ORDER BY turn_id LIMIT 1",
        )
        .bind(turn_id)
        .bind(self.active_rooms())
        .fetch_optional(&self.0)
        .await?;
        let Some((id, next_step, attempts, proactive, has_actions, refreshed, refresh_pending)) =
            row
        else {
            return Ok(None);
        };
        let rows: Vec<(i64, String, String, i64)> = sqlx::query_as(
            "SELECT e.seq, e.client_id, e.projected_payload, e.received_ms FROM turn_events te JOIN events_model_projection e ON e.seq = te.event_seq
             WHERE te.turn_id = ? ORDER BY e.seq",
        ).bind(id).fetch_all(&self.0).await?;
        let mut trigger = None;
        let mut batch = Vec::new();
        for (seq, client_id, payload, received) in rows {
            if seq == id {
                trigger = Some(Self::decode_pending(
                    seq,
                    client_id.clone(),
                    &payload,
                    received,
                )?);
            }
            batch.push(Self::decode_pending(seq, client_id, &payload, received)?);
        }
        let trigger = trigger.ok_or(sqlx::Error::RowNotFound)?;
        let additions = if !refreshed || refresh_pending {
            let mut conn = self.0.acquire().await?;
            Self::new_chat(
                &mut conn,
                &trigger,
                &batch,
                next_step > 0,
                batch.last().map_or(id, |e| e.seq),
                usize::MAX,
                attention,
            )
            .await?
        } else {
            Vec::new()
        };
        let refreshed = refreshed || !additions.is_empty();
        let committed_inputs = batch.len();
        batch.extend(additions);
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
            snapshot_seq: batch.last().map_or(id, |e| e.seq),
            committed_inputs,
            trigger,
            batch,
            proactive,
            exchanges,
            attempts: attempts as usize,
            has_actions,
            refreshed,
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
        let deleted = sqlx::query("DELETE FROM turn_continuations WHERE turn_id = ?")
            .bind(id)
            .execute(&self.0)
            .await?
            .rows_affected();
        if deleted > 0 {
            self.notify_admin("turn", Some(id), "abandoned");
        }
        Ok(())
    }

    pub(crate) async fn tool_results(
        &self,
        turn_id: i64,
        step_no: i64,
    ) -> Result<Vec<Value>, sqlx::Error> {
        let rows: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT t.status, COALESCE(t.result_data, a.result_data), json_set(a.payload, '$.action_id', a.action_id)
             FROM tool_calls t LEFT JOIN actions a USING(event_seq, step_no, ordinal)
             WHERE t.event_seq = ? AND t.step_no = ? ORDER BY t.ordinal",
        )
        .bind(turn_id)
        .bind(step_no)
        .fetch_all(&self.0)
        .await?;
        let mut results = Vec::new();
        for (status, data, payload) in rows {
            if let Some(payload) = payload {
                let action: crate::turn::Action = serde_json::from_str(&payload)
                    .map_err(|error| sqlx::Error::Decode(Box::new(error)))?;
                if let (Some(origin), Some(tool), Some(effect)) =
                    (&action.origin, &action.tool, action.effect)
                    && !action.client_id.starts_with("host:")
                    && !action.client_id.starts_with("plugin:")
                    && !self.adapter_roles_required(&action.client_id).await?
                    && !self
                        .can_call_tool(origin, &action.target(), tool, effect)
                        .await?
                {
                    results.push(serde_json::json!({"status":"grant_revoked","data":null}));
                    continue;
                }
            }
            let data = data
                .map(|data| serde_json::from_str::<Value>(&data))
                .transpose()
                .map_err(|error| sqlx::Error::Decode(Box::new(error)))?;
            results.push(serde_json::json!({"status":status,"data":data}));
        }
        Ok(results)
    }
}
