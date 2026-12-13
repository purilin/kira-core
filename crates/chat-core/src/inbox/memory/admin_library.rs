//! Management access to stored memory and its provenance. This API is separate from model tools.

use super::{Inbox, profile::valid_profile_value};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdminLibraryKind {
    #[default]
    Episode,
    Fact,
    History,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AdminMemoryFilter {
    pub kind: AdminLibraryKind,
    pub platform: Option<String>,
    pub account: Option<String>,
    pub conversation: Option<String>,
    pub query: Option<String>,
    pub cursor: Option<i64>,
    pub limit: Option<u32>,
}

impl AdminMemoryFilter {
    pub fn valid(&self) -> bool {
        [
            &self.platform,
            &self.account,
            &self.conversation,
            &self.query,
        ]
        .into_iter()
        .flatten()
        .all(|value| value.len() <= 256)
    }

    fn limit(&self) -> i64 {
        i64::from(self.limit.unwrap_or(30).clamp(1, 100))
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AdminMemoryChange {
    Fact {
        expected_revision: i64,
        value: String,
    },
    Episode {
        expected_revision: i64,
        topic: String,
        summary: String,
        importance: u8,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdminRelationshipChange {
    pub expected_revision: i64,
    pub peer: Option<String>,
    pub relation: Option<String>,
    #[serde(default)]
    pub retire: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdminRelationshipCreate {
    pub episode_id: i64,
    pub peer: String,
    pub relation: String,
}

#[derive(Debug)]
pub enum AdminMemoryError {
    Invalid,
    NotFound,
    Conflict,
    Storage(sqlx::Error),
}

impl From<sqlx::Error> for AdminMemoryError {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

type ScopeRow = (String, String, String, String, i64, Option<String>, bool);
type LibraryRow = (
    i64,
    String,
    String,
    String,
    String,
    String,
    String,
    i64,
    String,
    i64,
    Option<i64>,
);
#[derive(serde::Serialize)]
struct EdgeRow {
    id: i64,
    episode_id: Option<i64>,
    with_kira: bool,
    source_seq: i64,
    platform: String,
    account: String,
    conversation: String,
    actor: String,
    peer: String,
    relation: String,
    confidence: String,
    client_id: String,
    revision: i64,
    group_room: bool,
    account_actor: bool,
    actor_name: Option<String>,
    peer_name: Option<String>,
    actor_person: Option<String>,
    peer_person: Option<String>,
}
impl sqlx::FromRow<'_, SqliteRow> for EdgeRow {
    fn from_row(row: &SqliteRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            id: row.try_get("id")?,
            episode_id: row.try_get("episode_id")?,
            with_kira: row.try_get("with_kira")?,
            source_seq: row.try_get("source_seq")?,
            platform: row.try_get("platform")?,
            account: row.try_get("account")?,
            conversation: row.try_get("conversation")?,
            actor: row.try_get("actor")?,
            peer: row.try_get("peer")?,
            relation: row.try_get("relation")?,
            confidence: row.try_get("confidence")?,
            client_id: row.try_get("client_id")?,
            revision: row.try_get("revision")?,
            group_room: row.try_get("group_room")?,
            account_actor: row.try_get("account_actor")?,
            actor_name: row.try_get("actor_name")?,
            peer_name: row.try_get("peer_name")?,
            actor_person: row.try_get("actor_person")?,
            peer_person: row.try_get("peer_person")?,
        })
    }
}

impl Inbox {
    pub async fn admin_memory_scopes(&self) -> Result<Value, sqlx::Error> {
        self.admin_memory_scopes_page(None).await
    }

    pub async fn admin_memory_scopes_page(
        &self,
        cursor: Option<i64>,
    ) -> Result<Value, sqlx::Error> {
        let entries: Vec<ScopeRow> = sqlx::query_as(
            "SELECT s.client_id,coalesce(c.label,s.client_id),s.account,s.conversation,
                    s.last_seq,e.payload ->> '$.conversation_title',b.client_id IS NOT NULL
             FROM conversation_scopes s CROSS JOIN events e ON e.seq=s.last_seq
             LEFT JOIN clients c ON c.id=s.client_id
             LEFT JOIN blocked_conversations b ON b.client_id=s.client_id AND b.account=s.account
                 AND b.conversation=s.conversation
             WHERE s.last_seq<=coalesce(?1-1,9223372036854775807)
             ORDER BY s.last_seq DESC LIMIT 301",
        )
        .bind(cursor)
        .fetch_all(&self.0)
        .await?;
        let next = (entries.len() > 300).then(|| entries[299].4);
        Ok(
            json!({"items": entries.into_iter().take(300).map(|(client,platform,account,conversation,_,title,blocked)|
            json!({"client_id":client,"platform":platform,"account":account,"conversation":conversation,"title":title,"blocked":blocked})).collect::<Vec<_>>(), "next_cursor":next }),
        )
    }

    pub async fn admin_memory_library(
        &self,
        filter: &AdminMemoryFilter,
    ) -> Result<Value, sqlx::Error> {
        let (kind, source) = match filter.kind {
            AdminLibraryKind::Episode => ("episode",
                "SELECT l.id,j.client_id,j.account,j.conversation,l.actor,l.topic,l.summary,l.created_ms,
                    l.source_seqs,l.operator_revision,l.importance,NULL
                 FROM live_memory_episodes l JOIN memory_jobs j USING(job_id)"),
            AdminLibraryKind::Fact => ("fact",
                "SELECT f.fact_id,f.client_id,f.account,f.conversation,f.actor,f.topic,f.value,
                    f.valid_from_ms,json_array(f.source_seq),f.operator_revision,NULL,NULL
                 FROM memory_facts f CROSS JOIN searchable_memory_events e ON e.seq=f.source_seq
                 WHERE f.value<>'' AND f.ended_ms IS NULL
                   AND (f.valid_until_ms IS NULL OR f.valid_until_ms>CAST(unixepoch('subsec')*1000 AS INTEGER))"),
            AdminLibraryKind::History => ("history",
                "SELECT e.seq,e.client_id,e.account,json_extract(e.payload,'$.conversation'),
                    coalesce(e.payload ->> '$.actor_name',e.payload ->> '$.actor'),
                    e.payload ->> '$.kind',
                    coalesce(CASE WHEN json_type(e.payload,'$.content.parts')='array' THEN (SELECT group_concat(CASE WHEN part.type='object' THEN
                        CASE WHEN part.value ->> 'type'='text' THEN part.value ->> 'text' END END,' ')
                        FROM json_each(e.payload,'$.content.parts') part WHERE part.key<32) END,
                        e.payload ->> '$.content.text',e.payload ->> '$.content.summary',''),
                    e.received_ms,json_array(e.seq),0,NULL,e.payload
                 FROM searchable_memory_events e
                 WHERE e.payload ->> '$.kind' IN ('message','message.edit','interaction')"),
        };
        let mut predicates = String::new();
        // The library searches "kind body". An exact phrase without a space
        // must occur wholly in the body unless it matches a kind itself.
        let mut pattern = None;
        if matches!(filter.kind, AdminLibraryKind::History)
            && let Some(term) = filter.query.as_deref()
            && !term.contains(' ')
            && !term.is_empty()
        {
            let lower = term.to_ascii_lowercase();
            if !["message.edit", "interaction"]
                .iter()
                .any(|kind| kind.contains(&lower))
            {
                pattern = super::lookup::trigrams(&lower);
                if pattern.is_some() {
                    predicates.push_str(" AND e.id IN (SELECT rowid FROM history_fts WHERE rowid>0 AND history_fts MATCH ?6)");
                } else {
                    // Avoid materializing all matches for common 1–2 character
                    // terms. Escaped JSON still needs the decoded comparison.
                    predicates.push_str(
                        " AND (instr(lower(e.raw),lower(?5))>0 OR instr(e.raw,char(92))>0)",
                    );
                }
            }
        }
        // Keep the expression index usable. Both client IDs and display labels
        // are accepted by this endpoint, including non-unique display labels.
        for (present, clause) in [
            (filter.cursor.is_some(), " AND e.id<?1"),
            (
                filter.platform.is_some(),
                " AND e.client IN (SELECT ?2 UNION SELECT id FROM clients WHERE label=?2)",
            ),
            (filter.account.is_some(), " AND e.account=?3"),
            (filter.conversation.is_some(), " AND e.room=?4"),
            (
                filter.query.is_some(),
                " AND instr(lower(e.topic || ' ' || e.body),lower(?5))>0",
            ),
        ] {
            if present {
                predicates.push_str(clause);
            }
        }
        let rows: Vec<LibraryRow> = sqlx::query_as(&format!(
            "WITH entries(id,client,account,room,actor,topic,body,at,sources,revision,importance,raw) AS ({source})
             SELECT e.id,coalesce(c.label,e.client),e.account,e.room,e.actor,e.topic,substr(e.body,1,1400),
                    e.at,e.sources,e.revision,e.importance
             FROM entries e LEFT JOIN clients c ON c.id=e.client
             WHERE 1 {predicates} AND trim(e.body)<>''
             ORDER BY e.id DESC LIMIT ?7"
        )).bind(filter.cursor).bind(&filter.platform).bind(&filter.account).bind(&filter.conversation)
            .bind(&filter.query).bind(pattern).bind(filter.limit()+1).fetch_all(&self.0).await?;
        let limit = filter.limit() as usize;
        let next = (rows.len() > limit).then(|| rows[limit - 1].0);
        let mut items = Vec::new();
        for (
            id,
            platform,
            account,
            conversation,
            actor,
            topic,
            value,
            time_ms,
            sources,
            revision,
            importance,
        ) in rows.into_iter().take(limit)
        {
            let sources: Vec<i64> =
                serde_json::from_str(&sources).map_err(|err| sqlx::Error::Decode(Box::new(err)))?;
            items.push(json!({"id":id,"kind":kind,"platform":platform,"account":account,"conversation":conversation,
                "actor":actor,"topic":topic,"value":value,"time_ms":time_ms,"source_seqs":sources,
                "revision":revision,"importance":importance}));
        }
        if matches!(filter.kind, AdminLibraryKind::History) && !items.is_empty() {
            let ids: Vec<i64> = items
                .iter()
                .filter_map(|item| item["id"].as_i64())
                .collect();
            let replies: Vec<(i64, String)> = sqlx::query_as(
                "SELECT event_seq,substr(a.payload ->> '$.text',1,1024) FROM actions a
                 CROSS JOIN events e ON e.seq=a.event_seq
                 WHERE a.event_seq IN (SELECT value FROM json_each(?1)) AND a.status='succeeded'
                   AND a.payload ->> '$.tool' IS NULL AND json_type(a.payload,'$.text')='text'
                   AND a.payload ->> '$.client_id'=e.client_id AND a.payload ->> '$.account'=e.account
                   AND a.payload ->> '$.conversation'=json_extract(e.payload,'$.conversation')
                 ORDER BY a.action_id LIMIT 300"
            ).bind(json!(ids).to_string()).fetch_all(&self.0).await?;
            for item in &mut items {
                let id = item["id"].as_i64();
                item["replies"] = json!(
                    replies
                        .iter()
                        .filter(|(source, _)| Some(*source) == id)
                        .map(|(_, text)| text)
                        .take(8)
                        .collect::<Vec<_>>()
                );
            }
        }
        Ok(json!({"items":items,"next_cursor":next}))
    }

    pub(crate) async fn admin_memory_revision(&self) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar("SELECT coalesce(max(id),0) FROM memory_admin_edits")
            .fetch_one(&self.0)
            .await
    }

    pub(super) async fn record_admin_memory_snapshot(
        conn: &mut SqliteConnection,
        turn_id: i64,
        revision: i64,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO turn_memory_admin_snapshot VALUES (?,?) ON CONFLICT(turn_id)
             DO UPDATE SET revision=min(revision,excluded.revision)",
        )
        .bind(turn_id)
        .bind(revision)
        .execute(conn)
        .await?;
        Ok(())
    }

    pub async fn edit_admin_memory(
        &self,
        id: i64,
        change: &AdminMemoryChange,
    ) -> Result<i64, AdminMemoryError> {
        let mut tx = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let (kind, revision) = match change {
            AdminMemoryChange::Fact {
                expected_revision,
                value,
            } => {
                let value = value.trim();
                let Some((key, audience, revision)): Option<(String, String, i64)> =
                    sqlx::query_as(
                        "SELECT f.topic_key,f.audience,f.operator_revision FROM memory_facts f
                     JOIN searchable_memory_events e ON e.seq=f.source_seq
                     WHERE f.fact_id=? AND f.value<>'' AND f.ended_ms IS NULL",
                    )
                    .bind(id)
                    .fetch_optional(&mut *tx)
                    .await?
                else {
                    return Err(AdminMemoryError::NotFound);
                };
                if revision != *expected_revision {
                    return Err(AdminMemoryError::Conflict);
                }
                if value.is_empty()
                    || value.len() > 1024
                    || (key.starts_with("dialogue.")
                        && !valid_profile_value(&key, value, audience == "linked_private"))
                {
                    return Err(AdminMemoryError::Invalid);
                }
                sqlx::query("UPDATE memory_facts SET value=?,operator_revision=operator_revision+1 WHERE fact_id=?")
                    .bind(value).bind(id).execute(&mut *tx).await?;
                ("fact", revision)
            }
            AdminMemoryChange::Episode {
                expected_revision,
                topic,
                summary,
                importance,
            } => {
                let topic = topic.trim().to_lowercase();
                let summary = summary.trim();
                if topic.is_empty()
                    || topic.len() > 96
                    || summary.is_empty()
                    || summary.len() > 512
                    || !(1..=3).contains(importance)
                {
                    return Err(AdminMemoryError::Invalid);
                }
                let revision: Option<i64> = sqlx::query_scalar(
                    "SELECT operator_revision FROM live_memory_episodes WHERE id=?",
                )
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
                let revision = revision.ok_or(AdminMemoryError::NotFound)?;
                if revision != *expected_revision {
                    return Err(AdminMemoryError::Conflict);
                }
                let changed = sqlx::query(
                    "UPDATE memory_episodes AS source SET topic=?1,summary=?2,importance=?3,operator_revision=operator_revision+1
                     WHERE source.id=?4 AND NOT EXISTS (SELECT 1 FROM memory_episodes other
                      WHERE other.id<>source.id AND other.job_id=source.job_id AND other.actor=source.actor
                        AND other.source_seq=source.source_seq AND other.topic=?1)"
                ).bind(topic).bind(summary).bind(i64::from(*importance)).bind(id).execute(&mut *tx).await?;
                if changed.rows_affected() == 0 {
                    return Err(AdminMemoryError::Conflict);
                }
                ("episode", revision)
            }
        };
        record_edit(&mut tx, kind, id).await?;
        tx.commit().await?;
        Ok(revision + 1)
    }

    pub async fn admin_relationships(
        &self,
        filter: &AdminMemoryFilter,
    ) -> Result<Value, sqlx::Error> {
        let rows: Vec<EdgeRow> = sqlx::query_as(
            "WITH ranked_familiarity AS (
                SELECT f.*,row_number() OVER (
                    PARTITION BY client_id,account,conversation,actor
                    ORDER BY (confidence='confirmed') DESC,source_seq DESC
                ) AS priority
                FROM kira_familiarity f
                WHERE (?2 IS NULL OR account=?2) AND (?3 IS NULL OR conversation=?3)
             ), graph AS (
                SELECT r.id,r.episode_id,r.source_seq,j.client_id,j.account,j.conversation,
                       r.actor,r.peer,r.relation,r.confidence,r.operator_revision AS revision,
                       coalesce(source.payload ->> '$.conversation_kind'='group',false) AS group_room,
                       (r.peer='') AS with_kira
                FROM memory_relationship_edges r JOIN live_memory_episodes e ON e.id=r.episode_id
                CROSS JOIN events source ON source.seq=r.source_seq JOIN memory_jobs j ON j.job_id=r.job_id
                WHERE r.ended_at_seq IS NULL AND NOT r.retired_by_admin
                UNION ALL
                SELECT -f.source_seq,NULL,f.source_seq,f.client_id,f.account,f.conversation,
                       f.actor,'',f.relation,f.confidence,0,f.group_room,1
                FROM ranked_familiarity f
                WHERE f.priority=1 AND NOT EXISTS (
                    SELECT 1 FROM memory_jobs j
                    WHERE (j.client_id,j.account,j.conversation)=(f.client_id,f.account,f.conversation)
                      AND (EXISTS (SELECT 1 FROM memory_relationship_edges r JOIN live_memory_episodes e ON e.id=r.episode_id
                                   WHERE r.job_id=j.job_id AND r.actor=f.actor AND r.peer=''
                                     AND r.ended_at_seq IS NULL AND NOT r.retired_by_admin)
                           OR EXISTS (SELECT 1 FROM memory_relationship_overrides o
                                      WHERE o.job_id=j.job_id AND o.actor=f.actor AND o.peer=''))
                )
             )
             SELECT r.*,coalesce(c.label,r.client_id) AS platform,
                    source.payload ->> '$.actor_name' AS actor_name,
                    CASE WHEN r.with_kira THEN 'Kira' ELSE (
                      SELECT message.payload ->> '$.actor_name' FROM group_person_messages m
                      JOIN events message USING(seq) WHERE m.client_id=r.client_id AND m.account=r.account
                        AND m.conversation=r.conversation AND m.actor=r.peer
                        AND message.payload ->> '$.actor_name' IS NOT NULL ORDER BY m.seq DESC LIMIT 1)
                    END AS peer_name,
                    (scope.account IS NOT NULL) AS account_actor,
                    coalesce(owner.person_id,account_owner.person_id) AS actor_person,
                    coalesce(peer.person_id,account_peer.person_id) AS peer_person
             FROM graph r JOIN events source ON source.seq=r.source_seq
             LEFT JOIN clients c ON c.id=r.client_id
             LEFT JOIN account_actor_scopes scope ON (scope.client_id,scope.account)=(r.client_id,r.account)
             LEFT JOIN memory_identities owner ON (owner.client_id,owner.account,owner.conversation,owner.actor)
                    =(r.client_id,r.account,r.conversation,r.actor)
             LEFT JOIN memory_identities peer ON r.group_room AND NOT r.with_kira
                    AND (peer.client_id,peer.account,peer.conversation,peer.actor)
                    =(r.client_id,r.account,r.conversation,r.peer)
             LEFT JOIN account_actor_links account_owner
                    ON (account_owner.client_id,account_owner.account,account_owner.actor)=(r.client_id,r.account,r.actor)
             LEFT JOIN account_actor_links account_peer ON r.group_room AND NOT r.with_kira
                    AND (account_peer.client_id,account_peer.account,account_peer.actor)=(r.client_id,r.account,r.peer)
             WHERE (?1 IS NULL OR r.client_id=?1 OR c.label=?1)
               AND (?2 IS NULL OR r.account=?2)
               AND (?3 IS NULL OR r.conversation=?3)
               AND NOT EXISTS (
                   SELECT 1 FROM blocked_conversations b
                   WHERE (b.client_id,b.account,b.conversation)=(r.client_id,r.account,r.conversation))
               AND instr(lower(r.actor || ' ' || r.peer || ' ' || r.relation || ' ' ||
                     coalesce(actor_name,'') || ' ' || coalesce(peer_name,'') ||
                     CASE WHEN r.relation='familiar' THEN ' 熟人' WHEN r.relation='invited_contact' THEN ' 主动联系' ELSE '' END
                    ),lower(coalesce(?4,'')))>0
             ORDER BY r.source_seq DESC,r.id DESC LIMIT ?5"
        ).bind(&filter.platform).bind(&filter.account).bind(&filter.conversation).bind(&filter.query)
            .bind(filter.limit()+1).fetch_all(&self.0).await?;
        let limit = filter.limit() as usize;
        let truncated = rows.len() > limit;
        Ok(json!({"truncated":truncated,"items":rows.into_iter().take(limit).collect::<Vec<_>>()}))
    }

    pub async fn add_admin_relationship(
        &self,
        change: &AdminRelationshipCreate,
    ) -> Result<i64, AdminMemoryError> {
        let (peer, relation) = relationship_fields(&change.peer, &change.relation, false)?;
        let mut tx = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let Some((job, actor, source)): Option<(i64, String, i64)> = sqlx::query_as(
            "SELECT l.job_id,l.actor,l.source_seq FROM live_memory_episodes l JOIN events e ON e.seq=l.source_seq
             WHERE l.id=? AND l.actor<>'' AND e.payload ->> '$.conversation_kind'='direct'"
        ).bind(change.episode_id).fetch_optional(&mut *tx).await? else { return Err(AdminMemoryError::NotFound); };
        let id: Option<i64> = sqlx::query_scalar(
            "INSERT INTO memory_relationship_edges(job_id,actor,peer,relation,episode_id,source_seq,operator_revision)
             SELECT ?1,?2,?3,?4,?5,?6,1
             WHERE NOT EXISTS (SELECT 1 FROM memory_relationship_edges r WHERE r.job_id=?1 AND r.actor=?2
                AND r.peer=?3 AND r.ended_at_seq IS NULL AND NOT r.retired_by_admin)
             ON CONFLICT DO NOTHING RETURNING id"
        ).bind(job).bind(actor).bind(peer).bind(relation).bind(change.episode_id).bind(source)
            .fetch_optional(&mut *tx).await?;
        let id = id.ok_or(AdminMemoryError::Conflict)?;
        record_edit(&mut tx, "episode", change.episode_id).await?;
        tx.commit().await?;
        Ok(id)
    }

    pub async fn edit_admin_relationship(
        &self,
        id: i64,
        change: &AdminRelationshipChange,
    ) -> Result<i64, AdminMemoryError> {
        let mut tx = self.0.begin_with("BEGIN IMMEDIATE").await?;
        type EditableEdge = (i64, i64, String, String, bool, i64, String);
        let Some((episode, revision, original_peer, relation, group_room, job, actor)): Option<EditableEdge> =
            sqlx::query_as(
                "SELECT r.episode_id,r.operator_revision,r.peer,r.relation,
                    coalesce(source.payload ->> '$.conversation_kind'='group',false),r.job_id,r.actor
             FROM memory_relationship_edges r JOIN live_memory_episodes e ON e.id=r.episode_id
             JOIN events source ON source.seq=r.source_seq WHERE r.id=? AND r.ended_at_seq IS NULL AND NOT r.retired_by_admin",
            )
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
        else {
            return Err(AdminMemoryError::NotFound);
        };
        if revision != change.expected_revision {
            return Err(AdminMemoryError::Conflict);
        }
        let relation = change.relation.as_deref().unwrap_or(&relation);
        let (peer, relation) = if original_peer.is_empty() {
            if change.peer.as_deref().is_some_and(|peer| !peer.is_empty()) {
                return Err(AdminMemoryError::Invalid);
            }
            let (_, relation) = relationship_fields("Kira", relation, group_room)?;
            ("", relation)
        } else {
            relationship_fields(
                change.peer.as_deref().unwrap_or(&original_peer),
                relation,
                group_room,
            )?
        };
        let result = sqlx::query(
            "UPDATE OR IGNORE memory_relationship_edges AS source SET peer=?1,relation=?2,
                retired_by_admin=?3,operator_revision=operator_revision+1,
                confidence=CASE WHEN ?3 THEN confidence ELSE 'confirmed' END WHERE source.id=?4
             AND (?3 OR NOT EXISTS (SELECT 1 FROM memory_relationship_edges r
                WHERE r.id<>source.id AND r.job_id=source.job_id AND r.actor=source.actor
                  AND r.peer=?1 AND r.ended_at_seq IS NULL AND NOT r.retired_by_admin))",
        )
        .bind(peer)
        .bind(relation)
        .bind(change.retire)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        if result.rows_affected() == 0 {
            return Err(AdminMemoryError::Conflict);
        }
        sqlx::query(
            "INSERT OR IGNORE INTO memory_relationship_overrides(job_id,actor,peer)
             VALUES (?1,?2,?3),(?1,?2,?4)",
        )
        .bind(job)
        .bind(actor)
        .bind(&original_peer)
        .bind(peer)
        .execute(&mut *tx)
        .await?;
        record_edit(&mut tx, "episode", episode).await?;
        tx.commit().await?;
        Ok(revision + 1)
    }
}

async fn record_edit(
    conn: &mut SqliteConnection,
    kind: &str,
    source_id: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO memory_admin_edits(kind,source_id) VALUES (?,?)")
        .bind(kind)
        .bind(source_id)
        .execute(conn)
        .await?;
    Ok(())
}

fn relationship_fields<'a>(
    peer: &'a str,
    relation: &'a str,
    group_room: bool,
) -> Result<(&'a str, &'a str), AdminMemoryError> {
    let (peer, relation) = (peer.trim(), relation.trim());
    if peer.is_empty()
        || relation.is_empty()
        || peer.len() > if group_room { 256 } else { 64 }
        || relation.len() > 64
        || peer.chars().chain(relation.chars()).any(char::is_control)
    {
        return Err(AdminMemoryError::Invalid);
    }
    Ok((peer, relation))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{event::Event, inbox::MemoryDependencies};

    #[tokio::test]
    async fn history_index_is_only_a_candidate_filter() {
        let temp = tempfile::tempdir().unwrap();
        let db = Inbox::open(&temp.path().join("db")).await.unwrap();
        for (id, room) in [("one", "visible"), ("two", "hidden")] {
            let event:Event=serde_json::from_value(json!({
                "account":"bot","conversation":room,"actor":"user","external_event_id":id,
                "kind":"message","content":{"parts":[{"type":"text","text":"中文短词"},{"type":"text","text":"AbC \"quoted\""}]}
            })).unwrap();
            db.publish("client", &event).await.unwrap();
        }
        sqlx::query("INSERT INTO blocked_conversations VALUES('client','bot','hidden')")
            .execute(&db.0)
            .await
            .unwrap();
        for term in [
            "中文",
            "中文短词",
            "abc",
            "短词 AbC",
            "message 中文",
            "MESSAGE",
            "\"quoted\"",
            "NEAR(*)",
            "missing",
        ] {
            let filter = AdminMemoryFilter {
                kind: AdminLibraryKind::History,
                query: Some(term.into()),
                ..Default::default()
            };
            let result = db.admin_memory_library(&filter).await.unwrap();
            let rows = result["items"].as_array().unwrap();
            if ["NEAR(*)", "missing"].contains(&term) {
                assert!(rows.is_empty());
            } else {
                assert_eq!(rows.len(), 1, "{term}");
                assert_eq!(rows[0]["conversation"], "visible");
            }
        }
    }

    #[tokio::test]
    async fn library_filters_edits_and_retires_edges_without_losing_sources() {
        let temp = tempfile::tempdir().unwrap();
        let inbox = Inbox::open(&temp.path().join("store.db")).await.unwrap();
        let event: Event = serde_json::from_value(json!({
            "account":"bot", "conversation":"private-room", "actor":"someone", "external_event_id":"1",
            "kind":"message", "conversation_kind":"direct", "content":{"text":"小岚是我的同事"}
        })).unwrap();
        let seq = inbox.publish("adapter", &event).await.unwrap().seq;
        let mut tx = inbox.0.begin().await.unwrap();
        let job: i64 = sqlx::query_scalar(
            "INSERT INTO memory_jobs(client_id,account,conversation,through_seq)
            VALUES('adapter','bot','private-room',?) RETURNING job_id",
        )
        .bind(seq)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        let episode: i64 = sqlx::query_scalar("INSERT INTO memory_episodes(job_id,actor,topic,summary,importance,created_ms,source_seqs,source_seq)
            VALUES(?1,'someone','工作','小岚是同事',2,100,json_array(?2),?2) RETURNING id")
            .bind(job).bind(seq).fetch_one(&mut *tx).await.unwrap();
        let fact: i64 = sqlx::query_scalar("INSERT INTO memory_facts(source_seq,client_id,account,conversation,actor,topic,topic_key,value,
            audience,valid_from_ms,revision) VALUES(?,'adapter','bot','private-room','someone','工作','工作','一同维护项目','conversation',100,1)
            RETURNING fact_id").bind(seq).fetch_one(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO turns(event_seq,outcome) VALUES (?,'action_recorded')")
            .bind(seq)
            .execute(&mut *tx)
            .await
            .unwrap();
        Inbox::record_memory_dependencies(
            &mut tx,
            seq,
            &MemoryDependencies {
                episodes: vec![episode],
                facts: vec![fact],
                ..Default::default()
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert!(!inbox.turn_memory_invalidated(seq).await.unwrap());

        let mut filter = AdminMemoryFilter {
            platform: Some("adapter".into()),
            account: Some("bot".into()),
            conversation: Some("private-room".into()),
            ..Default::default()
        };
        assert_eq!(
            inbox.admin_memory_library(&filter).await.unwrap()["items"][0]["source_seqs"],
            json!([seq])
        );
        let edit = AdminMemoryChange::Episode {
            expected_revision: 0,
            topic: "工作".into(),
            summary: "已经核对过的摘要".into(),
            importance: 3,
        };
        assert_eq!(inbox.edit_admin_memory(episode, &edit).await.unwrap(), 1);
        assert!(matches!(
            inbox.edit_admin_memory(episode, &edit).await,
            Err(AdminMemoryError::Conflict)
        ));
        assert!(inbox.turn_memory_invalidated(seq).await.unwrap());
        assert_eq!(
            inbox.admin_memory_library(&filter).await.unwrap()["items"][0]["value"],
            "已经核对过的摘要"
        );
        assert_eq!(
            inbox
                .edit_admin_memory(
                    fact,
                    &AdminMemoryChange::Fact {
                        expected_revision: 0,
                        value: "项目已交接".into()
                    }
                )
                .await
                .unwrap(),
            1
        );
        filter.kind = AdminLibraryKind::Fact;
        assert_eq!(
            inbox.admin_memory_library(&filter).await.unwrap()["items"][0]["value"],
            "项目已交接"
        );

        let edge = inbox
            .add_admin_relationship(&AdminRelationshipCreate {
                episode_id: episode,
                peer: "小岚".into(),
                relation: "同事".into(),
            })
            .await
            .unwrap();
        let change = AdminRelationshipChange {
            expected_revision: 1,
            peer: None,
            relation: Some("协作者".into()),
            retire: false,
        };
        assert_eq!(
            inbox.edit_admin_relationship(edge, &change).await.unwrap(),
            2
        );
        let graph = inbox.admin_relationships(&filter).await.unwrap();
        assert_eq!(graph["items"][0]["source_seq"], seq);
        assert_eq!(graph["items"][0]["relation"], "协作者");
        let retire = AdminRelationshipChange {
            expected_revision: 2,
            peer: None,
            relation: None,
            retire: true,
        };
        assert_eq!(
            inbox.edit_admin_relationship(edge, &retire).await.unwrap(),
            3
        );
        assert_eq!(
            inbox.admin_relationships(&filter).await.unwrap()["items"],
            json!([])
        );
        filter.conversation = Some("other".into());
        assert_eq!(
            inbox.admin_memory_library(&filter).await.unwrap()["items"],
            json!([])
        );
    }
}
