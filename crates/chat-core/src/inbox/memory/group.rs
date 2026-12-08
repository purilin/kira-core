use super::{Inbox, MemoryDependencies, SemanticEvidence};
use crate::{
    catalog::Scope,
    context::HistoryItem,
    event::{ConversationKind, Event, bounded_description},
    inbox::PendingEvent,
};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::SqliteConnection;
use std::collections::BTreeMap;

pub(super) fn mentions_kira(event: &Event) -> bool {
    event.content["parts"]
        .as_array()
        .into_iter()
        .flatten()
        .take(32)
        .any(|part| part["type"] == "mention" && part["actor"].as_str() == Some(&event.account))
}

pub(super) fn mentions(event: &Event) -> Vec<String> {
    event.content["parts"]
        .as_array()
        .into_iter()
        .flatten()
        .take(32)
        .filter(|part| part["type"] == "mention")
        .filter_map(|part| part["actor"].as_str())
        .filter(|actor| !actor.is_empty() && actor.len() <= 256 && *actor != event.account)
        .map(str::to_owned)
        .collect()
}

async fn quoted_speaker(
    conn: &mut SqliteConnection,
    scope: &Scope,
    event: &Event,
    before: i64,
) -> Result<Option<(String, Option<String>)>, sqlx::Error> {
    let Some(reference) = event.content["reply_to"]
        .as_str()
        .or(event
            .conversation_options
            .relates_to
            .as_deref()
            .filter(|_| event.kind == "message"))
        .filter(|reference| !reference.is_empty() && reference.len() <= 256)
    else {
        return Ok(None);
    };
    sqlx::query_as(
        "SELECT m.actor, e.payload ->> '$.actor_name' FROM group_person_messages m JOIN events e USING(seq)
         WHERE m.client_id=?1 AND m.account=?2 AND m.conversation=?3 AND m.external_id=?4 AND m.seq<?5",
    )
    .bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation)
    .bind(reference).bind(before).fetch_optional(conn).await
}

#[derive(Debug, Serialize)]
pub(super) struct GroupEvidence {
    pub(super) actor: String,
    pub(super) name: Option<String>,
    pub(super) mentions: Vec<String>,
    pub(super) quoted_actor: Option<String>,
    pub(super) mutual_days: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    delivered_reply: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct RelationshipPerson {
    pub actor: String,
    pub name: String,
    #[serde(skip)]
    pub seq: i64,
}

pub(super) async fn relationship_people(
    conn: &mut SqliteConnection,
    scope: &Scope,
    through: i64,
) -> Result<Vec<RelationshipPerson>, sqlx::Error> {
    let rows: Vec<(String, String, i64)> = sqlx::query_as(
        "WITH recent AS (
            SELECT e.seq FROM events e
            WHERE e.client_id=?1 AND e.account=?2 AND json_extract(e.payload,'$.conversation')=?3
              AND e.seq<=?4 ORDER BY e.seq DESC LIMIT 128
         ), names AS (
            SELECT m.actor,substr(trim(e.payload ->> '$.actor_name'),1,96) AS name,m.seq,
                   row_number() OVER (PARTITION BY m.actor ORDER BY m.seq DESC) AS position
            FROM recent JOIN group_person_messages m USING(seq) JOIN events e USING(seq)
            WHERE length(trim(e.payload ->> '$.actor_name'))>=2 AND m.actor<>?2
         )
         SELECT actor,name,seq FROM names WHERE position=1 ORDER BY seq DESC LIMIT 24",
    )
    .bind(&scope.client_id)
    .bind(&scope.account)
    .bind(&scope.conversation)
    .bind(through)
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(actor, name, seq)| RelationshipPerson { actor, name, seq })
        .collect())
}

pub(super) async fn prior_relationship_evidence(
    conn: &mut SqliteConnection,
    scope: &Scope,
    cursor: i64,
    now_ms: i64,
    limit: usize,
) -> Result<Vec<(SemanticEvidence, Event)>, sqlx::Error> {
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT m.seq,e.payload FROM group_person_messages m JOIN events e USING(seq)
         WHERE m.client_id=?1 AND m.account=?2 AND m.conversation=?3 AND m.seq<=?4
           AND e.received_ms>=?5 ORDER BY m.seq DESC LIMIT ?6",
    )
    .bind(&scope.client_id)
    .bind(&scope.account)
    .bind(&scope.conversation)
    .bind(cursor)
    .bind(now_ms - 7 * super::DAY_MS)
    .bind(limit as i64)
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(seq, payload)| {
            let event: Event = serde_json::from_str(&payload).ok()?;
            let text = super::evidence_text(&event.content)?;
            let text = &text[..text.floor_char_boundary(text.len().min(super::MAX_TEXT))];
            (!text.trim().is_empty()).then(|| {
                (
                    SemanticEvidence {
                        seq,
                        text: text.into(),
                        group: None,
                        mentions_kira: mentions_kira(&event),
                    },
                    event,
                )
            })
        })
        .collect())
}

pub(super) async fn group_evidence(
    conn: &mut SqliteConnection,
    scope: &Scope,
    event: &Event,
    entry: &mut SemanticEvidence,
) -> Result<(), sqlx::Error> {
    let days: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT utc_day) FROM group_reply_days
         WHERE client_id=?1 AND account=?2 AND conversation=?3 AND actor=?4 AND seq<=?5",
    )
    .bind(&scope.client_id)
    .bind(&scope.account)
    .bind(&scope.conversation)
    .bind(&event.actor)
    .bind(entry.seq)
    .fetch_one(&mut *conn)
    .await?;
    let delivered_reply = sqlx::query_scalar(
        "SELECT substr(trim(a.payload ->> '$.text'),1,160)
         FROM group_reply_days r JOIN actions a USING(action_id)
         WHERE r.seq=?1 AND length(trim(a.payload ->> '$.text'))>0
         ORDER BY a.step_no,a.ordinal LIMIT 1",
    )
    .bind(entry.seq)
    .fetch_optional(&mut *conn)
    .await?;
    entry.group = Some(GroupEvidence {
        actor: event.actor.clone(),
        name: event
            .conversation_options
            .actor_name
            .as_deref()
            .map(|name| name.chars().take(96).collect()),
        mentions: mentions(event),
        quoted_actor: quoted_speaker(conn, scope, event, entry.seq)
            .await?
            .map(|(actor, _)| actor),
        mutual_days: days,
        delivered_reply,
    });
    Ok(())
}

#[derive(Default)]
struct Participant {
    name: Option<String>,
    spoke: bool,
}

impl Inbox {
    pub(crate) async fn group_people_context(
        &self,
        scope: &Scope,
        batch: &[PendingEvent],
        now: i64,
        deps: &mut MemoryDependencies,
    ) -> Result<Vec<HistoryItem>, sqlx::Error> {
        if batch.is_empty()
            || !batch.iter().all(|item| {
                item.event.conversation_options.conversation_kind == Some(ConversationKind::Group)
            })
        {
            return Ok(vec![]);
        }
        let mut people = BTreeMap::<String, Participant>::new();
        let mut order = Vec::new();
        let mut quotes = Vec::new();
        let mut conn = self.0.acquire().await?;
        for item in batch {
            let event = &item.event;
            if event.is_conversational_event() || event.kind == "message.edit" {
                let person = people.entry(event.actor.clone()).or_default();
                if !person.spoke {
                    order.push(event.actor.clone());
                }
                person.spoke = true;
                if event.conversation_options.actor_name.is_some() {
                    person.name = event.conversation_options.actor_name.clone();
                }
            }
        }
        for item in batch
            .iter()
            .filter(|item| item.event.is_conversational_event())
        {
            let event = &item.event;
            if let Some((actor, name)) = quoted_speaker(&mut conn, scope, event, item.seq).await? {
                if quotes.len() < 12 {
                    quotes.push(json!({"event_id":event.external_event_id,"quotes_actor":actor}));
                }
                if !people.contains_key(&actor) && order.len() < 12 {
                    order.push(actor.clone());
                    people.insert(actor, Participant { name, spoke: false });
                }
            }
            for actor in mentions(event) {
                if !people.contains_key(&actor) && order.len() < 12 {
                    order.push(actor.clone());
                    people.insert(actor, Participant::default());
                }
            }
        }
        order.truncate(12);
        if order.is_empty() {
            return Ok(vec![]);
        }
        let actors = json!(order).to_string();
        let known: Vec<(String, Option<String>, Option<String>, bool)> = sqlx::query_as(
            "SELECT actor.value, coalesce(identity.person_id,account_identity.person_id) AS person_id,
                 (SELECT e.payload ->> '$.actor_name' FROM group_person_messages m JOIN events e USING(seq)
                  WHERE m.client_id=?1 AND m.account=?2 AND m.conversation=?3 AND m.actor=actor.value
                    AND e.payload ->> '$.actor_name' IS NOT NULL ORDER BY m.seq DESC LIMIT 1),
                 (EXISTS (SELECT 1 FROM familiar_people known
                    WHERE known.person_id=coalesce(identity.person_id,account_identity.person_id))
                  OR EXISTS (SELECT 1 FROM account_familiar_people known
                    WHERE known.person_id=coalesce(identity.person_id,account_identity.person_id))
                  OR EXISTS (SELECT 1 FROM account_familiar_actors known
                    WHERE (known.client_id,known.account,known.actor)=(?1,?2,actor.value))
                  OR EXISTS (SELECT 1 FROM eligible_group_familiarity r
                    WHERE (r.client_id,r.account,r.conversation,r.actor)=(?1,?2,?3,actor.value)))
             FROM json_each(?4) actor LEFT JOIN memory_identities identity
               ON (identity.client_id,identity.account,identity.conversation,identity.actor)=(?1,?2,?3,actor.value)
             LEFT JOIN account_actor_links account_identity
               ON (account_identity.client_id,account_identity.account,account_identity.actor)=(?1,?2,actor.value)",
        ).bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation)
            .bind(&actors).fetch_all(&mut *conn).await?;
        let query = batch
            .iter()
            .filter_map(|item| super::evidence_text(&item.event.content))
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        let speakers = json!(
            order
                .iter()
                .filter(|actor| people[*actor].spoke)
                .collect::<Vec<_>>()
        )
        .to_string();
        let facts: Vec<(i64, String, String, String)> = sqlx::query_as(
            "SELECT f.fact_id,f.actor,f.topic,f.value FROM memory_facts f
             JOIN group_person_messages source ON source.seq=f.source_seq
             WHERE f.client_id=?1 AND f.account=?2 AND f.conversation=?3 AND f.audience='conversation'
               AND f.actor IN (SELECT value FROM json_each(?4))
               AND f.value<>'' AND f.ended_ms IS NULL AND f.valid_from_ms<=?5
               AND (f.valid_until_ms IS NULL OR f.valid_until_ms>?5)
               AND (f.topic_key='dialogue.address' OR instr(?6,replace(f.topic_key,'interest: ',''))>0
                    OR instr(?6,lower(f.value))>0)
             ORDER BY (f.topic_key='dialogue.address') DESC, f.source_seq DESC LIMIT 24",
        ).bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation)
            .bind(&speakers).bind(now).bind(query).fetch_all(&mut *conn).await?;
        let kira_relationships =
            Self::kira_relationship_context(&mut conn, scope, &actors, true, deps).await?;
        let mut participants = Vec::new();
        let mut bytes_left = 900usize;
        for (actor, person, last_name, familiar) in known {
            let participant = &people[&actor];
            let name = participant.name.as_ref().or(last_name.as_ref());
            let mut notes = Vec::new();
            if familiar {
                for (id, _, topic, value) in facts
                    .iter()
                    .filter(|(_, owner, _, _)| owner == &actor)
                    .take(2)
                {
                    let note = json!({"topic":topic,"value":value});
                    let bytes = note.to_string().len();
                    if bytes <= bytes_left {
                        bytes_left -= bytes;
                        deps.facts.push(*id);
                        notes.push(note);
                    }
                }
            }
            let name = name.map(|name| json!(name));
            participants.push(json!({"actor":actor,"name":name.as_ref().and_then(|name| bounded_description(name,96)),
                "person_id":person,"spoke":participant.spoke,"familiar":familiar,"notes":notes,
                "relationship_to_kira":kira_relationships.get(&actor)}));
        }
        let edges: Vec<(i64, String, String, String, String)> = sqlx::query_as(
            "SELECT r.episode_id,r.actor,r.peer,r.relation,r.confidence FROM memory_relationship_edges r
             JOIN live_memory_episodes e ON e.id=r.episode_id JOIN memory_jobs j ON j.job_id=r.job_id
             JOIN group_person_messages source ON source.seq=r.source_seq
             WHERE j.client_id=?1 AND j.account=?2 AND j.conversation=?3
               AND r.actor IN (SELECT value FROM json_each(?4)) AND r.peer IN (SELECT value FROM json_each(?5))
               AND r.ended_at_seq IS NULL AND NOT r.retired_by_admin
             ORDER BY (r.confidence='confirmed') DESC,r.source_seq DESC LIMIT 2",
        ).bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation)
            .bind(&speakers).bind(&actors).fetch_all(&mut *conn).await?;
        let reported: Vec<_> = edges
            .into_iter()
            .map(|(episode, actor, peer, relation, confidence)| {
                deps.episodes.push(episode);
                json!({"reported_by":actor,"about":peer,"relation":relation,"confidence":confidence})
            })
            .collect();
        let content: Value = json!({"participants":participants,"quotes":quotes,"reported_relationships":reported,
            "usage":"Use current actor IDs to attribute each message. Familiarity, relationship_to_kira and notes can guide tone. A missing relationship is unknown. Do not assume a closer relationship than the evidence supports. Confirmed means a person stated it or an operator verified it. Inferred means a tentative impression. Use it only as context and avoid stating it as fact. Bring up personal details only when useful in this room. If replying to a specific message and the reference helps, include its event ID as reply_to on message_send."});
        Ok(vec![HistoryItem {
            role: "group_participants",
            content,
        }])
    }
}

#[cfg(test)]
#[path = "group_tests.rs"]
mod tests;
