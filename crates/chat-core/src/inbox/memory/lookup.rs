//! Explicit global search, offered by the host only while the operator enables it.

use super::Inbox;
use serde::Deserialize;
use serde_json::{Value, json};

pub const GLOBAL_MEMORY_TOOL: &str = "memory_search";
pub const GLOBAL_MEMORY_TARGET: &str = "host:memory";

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GlobalMemoryQuery {
    pub query: Option<String>,
    pub platform: Option<String>,
    pub account: Option<String>,
    pub conversation: Option<String>,
    pub actor: Option<String>,
    pub limit: Option<u32>,
    pub kind: Option<MemoryLookupKind>,
    pub other_conversations: bool,
    pub recent_minutes: Option<u32>,
    pub linked_identity_only: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryLookupKind {
    History,
    Memory,
}

type LookupRow = (
    String,
    i64,
    String,
    String,
    String,
    String,
    Option<String>,
    String,
    i64,
);

impl Inbox {
    pub async fn global_memory_search(
        &self,
        action_id: i64,
        filters: &GlobalMemoryQuery,
    ) -> Result<Value, sqlx::Error> {
        let mut tx = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let turn: i64 = sqlx::query_scalar(
            "SELECT event_seq FROM actions WHERE action_id=? AND status='in_flight'
             AND payload ->> '$.client_id'='host:memory' AND payload ->> '$.tool'='memory_search'",
        )
        .bind(action_id)
        .fetch_one(&mut *tx)
        .await?;
        let history = !matches!(filters.kind, Some(MemoryLookupKind::Memory));
        let memory = !matches!(filters.kind, Some(MemoryLookupKind::History));
        let rows: Vec<LookupRow> = sqlx::query_as(
            "WITH hits(kind,source_id,client_id,account,room,speaker,speaker_name,text,at,owner) AS (
                SELECT 'event',e.seq,e.client_id,e.account,e.payload ->> '$.conversation',
                    e.payload ->> '$.actor',e.payload ->> '$.actor_name',
                    COALESCE((SELECT group_concat(CASE WHEN p.type='object' THEN
                       CASE WHEN p.value ->> 'type'='text' THEN p.value ->> 'text' END END, ' ')
                     FROM json_each(e.payload,'$.content.parts') p WHERE p.key<32),
                     e.payload ->> '$.content.text',e.payload ->> '$.content.summary',''),
                    e.received_ms,e.payload ->> '$.actor'
                FROM searchable_memory_events e
                WHERE ?1 AND e.payload ->> '$.kind' IN ('message','message.edit','interaction')
                UNION ALL
                SELECT 'event',e.seq,e.client_id,e.account,e.payload ->> '$.conversation','assistant',NULL,
                    a.payload ->> '$.text',coalesce(a.completed_ms,e.received_ms),e.payload ->> '$.actor'
                FROM searchable_memory_events e JOIN actions a ON a.event_seq=e.seq
                WHERE ?1 AND a.status='succeeded' AND a.payload ->> '$.tool' IS NULL
                  AND a.payload ->> '$.client_id'=e.client_id AND a.payload ->> '$.account'=e.account
                  AND a.payload ->> '$.conversation'=e.payload ->> '$.conversation'
                UNION ALL
                SELECT 'episode',e.id,j.client_id,j.account,j.conversation,e.actor,NULL,
                    e.topic || ' — ' || e.summary,e.created_ms,e.actor
                FROM live_memory_episodes e JOIN memory_jobs j USING(job_id) WHERE ?2
                UNION ALL
                SELECT 'fact',f.fact_id,f.client_id,f.account,f.conversation,f.actor,NULL,
                    f.topic || ' — ' || f.value,f.valid_from_ms,f.actor
                FROM memory_facts f JOIN searchable_memory_events e ON e.seq=f.source_seq
                WHERE ?2 AND f.ended_ms IS NULL AND f.value<>''
                  AND (f.valid_until_ms IS NULL OR f.valid_until_ms>CAST(unixepoch('subsec')*1000 AS INTEGER))
             )
             SELECT kind,source_id,coalesce(c.label,h.client_id),h.account,h.room,h.speaker,h.speaker_name,h.text,h.at
             FROM hits h LEFT JOIN clients c ON c.id=h.client_id
             WHERE trim(h.text)<>'' AND instr(lower(h.text),lower(?3))>0
               AND (?4 IS NULL OR h.client_id=?4 OR c.label=?4)
               AND (?5 IS NULL OR h.account=?5) AND (?6 IS NULL OR h.room=?6)
             AND (?7 IS NULL OR h.speaker=?7 OR lower(h.speaker_name)=lower(?7))
             AND (NOT ?9 OR NOT EXISTS (
                SELECT 1 FROM events current
                WHERE current.seq=?10 AND current.client_id=h.client_id AND current.account=h.account
                    AND current.payload ->> '$.conversation'=h.room
             ))
             AND (?11 IS NULL OR h.at>=CAST(unixepoch('subsec')*1000 AS INTEGER)-?11*60000)
             AND (NOT ?12 OR EXISTS (
                SELECT 1 FROM events current
                JOIN memory_identities origin ON origin.client_id=current.client_id AND origin.account=current.account
                    AND origin.conversation=current.payload ->> '$.conversation' AND origin.actor=current.payload ->> '$.actor'
                JOIN memory_identities linked USING(person_id)
                WHERE current.seq=?10 AND current.payload ->> '$.conversation_kind'='direct'
                    AND linked.client_id=h.client_id AND linked.account=h.account
                    AND linked.conversation=h.room AND linked.actor=h.owner
             ))
             ORDER BY h.at DESC,h.source_id DESC LIMIT ?8"
        ).bind(history).bind(memory).bind(filters.query.as_deref().unwrap_or("").trim())
          .bind(&filters.platform).bind(&filters.account).bind(&filters.conversation).bind(&filters.actor)
          .bind(filters.limit.unwrap_or(6).clamp(1,8))
          .bind(filters.other_conversations).bind(turn)
          .bind(filters.recent_minutes.map(|minutes| minutes.clamp(1,120)))
          .bind(filters.linked_identity_only)
          .fetch_all(&mut *tx).await?;
        let mut entries = Vec::new();
        let mut remaining = 12 * 1024;
        let revision: i64 =
            sqlx::query_scalar("SELECT coalesce(max(id),0) FROM memory_admin_edits")
                .fetch_one(&mut *tx)
                .await?;
        for (kind, id, platform, account, room, actor, actor_name, text, at) in rows {
            let excerpt = &text[..text.floor_char_boundary(text.len().min(640))];
            let entry = json!({"kind":kind, "source_id":id, "platform":platform,
                "account":account,"conversation":room,"actor":actor,"actor_name":actor_name,"time_ms":at,"text":excerpt,
                "text_truncated":text.len()>excerpt.len()});
            let bytes = entry.to_string().len() + 1;
            if bytes > remaining {
                break;
            }
            remaining -= bytes;
            sqlx::query("INSERT OR IGNORE INTO turn_global_memory_sources VALUES (?,?,?)")
                .bind(turn)
                .bind(&kind)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            entries.push(entry);
        }
        if !entries.is_empty() {
            Self::record_admin_memory_snapshot(&mut tx, turn, revision).await?;
        }
        tx.commit().await?;
        Ok(json!({"entries":entries}))
    }

    pub async fn action_uses_global_memory(&self, action_id: i64) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM actions a JOIN turn_global_memory_sources d
            ON d.turn_id=a.event_seq WHERE a.action_id=?)",
        )
        .bind(action_id)
        .fetch_one(&self.0)
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Event;

    async fn publish(db: &Inbox, client: &str, id: &str, text: &str) -> i64 {
        let event: Event = serde_json::from_value(json!({
            "account":"account","conversation":"room","actor":"member",
            "external_event_id":id,"kind":"message","conversation_kind":"direct","content":{"text":text}
        }))
        .unwrap();
        db.publish(client, &event).await.unwrap().seq
    }

    #[tokio::test]
    async fn lookup_reads_other_unshared_chats_and_rechecks_withdrawal() {
        let dir = tempfile::tempdir().unwrap();
        let db = Inbox::open(&dir.path().join("db")).await.unwrap();
        let foreign = publish(&db, "remote", "foreign", "keyboard delivered").await;
        let local = publish(&db, "local", "local", "what did we say?").await;
        sqlx::query("INSERT INTO turns(event_seq,outcome) VALUES (?, 'action_recorded'), (?, 'action_recorded')")
            .bind(foreign).bind(local).execute(&db.0).await.unwrap();
        let reply = json!({"client_id":"remote","account":"account","conversation":"room","text":"the keyboard looks good"});
        sqlx::query("INSERT INTO actions(event_seq,step_no,ordinal,payload,status) VALUES (?,0,0,?,'succeeded')")
            .bind(foreign).bind(reply.to_string()).execute(&db.0).await.unwrap();
        let action: i64 = sqlx::query_scalar(
            "INSERT INTO actions(event_seq,step_no,ordinal,payload,status) VALUES (?,0,0,?,'in_flight') RETURNING action_id"
        ).bind(local).bind(json!({"client_id":GLOBAL_MEMORY_TARGET,"tool":GLOBAL_MEMORY_TOOL}).to_string())
          .fetch_one(&db.0).await.unwrap();
        let filters = GlobalMemoryQuery {
            query: Some("keyboard".into()),
            platform: Some("remote".into()),
            kind: Some(MemoryLookupKind::History),
            ..Default::default()
        };
        let data = db.global_memory_search(action, &filters).await.unwrap();
        let entries = data["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().all(|entry| entry["platform"] == "remote"));
        assert!(entries.iter().any(|entry| entry["actor"] == "assistant"));
        assert!(db.action_uses_global_memory(action).await.unwrap());
        assert!(!db.turn_memory_invalidated(local).await.unwrap());

        let unrelated = publish(&db, "unrelated", "third", "a different person").await;
        let window = GlobalMemoryQuery {
            kind: Some(MemoryLookupKind::History),
            other_conversations: true,
            recent_minutes: Some(15),
            linked_identity_only: true,
            ..Default::default()
        };
        assert_eq!(
            db.global_memory_search(action, &window).await.unwrap()["entries"],
            json!([])
        );
        sqlx::raw_sql(
            "INSERT INTO memory_identities VALUES ('remote','account','room','member','person');
             INSERT INTO memory_identities VALUES ('local','account','room','member','person');",
        )
        .execute(&db.0)
        .await
        .unwrap();
        let data = db.global_memory_search(action, &window).await.unwrap();
        let entries = data["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().all(|entry| entry["source_id"] == foreign));
        assert!(entries.iter().all(|entry| entry["source_id"] != unrelated));
        sqlx::query("UPDATE events SET received_ms=0 WHERE seq=?")
            .bind(foreign)
            .execute(&db.0)
            .await
            .unwrap();
        assert_eq!(
            db.global_memory_search(action, &window).await.unwrap()["entries"],
            json!([])
        );

        let retract: Event = serde_json::from_value(json!({
            "account":"account","conversation":"room","actor":"member","external_event_id":"withdraw",
            "kind":"message.retract","relates_to":"foreign","content":{}
        })).unwrap();
        db.publish("remote", &retract).await.unwrap();
        assert!(db.turn_memory_invalidated(local).await.unwrap());
        assert_eq!(
            db.global_memory_search(action, &filters).await.unwrap()["entries"],
            json!([])
        );
    }
}
