use super::{Inbox, MemoryDependencies};
use crate::catalog::Scope;
use serde_json::{Value, json};
use sqlx::SqliteConnection;
use std::collections::BTreeMap;

impl Inbox {
    /// Scope the relationship to the person actually addressed in this conversation.
    pub(super) async fn kira_relationship_context(
        conn: &mut SqliteConnection,
        scope: &Scope,
        actors: &str,
        group: bool,
        deps: &mut MemoryDependencies,
    ) -> Result<BTreeMap<String, Value>, sqlx::Error> {
        type Relationship = (String, String, String, Option<i64>);
        let rows: Vec<Relationship> = sqlx::query_as(
            "SELECT r.actor,r.relation,r.confidence,r.episode_id
             FROM memory_relationship_edges r JOIN live_memory_episodes e ON e.id=r.episode_id
             JOIN memory_jobs j ON j.job_id=r.job_id JOIN events source ON source.seq=r.source_seq
             WHERE (j.client_id,j.account,j.conversation)=(?1,?2,?3) AND r.peer=''
               AND r.actor IN (SELECT value FROM json_each(?4))
               AND source.payload ->> '$.conversation_kind'=CASE WHEN ?5 THEN 'group' ELSE 'direct' END
               AND r.ended_at_seq IS NULL AND NOT r.retired_by_admin
             UNION ALL
             SELECT f.actor,f.relation,f.confidence,NULL FROM kira_familiarity f
             WHERE (f.client_id,f.account,f.conversation)=(?1,?2,?3)
               AND f.group_room=?5 AND f.actor IN (SELECT value FROM json_each(?4))
               AND NOT EXISTS (
                   SELECT 1 FROM memory_jobs j JOIN memory_relationship_overrides o USING(job_id)
                   WHERE (j.client_id,j.account,j.conversation)=(?1,?2,?3)
                     AND o.actor=f.actor AND o.peer=''
               )
             ORDER BY 4 DESC,3",
        )
        .bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation)
        .bind(actors).bind(group).fetch_all(conn).await?;
        let mut relationships = BTreeMap::new();
        for (actor, relation, confidence, episode) in rows {
            if let std::collections::btree_map::Entry::Vacant(entry) = relationships.entry(actor) {
                deps.episodes.extend(episode);
                entry.insert(json!({
                    "relation":relation, "confidence":confidence,
                    "basis":if episode.is_some() { "participant_statement_or_operator" } else { "conversation_history" }
                }));
            }
        }
        Ok(relationships)
    }
}
