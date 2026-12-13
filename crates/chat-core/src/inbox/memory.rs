mod admin_catalog;
pub use admin_catalog::{AdminCatalogFilter, AdminMemoryCategory};
mod admin_library;
pub use admin_library::{
    AdminLibraryKind, AdminMemoryChange, AdminMemoryError, AdminMemoryFilter,
    AdminRelationshipChange, AdminRelationshipCreate,
};
mod association;
mod dynamic;
pub use dynamic::{DialogueGuidance, GuidanceError, GuidanceUpdate};
mod episodes;
mod group;
mod interaction;
mod labels;
pub use labels::{LabelMerge, MemoryLabel};
mod kira_relationships;
mod lookup;
pub use lookup::{GLOBAL_MEMORY_TARGET, GLOBAL_MEMORY_TOOL, GlobalMemoryQuery};
mod profile;
pub use episodes::Consolidation;
use interaction::PrivateInteraction;
mod follow_ups;
pub use follow_ups::{FollowUp, FollowUpIntent};

use super::Inbox;
use crate::{catalog::Scope, config::Budget, event::Event};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{FromRow, Row, SqliteConnection, sqlite::SqliteRow};

const DAY_MS: i64 = 86_400_000;
const MAX_TEXT: usize = 1024;
const MAX_TOPIC: usize = 96;
const LEASE_MS: i64 = 90_000;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryProposal {
    pub topic: String,
    pub value: String,
    #[serde(default)]
    pub share_with_linked_dm: bool,
    pub ttl_days: Option<u16>,
}

#[derive(Debug, Serialize)]
pub struct MemoryFact {
    pub fact_id: i64,
    pub topic: String,
    pub value: String,
    pub audience: String,
    pub source_seq: i64,
    pub valid_from_ms: i64,
    pub valid_until_ms: Option<i64>,
    pub ended_ms: Option<i64>,
    pub supersedes: Option<i64>,
    pub revision: i64,
}

#[derive(Debug, Serialize)]
pub struct MemoryJob {
    pub job_id: i64,
    pub through_seq: i64,
    pub processed_seq: i64,
    pub semantic_seq: i64,
    pub attempts: i64,
    pub next_attempt_ms: i64,
    pub lease_until_ms: i64,
    pub last_error: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryIdentity {
    pub scope: Scope,
    pub actor: String,
}

#[derive(Debug)]
pub struct MemorySummary {
    pub(crate) job_id: i64,
    pub(crate) through_seq: i64,
    pub text: String,
}

#[derive(Default)]
pub(crate) struct MemoryDependencies {
    pub(crate) admin_revision: i64,
    pub(crate) guidance: Option<i64>,
    pub(crate) observations: Vec<i64>,
    pub(crate) self_activity: Vec<i64>,
    pub(crate) global_events: Vec<i64>,
    pub(crate) recall_reason: Option<&'static str>,
    pub(crate) facts: Vec<i64>,
    pub(crate) summary: Option<(i64, i64)>,
    pub(crate) episodes: Vec<i64>,
}

#[derive(Debug)]
pub struct SemanticMemoryClaim {
    job_id: i64,
    through_seq: i64,
    cursor: i64,
    previous_cursor: i64,
    direct: bool,
    actor: String,
    token: String,
    interaction: Option<PrivateInteraction>,
    pub evidence: Vec<SemanticEvidence>,
    pub follow_ups: Vec<(i64, String)>,
    labels: Vec<(String, String, String)>,
    group_people: Vec<group::RelationshipPerson>,
}

impl SemanticMemoryClaim {
    pub fn model_input(&self) -> serde_json::Value {
        let mut input = serde_json::json!({"evidence": self.evidence, "open_follow_ups": self.follow_ups, "label_candidates": self.labels.iter().map(|(id,name,description)| serde_json::json!({"id":id,"name":name,"description":description})).collect::<Vec<_>>()});
        if !self.group_people.is_empty() {
            input["group_people"] = serde_json::json!(self.group_people);
        }
        if !self.direct {
            input["new_evidence_after"] = serde_json::json!(self.previous_cursor);
        }
        if let Some(interaction) = &self.interaction {
            input["private_interaction"] = serde_json::json!(interaction);
        }
        input
    }
}

#[derive(Debug, Serialize)]
pub struct SemanticEvidence {
    pub seq: i64,
    pub text: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    mentions_kira: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    group: Option<group::GroupEvidence>,
}

impl<'r> FromRow<'r, SqliteRow> for MemoryFact {
    fn from_row(row: &'r SqliteRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            fact_id: row.try_get("fact_id")?,
            topic: row.try_get("topic")?,
            value: row.try_get("value")?,
            audience: row.try_get("audience")?,
            source_seq: row.try_get("source_seq")?,
            valid_from_ms: row.try_get("valid_from_ms")?,
            valid_until_ms: row.try_get("valid_until_ms")?,
            ended_ms: row.try_get("ended_ms")?,
            supersedes: row.try_get("supersedes")?,
            revision: row.try_get("revision")?,
        })
    }
}

impl<'r> FromRow<'r, SqliteRow> for MemoryJob {
    fn from_row(row: &'r SqliteRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            job_id: row.try_get("job_id")?,
            through_seq: row.try_get("through_seq")?,
            processed_seq: row.try_get("processed_seq")?,
            semantic_seq: row.try_get("semantic_seq")?,
            attempts: row.try_get("attempts")?,
            next_attempt_ms: row.try_get("next_attempt_ms")?,
            lease_until_ms: row.try_get("lease_until_ms")?,
            last_error: row.try_get("last_error")?,
        })
    }
}

const FACT_FIELDS: &str = "f.fact_id,f.topic,f.value,f.audience,f.source_seq,f.valid_from_ms,f.valid_until_ms,f.ended_ms,f.supersedes,f.revision";
const SOURCE_LIVE: &str =
    "NOT EXISTS (SELECT 1 FROM invalidated_image_sources i WHERE i.seq=f.source_seq)";
const PRIVATE_ACTOR: &str = "
    (SELECT last.payload ->> '$.conversation_kind'='direct'
                  AND last.payload ->> '$.actor'=?4
       FROM events last
       WHERE last.client_id=?1 AND last.account=?2
          AND json_extract(last.payload,'$.conversation')=?3
          AND last.payload ->> '$.kind' IN ('message','message.edit')
       ORDER BY last.seq DESC LIMIT 1)
    AND (SELECT observed.payload ->> '$.conversation_kind'='direct'
       FROM events observed WHERE observed.client_id=?1 AND observed.account=?2
          AND json_extract(observed.payload,'$.conversation')=?3
          AND observed.payload ->> '$.conversation_kind' IS NOT NULL
          AND observed.payload ->> '$.kind' != 'host.contact'
       ORDER BY observed.seq DESC LIMIT 1)";
const JOB_FIELDS: &str = "job_id,through_seq,processed_seq,semantic_seq,attempts,next_attempt_ms,lease_until_ms,last_error";

fn evidence_text(content: &Value) -> Option<String> {
    content["text"]
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .map(str::to_owned)
        .or_else(|| {
            Some(
                content["parts"]
                    .as_array()?
                    .iter()
                    .take(8)
                    .filter(|p| p["type"] == "text")
                    .filter_map(|p| p["text"].as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
            )
        })
}

impl Inbox {
    pub(crate) async fn save_memory_fact(
        conn: &mut SqliteConnection,
        source_seq: i64,
        proposal: &MemoryProposal,
        now_ms: i64,
    ) -> Result<bool, sqlx::Error> {
        Self::save_scoped_memory_fact(conn, source_seq, proposal, now_ms, false).await
    }

    async fn save_scoped_memory_fact(
        conn: &mut SqliteConnection,
        source_seq: i64,
        proposal: &MemoryProposal,
        now_ms: i64,
        group: bool,
    ) -> Result<bool, sqlx::Error> {
        let topic = proposal.topic.trim();
        let value = proposal.value.trim();
        if topic.is_empty()
            || topic.len() > MAX_TOPIC
            || value.is_empty()
            || value.len() > MAX_TEXT
            || proposal
                .ttl_days
                .is_some_and(|days| !(1..=365).contains(&days))
        {
            return Ok(false);
        }
        let key = topic
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        if key.len() > MAX_TOPIC
            || (group
                && (proposal.share_with_linked_dm
                    || (key.starts_with("dialogue.") && key != "dialogue.address")))
            || (key.starts_with("dialogue.")
                && !profile::valid_profile_value(&key, value, proposal.share_with_linked_dm))
        {
            return Ok(false);
        }
        let Some((client, account, conversation, actor)) = sqlx::query_as::<_, (String, String, String, String)>(
            "SELECT e.client_id,e.account,e.payload ->> '$.conversation',e.payload ->> '$.actor' FROM events e
             WHERE e.seq=?1 AND e.payload ->> '$.conversation_kind'=CASE WHEN ?3 THEN 'group' ELSE 'direct' END
               AND e.payload ->> '$.kind' IN ('message','message.edit')
               AND NOT EXISTS (SELECT 1 FROM invalidated_image_sources i WHERE i.seq=e.seq)
               AND (CASE WHEN ?3 THEN EXISTS (
                   SELECT 1 FROM eligible_group_familiarity g
                   WHERE (g.client_id,g.account,g.conversation,g.actor)
                     =(e.client_id,e.account,e.payload ->> '$.conversation',e.payload ->> '$.actor')
                   UNION ALL SELECT 1 FROM account_familiar_actors known
                   WHERE (known.client_id,known.account,known.actor)
                     =(e.client_id,e.account,e.payload ->> '$.actor')
                   UNION ALL SELECT 1 FROM (
                       SELECT coalesce(
                         (SELECT person_id FROM memory_identities WHERE (client_id,account,conversation,actor)
                            =(e.client_id,e.account,e.payload ->> '$.conversation',e.payload ->> '$.actor')),
                         (SELECT person_id FROM account_actor_links WHERE (client_id,account,actor)
                            =(e.client_id,e.account,e.payload ->> '$.actor'))
                       ) AS person_id
                   ) identity WHERE EXISTS (SELECT 1 FROM familiar_people known WHERE known.person_id=identity.person_id)
                       OR EXISTS (SELECT 1 FROM account_familiar_people known WHERE known.person_id=identity.person_id)
               ) ELSE EXISTS (SELECT 1 FROM eligible_contact_relationships r
                   WHERE r.client_id=e.client_id AND r.account=e.account
                     AND r.conversation=e.payload ->> '$.conversation' AND r.actor=e.payload ->> '$.actor') END)
               AND NOT EXISTS (SELECT 1 FROM memory_suppressions s WHERE s.client_id=e.client_id
                   AND s.account=e.account AND s.conversation=e.payload ->> '$.conversation'
                   AND s.actor=e.payload ->> '$.actor' AND s.topic_key=?2 AND s.through_seq>=e.seq)",
        ).bind(source_seq).bind(&key).bind(group).fetch_optional(&mut *conn).await? else {
            return Ok(false);
        };
        let current = sqlx::query_as::<_, (i64, i64, i64)>(
            "SELECT fact_id,revision,source_seq FROM memory_facts WHERE client_id=?1 AND account=?2
             AND conversation=?3 AND actor=?4 AND topic_key=?5 ORDER BY revision DESC LIMIT 1",
        )
        .bind(&client)
        .bind(&account)
        .bind(&conversation)
        .bind(&actor)
        .bind(&key)
        .fetch_optional(&mut *conn)
        .await?;
        if current.is_some_and(|(_, _, source)| source >= source_seq) {
            return Ok(false);
        }
        if let Some((id, _, _)) = current {
            sqlx::query(
                "UPDATE memory_facts SET ended_ms=?1 WHERE fact_id=?2 AND ended_ms IS NULL",
            )
            .bind(now_ms)
            .bind(id)
            .execute(&mut *conn)
            .await?;
        }
        sqlx::query("INSERT INTO memory_facts(source_seq,client_id,account,conversation,actor,topic,topic_key,value,
                      audience,valid_from_ms,valid_until_ms,supersedes,revision) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)")
            .bind(source_seq).bind(client).bind(account).bind(conversation).bind(actor)
            .bind(topic).bind(key).bind(value)
            .bind(if proposal.share_with_linked_dm {"linked_private"} else {"conversation"})
            .bind(now_ms).bind(proposal.ttl_days.map(|days| now_ms.saturating_add(i64::from(days)*DAY_MS)))
            .bind(current.map(|(id,_,_)| id)).bind(current.map_or(1, |(_,revision,_)| revision+1))
            .execute(conn).await?;
        Ok(true)
    }

    /// Call only after verifying the target is a private conversation.
    pub async fn recall_memory(
        &self,
        scope: &Scope,
        actor: &str,
        now_ms: i64,
    ) -> Result<Vec<MemoryFact>, sqlx::Error> {
        sqlx::query_as::<_, MemoryFact>(&format!(
            "WITH visible AS (SELECT {FACT_FIELDS},
                row_number() OVER (PARTITION BY topic_key ORDER BY f.source_seq DESC,f.fact_id DESC) AS position
                FROM memory_facts f
             WHERE {PRIVATE_ACTOR} AND NOT EXISTS (SELECT 1 FROM events source WHERE source.seq=f.source_seq
                  AND source.payload ->> '$.conversation_kind'='group') AND f.ended_ms IS NULL AND f.valid_from_ms<=?5
               AND f.topic_key NOT GLOB 'dialogue.*'
               AND (f.valid_until_ms IS NULL OR f.valid_until_ms>?5) AND {SOURCE_LIVE}
               AND ((f.client_id=?1 AND f.account=?2 AND f.conversation=?3 AND f.actor=?4)
                 OR (f.audience='linked_private' AND EXISTS (
                     SELECT 1 FROM memory_identities origin JOIN memory_identities target USING(person_id)
                     WHERE origin.client_id=f.client_id AND origin.account=f.account
                       AND origin.conversation=f.conversation AND origin.actor=f.actor
                       AND target.client_id=?1 AND target.account=?2 AND target.conversation=?3 AND target.actor=?4)))
             ) SELECT * FROM visible WHERE position=1 ORDER BY source_seq DESC,fact_id DESC LIMIT 3"
        )).bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation).bind(actor).bind(now_ms)
            .fetch_all(&self.0).await
    }

    pub async fn list_memories(
        &self,
        limit: u32,
        before: Option<i64>,
    ) -> Result<Vec<MemoryFact>, sqlx::Error> {
        sqlx::query_as(&format!("SELECT {FACT_FIELDS} FROM memory_facts f WHERE f.fact_id<?1 AND f.value<>'' AND {SOURCE_LIVE}
            ORDER BY f.fact_id DESC LIMIT ?2")).bind(before.unwrap_or(i64::MAX)).bind(limit.clamp(1,100))
            .fetch_all(&self.0).await
    }

    pub async fn forget_memory(&self, id: i64, now_ms: i64) -> Result<bool, sqlx::Error> {
        let mut txn = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let inserted = sqlx::query(
            "INSERT INTO memory_suppressions(client_id,account,conversation,actor,topic_key,through_seq)
             SELECT client_id,account,conversation,actor,topic_key,(SELECT max(seq) FROM events)
             FROM memory_facts WHERE fact_id=?1
             ON CONFLICT(client_id,account,conversation,actor,topic_key) DO UPDATE SET
                through_seq=max(memory_suppressions.through_seq,excluded.through_seq)",
        ).bind(id).execute(&mut *txn).await?.rows_affected();
        if inserted != 0 {
            sqlx::query("UPDATE memory_facts AS f SET value='',ended_ms=coalesce(ended_ms,?2)
             WHERE (client_id,account,conversation,actor,topic_key) =
                   (SELECT client_id,account,conversation,actor,topic_key FROM memory_facts WHERE fact_id=?1)")
                .bind(id).bind(now_ms).execute(&mut *txn).await?;
            sqlx::query("DELETE FROM memory_summaries WHERE job_id IN (
                 SELECT j.job_id FROM memory_jobs j JOIN memory_facts f USING(client_id,account,conversation)
                 WHERE f.fact_id=?1)").bind(id).execute(&mut *txn).await?;
        }
        txn.commit().await?;
        Ok(inserted != 0)
    }

    pub async fn link_memory_identity(
        &self,
        person_id: &str,
        identity: &MemoryIdentity,
    ) -> Result<bool, sqlx::Error> {
        if person_id.trim().is_empty() || person_id.len() > 128 {
            return Ok(false);
        }
        let scope = &identity.scope;
        let count = sqlx::query(
            "INSERT INTO memory_identities(client_id,account,conversation,actor,person_id)
             SELECT ?1,?2,?3,?4,?5 WHERE EXISTS (
               SELECT 1 FROM events e WHERE client_id=?1 AND account=?2 AND e.payload ->> '$.conversation'=?3
                AND e.payload ->> '$.actor'=?4 AND e.payload ->> '$.conversation_kind' IN ('direct','group')
                AND e.payload ->> '$.kind'='message'
                AND NOT EXISTS (SELECT 1 FROM invalidated_image_sources i WHERE i.seq=e.seq))
             ON CONFLICT(client_id,account,conversation,actor) DO UPDATE SET person_id=excluded.person_id",
        ).bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation).bind(&identity.actor).bind(person_id)
            .execute(&self.0).await?.rows_affected();
        Ok(count != 0)
    }

    pub async fn unlink_memory_identity(
        &self,
        identity: &MemoryIdentity,
    ) -> Result<bool, sqlx::Error> {
        let scope = &identity.scope;
        Ok(sqlx::query("DELETE FROM memory_identities WHERE client_id=?1 AND account=?2 AND conversation=?3 AND actor=?4")
            .bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation).bind(&identity.actor)
            .execute(&self.0).await?.rows_affected()!=0)
    }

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
                    AND e.payload ->> '$.conversation'=j.conversation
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

    pub async fn memory_summary(
        &self,
        scope: &Scope,
        actor: &str,
    ) -> Result<Option<MemorySummary>, sqlx::Error> {
        sqlx::query_as::<_, (i64, i64, String)>(&format!("SELECT m.job_id,m.through_seq,m.summary FROM memory_summaries m JOIN memory_jobs j USING(job_id)
             WHERE j.client_id=?1 AND j.account=?2 AND j.conversation=?3 AND m.actor=?4 AND {PRIVATE_ACTOR}
              AND NOT EXISTS (SELECT 1 FROM json_each(m.source_seqs) ids
                JOIN invalidated_image_sources i ON i.seq=ids.value)
              AND NOT EXISTS (SELECT 1 FROM memory_suppressions s
                WHERE s.client_id=?1 AND s.account=?2 AND s.conversation=?3 AND s.actor=?4
                AND EXISTS (SELECT 1 FROM json_each(m.source_seqs) ids WHERE ids.value<=s.through_seq))"))
            .bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation).bind(actor)
            .fetch_optional(&self.0).await
            .map(|row| row.map(|(job_id, through_seq, text)| MemorySummary {job_id, through_seq, text}))
    }
    pub(crate) async fn record_memory_dependencies(
        conn: &mut SqliteConnection,
        turn_id: i64,
        dependencies: &MemoryDependencies,
    ) -> Result<(), sqlx::Error> {
        if let Some(id) = dependencies.guidance {
            sqlx::query("INSERT OR IGNORE INTO turn_dialogue_guidance VALUES (?,?)")
                .bind(turn_id)
                .bind(id)
                .execute(&mut *conn)
                .await?;
        }
        for source in &dependencies.observations {
            sqlx::query("INSERT OR IGNORE INTO turn_recent_observations VALUES (?,?)")
                .bind(turn_id)
                .bind(source)
                .execute(&mut *conn)
                .await?;
        }
        for source in &dependencies.global_events {
            sqlx::query("INSERT OR IGNORE INTO turn_global_memory_sources VALUES (?,'event',?)")
                .bind(turn_id)
                .bind(source)
                .execute(&mut *conn)
                .await?;
        }
        if let Some(reason) = dependencies.recall_reason {
            sqlx::query("INSERT OR IGNORE INTO turn_experience(turn_id,reason) VALUES (?,?)")
                .bind(turn_id)
                .bind(reason)
                .execute(&mut *conn)
                .await?;
        }
        for activity in &dependencies.self_activity {
            sqlx::query("INSERT OR IGNORE INTO turn_self_activity_sources VALUES (?,?)")
                .bind(turn_id)
                .bind(activity)
                .execute(&mut *conn)
                .await?;
        }
        if !dependencies.facts.is_empty() || !dependencies.episodes.is_empty() {
            Self::record_admin_memory_snapshot(conn, turn_id, dependencies.admin_revision).await?;
        }
        for id in &dependencies.facts {
            sqlx::query("INSERT OR IGNORE INTO turn_memory_facts(turn_id,fact_id) VALUES(?1,?2)")
                .bind(turn_id)
                .bind(id)
                .execute(&mut *conn)
                .await?;
        }
        if let Some((job, through)) = dependencies.summary {
            sqlx::query("INSERT OR IGNORE INTO turn_memory_summaries(turn_id,job_id,through_seq) VALUES(?1,?2,?3)")
                .bind(turn_id).bind(job).bind(through).execute(&mut *conn).await?;
        }
        for id in &dependencies.episodes {
            sqlx::query("INSERT INTO turn_memory_episodes VALUES (?,?) ON CONFLICT DO NOTHING")
                .bind(turn_id)
                .bind(id)
                .execute(&mut *conn)
                .await?;
        }
        Ok(())
    }

    pub(crate) async fn has_invalid_memory(
        conn: &mut SqliteConnection,
        turn_id: i64,
    ) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM invalid_turn_memory WHERE turn_id=?1 UNION ALL SELECT 1 FROM invalid_turn_episodes WHERE turn_id=?1 UNION ALL SELECT 1 FROM invalid_turn_guidance WHERE turn_id=?1 UNION ALL SELECT 1 FROM invalid_turn_observations WHERE turn_id=?1 UNION ALL SELECT 1 FROM invalid_turn_global_memory WHERE turn_id=?1 UNION ALL SELECT 1 FROM invalid_turn_admin_memory WHERE turn_id=?1)")
            .bind(turn_id)
            .fetch_one(conn)
            .await
    }

    pub(crate) async fn turn_memory_invalidated(&self, turn_id: i64) -> Result<bool, sqlx::Error> {
        let mut conn = self.0.acquire().await?;
        Self::has_invalid_memory(&mut conn, turn_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn scope(room: &str) -> Scope {
        Scope {
            client_id: "client".into(),
            account: "bot".into(),
            conversation: room.into(),
        }
    }

    pub(super) async fn event(inbox: &Inbox, room: &str, actor: &str, id: &str) -> i64 {
        let event = serde_json::from_value(serde_json::json!({
            "account":"bot", "conversation":room, "actor":actor, "external_event_id":id,
            "kind":"message", "conversation_kind":"direct", "content":{"text":"A grounded fact."},
        }))
        .unwrap();
        inbox.publish("client", &event).await.unwrap().seq
    }

    async fn remember(inbox: &Inbox, seq: i64, value: &str) -> bool {
        let mut txn = inbox.0.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let saved = Inbox::save_memory_fact(
            &mut txn,
            seq,
            &MemoryProposal {
                topic: "work schedule".into(),
                value: value.into(),
                share_with_linked_dm: true,
                ttl_days: Some(2),
            },
            100,
        )
        .await
        .unwrap();
        txn.commit().await.unwrap();
        saved
    }

    #[tokio::test]
    async fn memory_requires_familiar_evidence_and_honors_correction_link_and_forget() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = Inbox::open(&dir.path().join("memory.db")).await.unwrap();
        let first = event(&inbox, "A", "a", "a0").await;
        assert!(!remember(&inbox, first, "night shift").await);
        sqlx::query("INSERT INTO contact_relationships(person_key,evidence_seq,reason,invited) VALUES('test',?1,'invited',1)")
            .bind(first).execute(&inbox.0).await.unwrap();
        assert!(remember(&inbox, first, "night shift").await);
        let second = event(&inbox, "A", "a", "a1").await;
        assert!(remember(&inbox, second, "day shift").await);
        assert!(!remember(&inbox, first, "night shift").await);
        assert_eq!(
            inbox.recall_memory(&scope("A"), "a", 101).await.unwrap()[0].value,
            "day shift"
        );
        let target = event(&inbox, "B", "a", "b0").await;
        assert!(
            inbox
                .recall_memory(&scope("B"), "a", 101)
                .await
                .unwrap()
                .is_empty()
        );
        let a = MemoryIdentity {
            scope: scope("A"),
            actor: "a".into(),
        };
        let b = MemoryIdentity {
            scope: scope("B"),
            actor: "a".into(),
        };
        assert!(inbox.link_memory_identity("known", &a).await.unwrap());
        assert!(inbox.link_memory_identity("known", &b).await.unwrap());
        let cross = inbox.recall_memory(&scope("B"), "a", 101).await.unwrap();
        assert_eq!(cross[0].revision, 2);
        assert_eq!(cross[0].source_seq, second);
        assert!(
            inbox
                .recall_memory(&scope("B"), "stranger", 101)
                .await
                .unwrap()
                .is_empty()
        );
        let mut txn = inbox.0.begin_with("BEGIN IMMEDIATE").await.unwrap();
        sqlx::query("UPDATE memory_facts SET valid_until_ms=NULL WHERE fact_id=?1")
            .bind(cross[0].fact_id)
            .execute(&mut *txn)
            .await
            .unwrap();
        sqlx::query("INSERT INTO turns(event_seq,outcome) VALUES(?1,'action_recorded')")
            .bind(target)
            .execute(&mut *txn)
            .await
            .unwrap();
        Inbox::record_memory_dependencies(
            &mut txn,
            target,
            &MemoryDependencies {
                admin_revision: 0,
                guidance: None,
                observations: Vec::new(),
                self_activity: Vec::new(),
                global_events: Vec::new(),
                recall_reason: None,
                facts: vec![cross[0].fact_id],
                summary: None,
                episodes: Vec::new(),
            },
        )
        .await
        .unwrap();
        txn.commit().await.unwrap();
        assert!(!inbox.turn_memory_invalidated(target).await.unwrap());
        assert!(inbox.unlink_memory_identity(&b).await.unwrap());
        assert!(inbox.turn_memory_invalidated(target).await.unwrap());
        assert!(
            inbox
                .recall_memory(&scope("B"), "a", 101)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(inbox.forget_memory(cross[0].fact_id, 102).await.unwrap());
        assert!(!remember(&inbox, second, "day shift").await);
        assert!(inbox.list_memories(20, None).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn due_followup_can_be_claimed_only_once_and_cannot_target_another_room() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = Inbox::open(&dir.path().join("follow.db")).await.unwrap();
        let first = event(&inbox, "A", "a", "a0").await;
        let elsewhere = event(&inbox, "B", "a", "b0").await;
        let mut txn = inbox.0.begin().await.unwrap();
        assert!(
            Inbox::save_follow_up(
                &mut txn,
                first,
                &FollowUpIntent {
                    topic: "interview".into(),
                    due_ms: 100,
                    expires_ms: 500
                },
                Some("manual"),
                90
            )
            .await
            .unwrap()
        );
        let id: i64 = sqlx::query_scalar("SELECT id FROM direct_follow_ups")
            .fetch_one(&mut *txn)
            .await
            .unwrap();
        assert!(
            !Inbox::complete_follow_up(&mut txn, elsewhere, id, 95)
                .await
                .unwrap()
        );
        sqlx::query("DELETE FROM pending_events WHERE seq=?1")
            .bind(first)
            .execute(&mut *txn)
            .await
            .unwrap();
        txn.commit().await.unwrap();
        let budget = Budget {
            total_cloud_calls_per_day: 5,
            proactive_cloud_calls_per_day: 1,
        };
        sqlx::query("INSERT INTO contact_preferences(person_key,muted) VALUES('manual',1)")
            .execute(&inbox.0)
            .await
            .unwrap();
        let person = format!("followup:{id}");
        assert!(
            !inbox
                .follow_up_available(&person, &scope("A"), 100)
                .await
                .unwrap()
        );
        assert!(
            inbox
                .claim_follow_up(id, 100, "test", &budget)
                .await
                .unwrap()
                .is_none()
        );
        sqlx::query("UPDATE contact_preferences SET muted=0 WHERE person_key='manual'")
            .execute(&inbox.0)
            .await
            .unwrap();
        assert!(inbox.due_follow_ups(99).await.unwrap().is_empty());
        assert_eq!(
            inbox.due_follow_ups(100).await.unwrap()[0].scope,
            scope("A")
        );
        assert!(
            inbox
                .claim_follow_up(id, 100, "test", &budget)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            inbox
                .claim_follow_up(id, 101, "test", &budget)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            !inbox
                .follow_up_available(&format!("followup:{id}"), &scope("B"), 101)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn idle_jobs_are_durable_and_semantic_outputs_with_withdrawn_sources_are_discarded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("job.db");
        let inbox = Inbox::open(&path).await.unwrap();
        let source = event(&inbox, "A", "a", "a0").await;
        sqlx::query("INSERT INTO contact_relationships(person_key,evidence_seq,reason,invited) VALUES('test',?1,'invited',1)")
            .bind(source).execute(&inbox.0).await.unwrap();
        sqlx::query("INSERT INTO turns(event_seq,outcome) VALUES(?1,'silent')")
            .bind(source)
            .execute(&inbox.0)
            .await
            .unwrap();
        sqlx::query("INSERT INTO turn_events(turn_id,event_seq) VALUES(?1,?1)")
            .bind(source)
            .execute(&inbox.0)
            .await
            .unwrap();
        assert!(inbox.run_local_maintenance(100).await.unwrap());
        drop(inbox);
        let inbox = Inbox::open(&path).await.unwrap();
        assert!(!inbox.run_local_maintenance(101).await.unwrap());
        let budget = Budget {
            total_cloud_calls_per_day: 3,
            proactive_cloud_calls_per_day: 1,
        };
        assert!(
            inbox
                .claim_semantic_memory(102, "test", &budget, 0)
                .await
                .unwrap()
                .is_none()
        );
        let claim = inbox
            .claim_semantic_memory(102, "test", &budget, 1)
            .await
            .unwrap()
            .unwrap();
        let revoke = serde_json::from_value(serde_json::json!({
            "account":"bot","conversation":"A","actor":"a","external_event_id":"a1",
            "kind":"message.retract","conversation_kind":"direct","relates_to":"a0","content":{}
        }))
        .unwrap();
        inbox.publish("client", &revoke).await.unwrap();
        inbox
            .complete_semantic_memory(claim, 103, Ok(Some("proposal")))
            .await
            .unwrap();
        assert!(
            inbox
                .memory_summary(&scope("A"), "a")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            inbox
                .claim_semantic_memory(104, "test", &budget, 1)
                .await
                .unwrap()
                .is_none()
        );
    }
}
