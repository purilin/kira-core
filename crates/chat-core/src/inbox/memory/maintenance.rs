//! Local cleanup, semantic leases, evidence capture and atomic consolidation.
use super::*;

impl Inbox {
    pub async fn list_memory_jobs(
        &self,
        limit: u32,
        before: Option<i64>,
    ) -> Result<Vec<MemoryJob>, sqlx::Error> {
        sqlx::query_as(&format!(
            "SELECT {JOB_FIELDS} FROM memory_jobs WHERE job_id<?1 ORDER BY job_id DESC LIMIT ?2"
        ))
        .bind(before.unwrap_or(i64::MAX))
        .bind(limit.clamp(1, 100))
        .fetch_all(&self.0)
        .await
    }

    pub async fn retry_memory_job(&self, id: i64, now_ms: i64) -> Result<bool, sqlx::Error> {
        Ok(sqlx::query(
            "UPDATE memory_jobs SET attempts=0,next_attempt_ms=0,last_error=NULL
            WHERE job_id=?1 AND last_error IS NOT NULL AND lease_until_ms<=?2",
        )
        .bind(id)
        .bind(now_ms)
        .execute(&self.0)
        .await?
        .rows_affected()
            != 0)
    }

    pub async fn run_local_maintenance(&self, now_ms: i64) -> Result<bool, sqlx::Error> {
        let candidate: Option<i64> = sqlx::query_scalar("SELECT job_id FROM memory_jobs WHERE through_seq>processed_seq ORDER BY processed_seq,job_id LIMIT 1")
            .fetch_optional(&self.0).await?;
        let Some(id) = candidate else {
            return Ok(false);
        };
        let mut txn = self.0.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query(
            "UPDATE contact_thoughts SET consumed=1
            WHERE consumed=0 AND expires_ms<=?2 AND EXISTS (
                SELECT 1 FROM events e JOIN memory_jobs j
                  ON j.client_id=e.client_id AND j.account=e.account
                  AND j.conversation=json_extract(e.payload,'$.conversation')
                WHERE j.job_id=?1 AND e.seq=contact_thoughts.source_seq)",
        )
        .bind(id)
        .bind(now_ms)
        .execute(&mut *txn)
        .await?;
        sqlx::query("UPDATE memory_facts AS f SET ended_ms=?2 WHERE ended_ms IS NULL
             AND (valid_until_ms<=?2 OR EXISTS (SELECT 1 FROM invalidated_image_sources i WHERE i.seq=f.source_seq))
             AND (client_id,account,conversation)=(SELECT client_id,account,conversation FROM memory_jobs WHERE job_id=?1)")
            .bind(id).bind(now_ms).execute(&mut *txn).await?;
        sqlx::query("UPDATE memory_jobs SET processed_seq=through_seq WHERE job_id=?1")
            .bind(id)
            .execute(&mut *txn)
            .await?;
        txn.commit().await?;
        Ok(true)
    }
}

impl Inbox {
    /// Cheap read-only gate before constructing a model client or claiming a writer.
    /// The actual claim rechecks eligibility inside its transaction.
    pub async fn semantic_work_due(&self, now_ms: i64) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_jobs j
          WHERE processed_seq>semantic_seq AND attempts<3 AND through_seq=processed_seq
            AND next_attempt_ms<=?1 AND lease_until_ms<=?1
            AND NOT EXISTS(SELECT 1 FROM blocked_conversations b
              WHERE (b.client_id,b.account,b.conversation)=(j.client_id,j.account,j.conversation)))")
            .bind(now_ms).fetch_one(&self.0).await
    }

    pub async fn claim_semantic_memory(
        &self,
        now_ms: i64,
        day: &str,
        budget: &Budget,
        daily_limit: u32,
    ) -> Result<Option<SemanticMemoryClaim>, sqlx::Error> {
        if daily_limit == 0 {
            return Ok(None);
        }
        let mut txn = self.0.begin_with("BEGIN IMMEDIATE").await?;
        type Candidate = (i64, i64, i64, String, bool, String, String, String);
        let candidate: Option<Candidate> = sqlx::query_as(
            "SELECT j.job_id,j.processed_seq,j.semantic_seq,e.payload ->> '$.actor',e.payload ->> '$.conversation_kind'='direct',
                    j.client_id,j.account,j.conversation
             FROM memory_jobs j JOIN events e ON e.seq=j.processed_seq
             WHERE j.processed_seq>j.semantic_seq AND j.attempts<3
               AND j.next_attempt_ms<=?1 AND j.lease_until_ms<=?1 AND j.through_seq=j.processed_seq
               AND NOT EXISTS (SELECT 1 FROM blocked_conversations b
                   WHERE (b.client_id,b.account,b.conversation)=(j.client_id,j.account,j.conversation))
               AND NOT EXISTS (
                   SELECT 1 FROM actions a WHERE a.status IN ('pending','in_flight')
                     AND a.event_seq>j.semantic_seq AND a.event_seq<=j.processed_seq
                     AND a.payload ->> '$.tool' IS NULL AND a.payload ->> '$.client_id'=j.client_id
                     AND a.payload ->> '$.account'=j.account AND a.payload ->> '$.conversation'=j.conversation)
             ORDER BY j.semantic_seq,j.job_id LIMIT 1",
        )
        .bind(now_ms)
        .fetch_optional(&mut *txn)
        .await?;
        let Some((id, through, cursor, actor, direct, client_id, account, conversation)) =
            candidate
        else {
            return Ok(None);
        };
        let rows: Vec<(i64, String, i64)> = sqlx::query_as(
            "SELECT e.seq,e.payload,
              (SELECT coalesce(max(CASE
                    WHEN call.name IN ('attention_watch','memory_manage','contact_remember') AND call.status='succeeded' THEN 3
                    WHEN call.name IN ('image_open','history_search') AND call.status='succeeded' THEN 2
                    WHEN call.name='message_send' AND call.status='succeeded' THEN 1 ELSE 0 END),0)
                 FROM turn_events t JOIN tool_calls call ON call.event_seq=t.turn_id
                 WHERE t.event_seq=e.seq)
             FROM events e JOIN memory_jobs j ON j.job_id=?1
             WHERE e.client_id=j.client_id AND e.account=j.account AND json_extract(e.payload,'$.conversation')=j.conversation
               AND e.seq>?2 AND e.seq<=?3
               AND (EXISTS (SELECT 1 FROM turn_events t WHERE t.event_seq=e.seq)
                    OR (NOT ?4 AND e.payload ->> '$.conversation_kind'='group'
                        AND e.payload ->> '$.kind' IN ('message','message.edit')))
               AND NOT EXISTS (SELECT 1 FROM invalidated_image_sources i WHERE i.seq=e.seq)
               AND NOT EXISTS (SELECT 1 FROM memory_suppressions s WHERE s.client_id=e.client_id
                   AND s.account=e.account AND s.conversation=j.conversation
                   AND s.actor=e.payload ->> '$.actor' AND s.through_seq>=e.seq)
             ORDER BY e.seq LIMIT 32",
         ).bind(id).bind(cursor).bind(through).bind(direct).fetch_all(&mut *txn).await?;
        let processed = if rows.len() == 32 {
            rows.last().map_or(through, |row| row.0)
        } else {
            through
        };
        let actor = if direct { actor } else { String::new() };
        let mut evidence = rows
            .into_iter()
            .filter_map(|(seq, payload, score)| {
                let event: Event = serde_json::from_str(&payload).ok()?;
                if !matches!(event.kind.as_str(), "message" | "message.edit")
                    || (direct
                        && (event.actor != actor
                            || event.conversation_options.conversation_kind
                                != Some(crate::event::ConversationKind::Direct)))
                    || (!direct
                        && event.conversation_options.conversation_kind
                            != Some(crate::event::ConversationKind::Group))
                {
                    return None;
                }
                let text = evidence_text(&event.content)?;
                let end = text.floor_char_boundary(text.len().min(MAX_TEXT));
                (!text[..end].trim().is_empty()).then(|| {
                    (
                        score,
                        SemanticEvidence {
                            seq,
                            text: text[..end].into(),
                            group: None,
                            mentions_kira: group::mentions_kira(&event),
                        },
                        event,
                    )
                })
            })
            .collect::<Vec<_>>();
        evidence.sort_by_key(|(score, item, _)| (std::cmp::Reverse(*score), item.seq));
        if !direct {
            let mut seen = std::collections::HashSet::new();
            // Reserve room for a few different speakers while retaining the highest-ranked excerpts.
            let mut distinct = 0;
            let priority: Vec<_> = evidence
                .iter()
                .map(|(_, _, event)| {
                    if distinct < 4 && seen.insert(event.actor.as_str()) {
                        distinct += 1;
                        true
                    } else {
                        false
                    }
                })
                .collect();
            let mut prioritised: Vec<_> = priority.into_iter().zip(evidence).collect();
            prioritised.sort_by_key(|(first, _)| !*first);
            evidence = prioritised.into_iter().map(|(_, item)| item).collect();
        }
        evidence.truncate(8);
        let scope = Scope {
            client_id,
            account,
            conversation,
        };
        if !direct && !evidence.is_empty() && evidence.len() < 8 {
            let supporting = group::prior_relationship_evidence(
                &mut txn,
                &scope,
                cursor,
                now_ms,
                (8 - evidence.len()).min(3),
            )
            .await?;
            evidence.extend(supporting.into_iter().map(|(item, event)| (0, item, event)));
        }
        evidence.sort_by_key(|(_, item, _)| item.seq);
        let mut excerpts = Vec::with_capacity(evidence.len());
        for (_, mut item, event) in evidence {
            if !direct {
                group::group_evidence(&mut txn, &scope, &event, &mut item).await?;
            }
            excerpts.push(item);
        }
        let evidence = excerpts;
        let group_people = if direct || evidence.is_empty() {
            Vec::new()
        } else {
            group::relationship_people(&mut txn, &scope, processed).await?
        };
        if evidence.is_empty() {
            sqlx::query("UPDATE memory_jobs SET semantic_seq=?1 WHERE job_id=?2")
                .bind(processed)
                .bind(id)
                .execute(&mut *txn)
                .await?;
            txn.commit().await?;
            return Ok(None);
        }
        let current: i64 = sqlx::query_scalar(
            "SELECT coalesce((SELECT count FROM memory_semantic_usage WHERE utc_day=?1),0)",
        )
        .bind(day)
        .fetch_one(&mut *txn)
        .await?;
        // The general daily cap leaves at least one call for foreground interaction.
        let reserved = Budget {
            total_cloud_calls_per_day: budget.total_cloud_calls_per_day.saturating_sub(1),
            proactive_cloud_calls_per_day: budget.proactive_cloud_calls_per_day,
        };
        if current >= i64::from(daily_limit)
            || !Inbox::reserve_cloud_call_on(&mut txn, day, false, &reserved).await?
        {
            return Ok(None);
        }
        sqlx::query(
            "INSERT INTO memory_semantic_usage(utc_day,count) VALUES(?1,1)
             ON CONFLICT(utc_day) DO UPDATE SET count=count+1",
        )
        .bind(day)
        .execute(&mut *txn)
        .await?;
        let interaction = if direct {
            Some(PrivateInteraction::load(&mut txn, &actor, processed, &evidence).await?)
        } else {
            None
        };
        let follow_ups = if direct {
            sqlx::query_as::<_, (i64, String)>(
                "SELECT f.id,f.topic FROM direct_follow_ups f JOIN events e ON e.seq=f.source_seq
                 JOIN memory_jobs j ON j.job_id=?1 AND e.client_id=j.client_id AND e.account=j.account
                    AND json_extract(e.payload,'$.conversation')=j.conversation
                 WHERE f.state IN ('open','claimed') AND f.expires_ms>?2 AND e.payload ->> '$.actor'=?3
                 AND NOT EXISTS (SELECT 1 FROM invalidated_image_sources i WHERE i.seq=e.seq)
                 ORDER BY f.due_ms LIMIT 6")
                .bind(id).bind(now_ms).bind(&actor).fetch_all(&mut *txn).await?
        } else {
            Vec::new()
        };
        let words = evidence
            .iter()
            .map(|entry| entry.text.to_lowercase())
            .collect::<Vec<_>>()
            .join("\n");
        let labels = sqlx::query_as(
            "SELECT l.id,l.name,l.description FROM memory_labels l
            JOIN memory_label_aliases a ON a.label_id=l.id WHERE l.enabled AND instr(?1,a.alias)>0
            GROUP BY l.id ORDER BY max(length(a.alias)) DESC,l.id LIMIT 8",
        )
        .bind(words)
        .fetch_all(&mut *txn)
        .await?;
        let token: String = sqlx::query_scalar(
            "UPDATE memory_jobs SET attempts=attempts+1,lease_until_ms=?1,lease_token=hex(randomblob(16))
             WHERE job_id=?2 RETURNING lease_token",
        ).bind(now_ms.saturating_add(LEASE_MS)).bind(id).fetch_one(&mut *txn).await?;
        txn.commit().await?;
        Ok(Some(SemanticMemoryClaim {
            job_id: id,
            through_seq: through,
            cursor: processed,
            previous_cursor: cursor,
            direct,
            actor,
            token,
            evidence,
            interaction,
            follow_ups,
            labels,
            group_people,
        }))
    }

    pub async fn complete_semantic_memory(
        &self,
        claim: SemanticMemoryClaim,
        now_ms: i64,
        result: Result<Option<&str>, &str>,
    ) -> Result<(), sqlx::Error> {
        self.finish_semantic_memory(claim, now_ms, result, None)
            .await
    }

    pub async fn complete_consolidation(
        &self,
        claim: SemanticMemoryClaim,
        now_ms: i64,
        result: Result<Consolidation, String>,
    ) -> Result<(), sqlx::Error> {
        match result {
            Ok(output) => {
                self.finish_semantic_memory(claim, now_ms, Ok(None), Some(&output))
                    .await
            }
            Err(error) => {
                self.finish_semantic_memory(claim, now_ms, Err(&error), None)
                    .await
            }
        }
    }

    async fn finish_semantic_memory(
        &self,
        claim: SemanticMemoryClaim,
        now_ms: i64,
        result: Result<Option<&str>, &str>,
        consolidation: Option<&Consolidation>,
    ) -> Result<(), sqlx::Error> {
        let mut txn = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let fresh: Option<bool> = sqlx::query_scalar(
            "SELECT j.through_seq=?1 AND NOT EXISTS (SELECT 1 FROM blocked_conversations b
                WHERE (b.client_id,b.account,b.conversation)=(j.client_id,j.account,j.conversation))
             FROM memory_jobs j WHERE j.job_id=?2 AND j.lease_token=?3",
        )
        .bind(claim.through_seq)
        .bind(claim.job_id)
        .bind(&claim.token)
        .fetch_optional(&mut *txn)
        .await?;
        let Some(fresh) = fresh else {
            return Ok(());
        };
        let evidence =
            serde_json::to_string(&claim.evidence.iter().map(|e| e.seq).collect::<Vec<_>>())
                .map_err(|err| sqlx::Error::Encode(Box::new(err)))?;
        let invalid: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM json_each(?1) ids
              JOIN events e ON e.seq=ids.value
              WHERE EXISTS (SELECT 1 FROM invalidated_image_sources i WHERE i.seq=e.seq)
                OR EXISTS (SELECT 1 FROM memory_suppressions s WHERE s.client_id=e.client_id
                    AND s.account=e.account AND s.conversation=e.payload ->> '$.conversation'
                    AND s.actor=e.payload ->> '$.actor' AND s.through_seq>=e.seq))",
        )
        .bind(&evidence)
        .fetch_one(&mut *txn)
        .await?;
        let mut summary = None;
        let (processed, error) = match result {
            _ if !fresh => (false, None),
            Ok(value) => {
                if fresh && !invalid {
                    if let Some(output) = consolidation {
                        Self::apply_consolidation(&mut txn, &claim, output, now_ms, claim.direct)
                            .await?;
                    }
                    summary = value
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && s.len() <= 2048);
                }
                (true, None)
            }
            Err(_) if !fresh || invalid => (true, None),
            Err(_) => (false, Some("semantic_failed")),
        };
        if let Some(summary) = summary {
            sqlx::query("INSERT INTO memory_summaries(job_id,through_seq,actor,source_seqs,summary,updated_ms) VALUES(?,?,?,?,?,?)
                ON CONFLICT(job_id) DO UPDATE SET through_seq=excluded.through_seq,actor=excluded.actor,source_seqs=excluded.source_seqs,
                 summary=excluded.summary,updated_ms=excluded.updated_ms")
                .bind(claim.job_id).bind(claim.through_seq).bind(claim.actor).bind(evidence).bind(summary).bind(now_ms)
                .execute(&mut *txn).await?;
        }
        sqlx::query("UPDATE memory_jobs SET semantic_seq=CASE WHEN ?1 THEN max(semantic_seq,?2) ELSE semantic_seq END,
           attempts=CASE WHEN ?1 THEN 0 ELSE attempts END,lease_until_ms=0,lease_token=NULL,
           next_attempt_ms=CASE WHEN ?1 THEN 0 ELSE ?3+attempts*60000 END,last_error=?4 WHERE job_id=?5")
            .bind(processed).bind(claim.cursor).bind(now_ms).bind(error).bind(claim.job_id)
            .execute(&mut *txn).await?;
        txn.commit().await?;
        Ok(())
    }
}
