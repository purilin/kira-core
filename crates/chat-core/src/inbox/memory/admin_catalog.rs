//! Read-only catalog of persisted memory and projections used by the console.

use super::Inbox;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AdminMemoryCategory {
    History,
    Sent,
    Summary,
    Recent,
    Episode,
    SharedEpisode,
    Fact,
    SharedInterest,
    Label,
    Familiar,
    Profile,
    PersonalInterest,
    Guidance,
    Identity,
    Relationship,
    FollowUp,
    ContactThought,
    ContactPreference,
}

const CATEGORIES: &[AdminMemoryCategory] = {
    use AdminMemoryCategory::*;
    &[
        History,
        Sent,
        Summary,
        Recent,
        Episode,
        SharedEpisode,
        Fact,
        SharedInterest,
        Label,
        Familiar,
        Profile,
        PersonalInterest,
        Guidance,
        Identity,
        Relationship,
        FollowUp,
        ContactThought,
        ContactPreference,
    ]
};

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AdminCatalogFilter {
    pub kind: Option<AdminMemoryCategory>,
    pub platform: Option<String>,
    pub account: Option<String>,
    pub conversation: Option<String>,
    pub actor: Option<String>,
    pub query: Option<String>,
    pub archived: bool,
    pub id: Option<i64>,
    pub cursor: Option<i64>,
    pub limit: Option<u32>,
}

impl AdminCatalogFilter {
    pub fn valid(&self) -> bool {
        [
            &self.platform,
            &self.account,
            &self.conversation,
            &self.actor,
            &self.query,
        ]
        .into_iter()
        .flatten()
        .all(|value| value.len() <= 256)
    }
}

const EVENT_TEXT: &str = "coalesce(
    CASE WHEN json_type(e.payload,'$.content.parts')='array' THEN (SELECT group_concat(part.value ->> 'text',' ') FROM json_each(e.payload,'$.content.parts') part
     WHERE part.type='object' AND part.value ->> 'type'='text') END,
    e.payload ->> '$.content.text', e.payload ->> '$.content.summary', e.payload ->> '$.content.label', '')";

// Only plain alphabetic terms can be rejected early. Generated numbers,
// attachment ids, JSON keys and escaped rows all need the full projection.
// The final filter below always checks the visible fields and access rules.
fn payload_literal(query: &str) -> bool {
    const GENERATED: &str = "event_kind conversation_kind person_id expires_ms parts type id img_ att_ name label mime summary null true false";
    query.chars().all(char::is_alphabetic) && !GENERATED.contains(&query.to_ascii_lowercase())
}

impl AdminMemoryCategory {
    fn source(self, filter: &AdminCatalogFilter) -> String {
        use AdminMemoryCategory::*;
        match self {
            History | Recent => {
                let (table, archived, state) = if matches!(self, Recent) {
                    ("shareable_recent_observations",
                     "e.received_ms<=unixepoch('subsec')*1000-7200000",
                     "CASE WHEN e.received_ms<=unixepoch('subsec')*1000-7200000 THEN 'expired' ELSE 'eligible' END")
                } else {
                    ("searchable_memory_events", "0", "'active'")
                };
                // The catalog also searches names and generated JSON. A body-only
                // FTS filter here would silently discard valid matches.
                let candidate = if matches!(self,History) && filter.query.as_deref().is_some_and(payload_literal) {
                    " (instr(lower(e.payload),lower(?5))>0 OR instr(e.payload,char(92))>0
                      OR e.client_id IN (SELECT id FROM clients WHERE instr(lower(label),lower(?5))>0
                           UNION ALL SELECT client_id FROM memory_identities
                             WHERE instr(lower(json_quote(person_id)),lower(?5))>0)) AND "
                } else { "" };
                format!("SELECT e.seq,e.client_id,e.account,json_extract(e.payload,'$.conversation'),
                    e.payload ->> '$.actor',coalesce(e.payload ->> '$.actor_name',e.payload ->> '$.actor'),
                    {EVENT_TEXT},e.received_ms,json_array(e.seq),0,NULL,{state},{archived},
                    json_object('event_kind',e.payload ->> '$.kind',
                        'conversation_kind',e.payload ->> '$.conversation_kind',
                        'person_id',(SELECT i.person_id FROM memory_identities i
                            WHERE (i.client_id,i.account,i.conversation,i.actor)=(e.client_id,e.account,
                                json_extract(e.payload,'$.conversation'),e.payload ->> '$.actor')),
                        'expires_ms',
                        CASE WHEN '{table}'='shareable_recent_observations' THEN e.received_ms+7200000 END,
                        'parts',json(CASE WHEN json_type(e.payload,'$.content.parts')='array' THEN (SELECT json_group_array(json_object(
                            'type',part.value ->> 'type',
                            'id',CASE WHEN part.value ->> 'media_ref' IS NOT NULL
                              THEN (CASE WHEN part.value ->> 'type'='image' THEN 'img_' ELSE 'att_' END)
                                   || e.seq || '_' || part.key END,
                            'name',coalesce(part.value ->> 'name',part.value ->> 'filename'),
                            'label',part.value ->> 'label','mime',part.value ->> 'mime',
                            'summary',part.value ->> 'summary'))
                            FROM json_each(e.payload,'$.content.parts') part
                            WHERE part.type='object' AND part.value ->> 'type'<>'text') ELSE '[]' END))
                    FROM {table} e WHERE {candidate} e.payload ->> '$.kind' IN
                    ('message','message.edit','interaction','message.retract','interaction.cancel')")
            }
            Sent => "SELECT a.action_id,a.payload ->> '$.client_id',a.payload ->> '$.account',
                    a.payload ->> '$.conversation',NULL,'Kira',coalesce(a.payload ->> '$.text',''),
                    coalesce(a.completed_ms,e.received_ms),json_array(e.seq),0,NULL,'active',0,
                    json_object('parts',json(CASE WHEN json_type(a.payload,'$.parts')='array' THEN (SELECT json_group_array(json_object(
                        'type',part.value ->> 'type','name',part.value ->> 'name','label',part.value ->> 'label',
                        'mime',part.value ->> 'mime','summary',part.value ->> 'summary'))
                        FROM json_each(a.payload,'$.parts') part WHERE part.type='object') ELSE '[]' END))
                 FROM actions a CROSS JOIN searchable_memory_events e ON e.seq=a.event_seq
                 WHERE a.status='succeeded' AND a.payload ->> '$.tool' IS NULL
                   AND a.payload ->> '$.conversation' IS NOT NULL".into(),
            Summary => "SELECT s.job_id,j.client_id,j.account,j.conversation,s.actor,'会话滚动摘要',
                    s.summary,s.updated_ms,s.source_seqs,0,NULL,'active',0,
                    json_object('through_seq',s.through_seq)
                 FROM memory_summaries s JOIN memory_jobs j USING(job_id)
                 WHERE NOT EXISTS (SELECT 1 FROM json_each(s.source_seqs) src
                    WHERE NOT EXISTS (SELECT 1 FROM searchable_memory_events e WHERE e.seq=src.value))".into(),
            Episode | SharedEpisode | SharedInterest => {
                let (where_clause, title, inactive) = match self {
                    SharedEpisode => ("WHERE e.shareable=1", "e.topic", "0"),
                    SharedInterest => ("WHERE e.shareable=1 AND tag.label IS NOT NULL",
                        "coalesce(l.name,tag.label)", "coalesce(l.enabled,1)=0"),
                    _ => ("", "e.topic", "0"),
                };
                format!("SELECT e.id,j.client_id,j.account,j.conversation,e.actor,{title},
                    e.summary,e.created_ms,e.source_seqs,e.operator_revision,e.importance,
                    CASE WHEN {inactive} THEN 'disabled' ELSE 'active' END,{inactive},
                    json_object('shareable',e.shareable,'label',coalesce(l.name,tag.label),'episode_id',e.id)
                    FROM live_memory_episodes e JOIN memory_jobs j USING(job_id)
                    LEFT JOIN memory_interests tag ON tag.episode_id=e.id
                    LEFT JOIN memory_labels l ON l.id=tag.label {where_clause}")
            }
            Fact | Profile | PersonalInterest => {
                let condition = match self {
                    Profile => "f.topic_key GLOB 'dialogue.*'",
                    PersonalInterest => "f.topic_key GLOB 'interest:*'",
                    _ => "f.topic_key NOT GLOB 'dialogue.*' AND f.topic_key NOT GLOB 'interest:*'",
                };
                format!("SELECT f.fact_id,f.client_id,f.account,f.conversation,f.actor,f.topic,f.value,
                    f.valid_from_ms,json_array(f.source_seq),f.operator_revision,NULL,
                    CASE WHEN f.ended_ms IS NOT NULL THEN 'replaced'
                         WHEN f.valid_until_ms<=unixepoch('subsec')*1000 THEN 'expired' ELSE 'active' END,
                    (f.ended_ms IS NOT NULL OR coalesce(f.valid_until_ms<=unixepoch('subsec')*1000,0)),
                    json_object('audience',f.audience,'revision',f.revision,'supersedes',f.supersedes,
                        'expires_ms',f.valid_until_ms,'ended_ms',f.ended_ms)
                    FROM memory_facts f CROSS JOIN searchable_memory_events e ON e.seq=f.source_seq
                    WHERE f.value<>'' AND {condition}")
            }
            Label => "SELECT l.rowid,NULL,NULL,NULL,NULL,l.name,l.description,NULL,'[]',0,NULL,
                    CASE WHEN l.enabled THEN 'active' ELSE 'disabled' END,NOT l.enabled,
                    json_object('label',l.id,'aliases',(SELECT json_group_array(a.alias)
                        FROM memory_label_aliases a WHERE a.label_id=l.id))
                    FROM memory_labels l".into(),
            Familiar | ContactThought | FollowUp => {
                let (fields, from, key) = match self {
                    Familiar => ("r.rowid, e.client_id,e.account,json_extract(e.payload,'$.conversation'),
                        e.payload ->> '$.actor',coalesce(e.payload ->> '$.actor_name',e.payload ->> '$.actor'),
                        r.reason,e.received_ms,json_array(e.seq),0,NULL,
                        CASE WHEN matched.person_key IS NULL THEN 'inactive' ELSE 'active' END,
                        matched.person_key IS NULL,json_object('person_key',r.person_key,'invited',r.invited)",
                        "contact_relationships r LEFT JOIN eligible_contact_relationships matched USING(person_key)", "r.evidence_seq"),
                    ContactThought => ("t.source_seq,e.client_id,e.account,json_extract(e.payload,'$.conversation'),
                        e.payload ->> '$.actor','主动联系备注',t.thought,e.received_ms,json_array(e.seq),0,NULL,
                        CASE WHEN t.consumed THEN 'consumed' WHEN t.expires_ms<=unixepoch('subsec')*1000
                             THEN 'expired' ELSE 'active' END,
                        (t.consumed OR t.expires_ms<=unixepoch('subsec')*1000),
                        json_object('person_key',t.person_key,'expires_ms',t.expires_ms)",
                        "contact_thoughts t", "t.source_seq"),
                    _ => ("f.id,e.client_id,e.account,json_extract(e.payload,'$.conversation'),e.payload ->> '$.actor',
                        f.topic,f.topic,e.received_ms,json_array(e.seq),0,NULL,
                        CASE WHEN f.state IN ('open','claimed') AND f.expires_ms<=unixepoch('subsec')*1000
                            THEN 'expired' ELSE f.state END,
                        (f.state IN ('complete','expired') OR f.expires_ms<=unixepoch('subsec')*1000),
                        json_object('person_key',f.person_key,'due_ms',f.due_ms,'expires_ms',f.expires_ms,
                            'ended_ms',f.ended_ms,'claimed_seq',f.claimed_seq)", "direct_follow_ups f","f.source_seq"),
                };
                let mut source = format!("SELECT {fields} FROM {from} CROSS JOIN searchable_memory_events e ON e.seq={key}");
                if matches!(self, Familiar) {
                    source.push_str(" UNION ALL SELECT -e.seq,e.client_id,e.account,json_extract(e.payload,'$.conversation'),
                        e.payload ->> '$.actor',coalesce(e.payload ->> '$.actor_name',e.payload ->> '$.actor'),
                        '群聊中的持续互动',e.received_ms,json_array(e.seq),0,NULL,
                        CASE WHEN matched.seq IS NULL THEN 'inactive' ELSE 'active' END,
                        matched.seq IS NULL,json_object('conversation_kind','group')
                        FROM group_familiarity g CROSS JOIN searchable_memory_events e ON e.seq=g.source_seq
                        LEFT JOIN eligible_group_familiarity matched ON matched.seq=e.seq");
                }
                source
            }
            Guidance => "SELECT g.id,g.client_id,g.account,g.conversation,g.actor,'常驻提示',
                    coalesce(g.body,''),g.updated_ms,'[]',g.revision,NULL,
                    CASE WHEN g.body IS NULL THEN 'disabled' WHEN newer THEN 'replaced' ELSE 'active' END,
                    (g.body IS NULL OR newer),json_object('revision',g.revision)
                    FROM (SELECT x.*,EXISTS(SELECT 1 FROM dialogue_guidance n
                         WHERE n.client_id=x.client_id AND n.account=x.account AND n.conversation=x.conversation
                         AND n.actor=x.actor AND n.revision>x.revision) AS newer FROM dialogue_guidance x) g".into(),
            Identity => "SELECT i.rowid,i.client_id,i.account,i.conversation,i.actor,i.person_id,i.actor,
                    NULL,'[]',0,NULL,'active',0,json_object('person_id',i.person_id)
                    FROM memory_identities i".into(),
            Relationship => "SELECT r.id,j.client_id,j.account,j.conversation,r.actor,coalesce(nullif(r.peer,''),'Kira'),r.relation,
                    src.received_ms,json_array(r.source_seq),r.operator_revision,NULL,
                    CASE WHEN r.retired_by_admin OR r.ended_at_seq IS NOT NULL THEN 'inactive' ELSE 'active' END,
                    (r.retired_by_admin OR r.ended_at_seq IS NOT NULL),
                    json_object('episode_id',r.episode_id,'ended_seq',r.ended_at_seq,'confidence',r.confidence,'with_kira',r.peer='')
                    FROM memory_relationship_edges r JOIN memory_jobs j USING(job_id)
                    JOIN live_memory_episodes e ON e.id=r.episode_id
                    CROSS JOIN searchable_memory_events src ON src.seq=r.source_seq".into(),
            ContactPreference => "SELECT p.rowid,e.client_id,e.account,json_extract(e.payload,'$.conversation'),
                    e.payload ->> '$.actor',p.person_key,'',e.received_ms,
                    CASE WHEN e.seq IS NULL THEN '[]' ELSE json_array(e.seq) END,0,NULL,
                    CASE WHEN p.muted THEN 'muted' WHEN p.snooze_until_ms>unixepoch('subsec')*1000
                         THEN 'snoozed' ELSE 'active' END,0,
                    json_object('person_key',p.person_key,'snooze_until_ms',nullif(p.snooze_until_ms,0),
                        'interval_multiplier',p.interval_multiplier)
                    FROM contact_preferences p LEFT JOIN contact_relationships r USING(person_key)
                    LEFT JOIN searchable_memory_events e ON e.seq=r.evidence_seq".into(),
        }
    }

    fn active_recent(self, filter: &AdminCatalogFilter) -> bool {
        matches!(self, Self::Recent) && !filter.archived
    }

    // Only static fragments enter the SQL. The numbered parameters keep
    // binding stable across filters. Without a keyword there is no reference
    // to body/metadata in WHERE, so SQLite can discard them for counts and
    // defer projection until after the indexed page seek.
    fn filtered_source(self, filter: &AdminCatalogFilter) -> String {
        let source = self.source(filter);
        let mut predicates = String::new();
        if !matches!(self, Self::Label) {
            for (value, clause) in [
                (&filter.platform, " AND e.client=?1"),
                (&filter.account, " AND e.account=?2"),
                (&filter.conversation, " AND e.room=?3"),
                (&filter.actor, " AND e.actor=?4"),
            ] {
                if value.is_some() {
                    predicates.push_str(clause);
                }
            }
        }
        if self.active_recent(filter) {
            predicates.push_str(" AND e.at>unixepoch('subsec')*1000-7200000");
        }
        if filter.query.is_some() {
            predicates.push_str(
                " AND instr(lower(concat_ws(' ',e.title,e.body,e.actor,
                e.room,c.label,e.metadata)),lower(?5))>0",
            );
        }
        format!("WITH entries(id,client,account,room,actor,title,body,at,sources,revision,importance,state,archived,metadata)
            AS ({source}), filtered AS (
            SELECT e.*,c.label AS platform FROM entries e LEFT JOIN clients c ON c.id=e.client
            WHERE (?6 OR NOT e.archived){predicates})")
    }
}

impl Inbox {
    pub async fn admin_memory_catalog(
        &self,
        filter: &AdminCatalogFilter,
    ) -> Result<Value, sqlx::Error> {
        let Some(kind) = filter.kind else {
            let mut tx = self.0.begin().await?;
            let mut items = Vec::new();
            for &category in CATEGORIES {
                items.push(
                    json!({"kind":category,"count":category_count(&mut tx,category,filter).await?}),
                );
            }
            tx.commit().await?;
            return Ok(json!({"items":items}));
        };
        let limit = filter.limit.unwrap_or(30).clamp(1, 100) as usize;
        let sql = format!(
            "{} SELECT * FROM filtered WHERE 1 {} {} ORDER BY {} DESC LIMIT ?9",
            kind.filtered_source(filter),
            if filter.cursor.is_some() {
                "AND id<?7"
            } else {
                ""
            },
            if filter.id.is_some() { "AND id=?8" } else { "" },
            // Keep the seq cursor, but prefer the two-hour range index over
            // satisfying ORDER BY with a backwards scan of all events.
            if kind.active_recent(filter) {
                "+id"
            } else {
                "id"
            }
        );
        let rows = sqlx::query(&sql)
            .bind(&filter.platform)
            .bind(&filter.account)
            .bind(&filter.conversation)
            .bind(&filter.actor)
            .bind(&filter.query)
            .bind(filter.archived)
            .bind(filter.cursor)
            .bind(filter.id)
            .bind((limit + 1) as i64)
            .fetch_all(&self.0)
            .await?;
        let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("id"));
        let mut items = Vec::new();
        for row in rows.into_iter().take(limit) {
            let client: Option<&str> = row.try_get("client")?;
            let label: Option<&str> = row.try_get("platform")?;
            items.push(json!({
                "id":row.try_get::<i64,_>("id")?,"kind":kind,"client_id":client,
                "platform":label.or(client),"account":row.try_get::<Option<&str>,_>("account")?,
                "conversation":row.try_get::<Option<&str>,_>("room")?,"actor":row.try_get::<Option<&str>,_>("actor")?,
                "topic":row.try_get::<Option<&str>,_>("title")?,"value":row.try_get::<&str,_>("body")?,
                "time_ms":row.try_get::<Option<i64>,_>("at")?,"revision":row.try_get::<i64,_>("revision")?,
                "importance":row.try_get::<Option<i64>,_>("importance")?,"state":row.try_get::<&str,_>("state")?,
                "archived":row.try_get::<bool,_>("archived")?,"metadata":parse_json(row.try_get("metadata")?)?,
                "source_seqs":parse_json(row.try_get("sources")?)?,
            }));
        }
        Ok(json!({"items":items,"next_cursor":next}))
    }

    pub async fn admin_recent_memory_uses(
        &self,
        source_seq: i64,
        cursor: Option<i64>,
    ) -> Result<Value, sqlx::Error> {
        let rows: Vec<i64> = sqlx::query_scalar(
            "SELECT turn_id FROM turn_recent_observations
             WHERE source_seq=?1 AND (?2 IS NULL OR turn_id<?2)
               AND EXISTS(SELECT 1 FROM shareable_recent_observations WHERE seq=?1)
             ORDER BY turn_id DESC LIMIT 31",
        )
        .bind(source_seq)
        .bind(cursor)
        .fetch_all(&self.0)
        .await?;
        let next = (rows.len() > 30).then(|| rows[29]);
        Ok(json!({"items": rows.into_iter().take(30).collect::<Vec<_>>(),"next_cursor":next}))
    }
}

async fn category_count(
    conn: &mut SqliteConnection,
    kind: AdminMemoryCategory,
    filter: &AdminCatalogFilter,
) -> Result<i64, sqlx::Error> {
    let query = format!(
        "{} SELECT count(*) FROM filtered",
        kind.filtered_source(filter)
    );
    sqlx::query_scalar(&query)
        .bind(&filter.platform)
        .bind(&filter.account)
        .bind(&filter.conversation)
        .bind(&filter.actor)
        .bind(&filter.query)
        .bind(filter.archived)
        .fetch_one(conn)
        .await
}

fn parse_json(value: &str) -> Result<Value, sqlx::Error> {
    serde_json::from_str(value).map_err(|error| sqlx::Error::Decode(Box::new(error)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inbox::Event;

    #[tokio::test]
    async fn candidate_filter_preserves_projected_fields_and_recent_cursor() {
        let temp = tempfile::tempdir().unwrap();
        let db = Inbox::open(&temp.path().join("catalog.db")).await.unwrap();
        sqlx::raw_sql(r#"INSERT INTO clients(id,label,token_digest) VALUES('client','PlatformLabel','token');
          INSERT INTO memory_identities VALUES ('client','bot','room','user','AliasOnly');
          INSERT INTO events(client_id,account,external_id,payload,received_ms)
          SELECT 'client','bot',value,'{"account":"bot","conversation":"room","actor":"user","kind":"message","share_memory":true,"content":{"text":"\u6d4b\u8bd5内容"}}',
             CAST(unixepoch('subsec')*1000 AS INTEGER)-CASE value WHEN 3 THEN 7300000 WHEN 2 THEN 60000 ELSE 10 END
          FROM json_each('[1,2,3]');
          UPDATE events SET payload=json_set(payload,'$.content.text','测试内容') WHERE seq=1;
          INSERT INTO turns(event_seq,outcome) SELECT seq,'silent' FROM events;
          INSERT INTO turn_events(turn_id,event_seq,model_seen) SELECT seq,seq,1 FROM events;"#).execute(&db.0).await.unwrap();
        let mut filter = AdminCatalogFilter {
            kind: Some(AdminMemoryCategory::History),
            ..Default::default()
        };
        for term in [
            "测试",
            "测试内容",
            "aliasONLY",
            "platformlabel",
            "person",
            "event_kind",
            "expires",
            "null",
            "message",
            "absent",
        ] {
            filter.query = Some(term.into());
            let result = db.admin_memory_catalog(&filter).await.unwrap();
            assert_eq!(
                result["items"].as_array().unwrap().len(),
                if term == "absent" { 0 } else { 3 },
                "{term}"
            );
        }
        filter.kind = Some(AdminMemoryCategory::Recent);
        filter.query = None;
        filter.limit = Some(1);
        let plan: Vec<(i64, i64, i64, String)> = sqlx::query_as(&format!(
            "EXPLAIN QUERY PLAN {} SELECT * FROM filtered ORDER BY +id DESC LIMIT 30",
            AdminMemoryCategory::Recent.filtered_source(&filter)
        ))
        .bind(None::<String>)
        .bind(None::<String>)
        .bind(None::<String>)
        .bind(None::<String>)
        .bind(None::<String>)
        .bind(false)
        .fetch_all(&db.0)
        .await
        .unwrap();
        assert!(
            plan.iter()
                .any(|p| p.3.contains("events_shared_recent") && p.3.contains("received_ms>")),
            "{plan:?}"
        );
        let first = db.admin_memory_catalog(&filter).await.unwrap();
        assert_eq!(first["items"][0]["id"], 2);
        filter.cursor = first["next_cursor"].as_i64();
        let last = db.admin_memory_catalog(&filter).await.unwrap();
        assert_eq!(last["items"][0]["id"], 1);
        assert!(last["next_cursor"].is_null());
        filter.cursor = None;
        filter.archived = true;
        assert_eq!(
            db.admin_memory_catalog(&filter).await.unwrap()["items"][0]["id"],
            3
        );
    }

    #[tokio::test]
    async fn stored_layers_are_filterable_and_keep_forgotten_text_hidden() {
        let temp = tempfile::tempdir().unwrap();
        let db = Inbox::open(&temp.path().join("catalog.db")).await.unwrap();
        for (external_id, parts) in [
            ("one", json!([{"type":"image","media_ref":"private-ref"}])),
            ("two", json!([{"type":"text","text":"a message"}])),
        ] {
            let event: Event = serde_json::from_value(json!({
                "account":"bot","conversation":"room","actor":"person","external_event_id":external_id,
                "kind":"message","conversation_kind":"direct","share_memory":true,"content":{"parts":parts}
            })).unwrap();
            db.publish("adapter", &event).await.unwrap();
        }
        sqlx::raw_sql(
            r#"INSERT INTO turns(event_seq,outcome) VALUES (1,'silent');
             INSERT INTO turn_events(turn_id,event_seq) VALUES (1,1);
             INSERT INTO turn_recent_observations(turn_id,source_seq) VALUES (1,1);
             INSERT INTO memory_summaries(job_id,through_seq,actor,source_seqs,summary,updated_ms)
                VALUES (1,1,'person','[1]','rolling summary',22);
             INSERT INTO memory_episodes(job_id,actor,topic,summary,importance,created_ms,source_seqs,source_seq,shareable)
                VALUES (1,'person','astronomy','shared summary',2,22,'[1]',1,1);
             INSERT INTO memory_interests(episode_id,label) VALUES (1,'astronomy');
             INSERT INTO memory_relationship_edges(job_id,actor,peer,relation,episode_id,source_seq)
                VALUES (1,'person','other','friend',1,2);
             INSERT INTO dialogue_guidance(client_id,account,conversation,actor,revision,body,updated_ms)
                VALUES ('adapter','bot','room','person',1,'operator prompt',22);
             INSERT INTO memory_identities(client_id,account,conversation,actor,person_id)
                VALUES ('adapter','bot','room','person','known-person');
             INSERT INTO contact_relationships(person_key,evidence_seq,reason,invited)
                VALUES ('known-person',1,'invited',1);
             INSERT INTO contact_thoughts(source_seq,person_key,thought,expires_ms)
                VALUES (1,'known-person','private note',9000000000000);
             INSERT INTO contact_preferences(person_key,muted) VALUES ('known-person',1);
             INSERT INTO direct_follow_ups(source_seq,topic,due_ms,expires_ms)
                VALUES (2,'follow-up',3000000000000,9000000000000);
             INSERT INTO memory_facts(source_seq,client_id,account,conversation,actor,topic,topic_key,
                value,audience,valid_from_ms,revision,ended_ms) VALUES
                (1,'adapter','bot','room','person','dialogue.tone','dialogue.tone','old tone','conversation',10,1,20),
                (2,'adapter','bot','room','person','dialogue.tone','dialogue.tone','new tone','conversation',20,2,NULL),
                (2,'adapter','bot','room','person','work','work','a fact','conversation',20,1,NULL);
             INSERT INTO actions(event_seq,step_no,ordinal,payload,status,completed_ms) VALUES
                (1,0,0,'{"client_id":"adapter","account":"bot","conversation":"room","text":"a reply"}','succeeded',24);"#,
        ).execute(&db.0).await.unwrap();

        let mut filter = AdminCatalogFilter {
            platform: Some("adapter".into()),
            conversation: Some("room".into()),
            ..Default::default()
        };
        let counts = db.admin_memory_catalog(&filter).await.unwrap();
        assert_eq!(counts["items"].as_array().unwrap().len(), CATEGORIES.len());
        for &kind in CATEGORIES {
            filter.kind = Some(kind);
            let result = db.admin_memory_catalog(&filter).await.unwrap();
            let total = counts["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["kind"] == json!(kind))
                .unwrap()["count"]
                .as_u64()
                .unwrap();
            assert_eq!(result["items"].as_array().unwrap().len() as u64, total);
        }
        filter.kind = Some(AdminMemoryCategory::History);
        filter.limit = Some(1);
        let first = db.admin_memory_catalog(&filter).await.unwrap();
        assert_eq!(first["items"][0]["value"], "a message");
        filter.cursor = first["next_cursor"].as_i64();
        let second = db.admin_memory_catalog(&filter).await.unwrap();
        assert_eq!(second["items"][0]["metadata"]["parts"][0]["id"], "img_1_0");
        assert!(!second.to_string().contains("private-ref"));

        filter.limit = None;
        filter.cursor = None;
        filter.kind = Some(AdminMemoryCategory::Profile);
        assert_eq!(
            db.admin_memory_catalog(&filter).await.unwrap()["items"][0]["value"],
            "new tone"
        );
        filter.archived = true;
        let rows = db.admin_memory_catalog(&filter).await.unwrap();
        assert_eq!(rows["items"][1]["state"], "replaced");

        filter.kind = Some(AdminMemoryCategory::Fact);
        let fact = db.admin_memory_catalog(&filter).await.unwrap();
        assert_eq!(fact["items"][0]["value"], "a fact");
        assert_eq!(
            db.admin_recent_memory_uses(1, None).await.unwrap()["items"],
            json!([1])
        );
        db.forget_memory(fact["items"][0]["id"].as_i64().unwrap(), 30)
            .await
            .unwrap();
        assert_eq!(
            db.admin_memory_catalog(&filter).await.unwrap()["items"],
            json!([])
        );
        assert_eq!(
            db.admin_recent_memory_uses(1, None).await.unwrap()["items"],
            json!([])
        );
    }
}
