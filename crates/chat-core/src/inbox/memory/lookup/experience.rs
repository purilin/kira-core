//! Read-time association. No extra model calls or persistent copies of excerpts.
use super::Inbox;
use crate::{
    context::HistoryItem,
    inbox::{MemoryDependencies, PendingEvent},
};
use serde_json::{Value, json};
use sqlx::{Error, SqliteConnection};

fn excerpt(text: &str) -> String {
    text.trim().chars().take(96).collect()
}
use super::super::association::Cue;
const LINKED:&str = "WITH peers AS (
 SELECT linked.* FROM memory_identities here JOIN memory_identities linked USING(person_id)
 WHERE (here.client_id,here.account,here.conversation,here.actor)=(?1,?2,?3,?4)
 AND (linked.client_id,linked.account,linked.conversation)<>(?1,?2,?3)
 ORDER BY linked.client_id,linked.account,linked.conversation LIMIT 16
), candidates AS MATERIALIZED (
 SELECT e.seq,e.client_id,e.received_ms,e.payload,t.turn_id
 FROM peers p CROSS JOIN searchable_memory_events e CROSS JOIN turn_events t ON t.event_seq=e.seq AND t.model_seen=1
 WHERE e.received_ms BETWEEN ?6-604800000 AND ?6
 AND e.payload ->> '$.actor'=p.actor AND e.payload ->> '$.conversation_kind'='direct'
 AND e.payload ->> '$.kind' IN ('message','message.edit','interaction')
 AND e.seq IN (SELECT r.seq FROM events r WHERE
       (r.client_id,r.account,json_extract(r.payload,'$.conversation'))=(p.client_id,p.account,p.conversation)
       AND r.seq<?5 ORDER BY r.seq DESC LIMIT 32)
 ORDER BY e.seq DESC LIMIT 24
)
SELECT e.seq,e.turn_id,e.received_ms,e.payload -> '$.content',
 (SELECT substr(a.payload ->> '$.text',1,96) FROM actions a WHERE a.event_seq=e.turn_id AND a.status='succeeded'
 AND EXISTS(SELECT 1 FROM searchable_memory_events anchor WHERE anchor.seq=e.turn_id)
 AND a.payload ->> '$.tool' IS NULL AND a.payload ->> '$.client_id'=e.client_id
 AND a.payload ->> '$.account'=e.payload ->> '$.account'
 AND a.payload ->> '$.conversation'=e.payload ->> '$.conversation' ORDER BY a.action_id DESC LIMIT 1),
 (SELECT t.thought FROM contact_thoughts t WHERE t.source_seq=e.seq AND t.consumed=0 AND t.expires_ms>?6),
 (SELECT f.topic FROM direct_follow_ups f WHERE f.source_seq=e.seq AND f.state='open' AND f.expires_ms>?6)
 FROM candidates e ORDER BY e.seq DESC";

type LinkedRow = (
    i64,
    i64,
    i64,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);
pub(crate) struct Recall {
    pub item: HistoryItem,
    pub thought: Option<i64>,
}
impl Inbox {
    pub(crate) async fn recall_experience(
        &self,
        p: &PendingEvent,
        text: &str,
        now: i64,
        zone: &str,
        deps: &mut MemoryDependencies,
    ) -> Result<Option<Recall>, Error> {
        let msg = text.to_lowercase();
        let cue = |terms: &[&str]| terms.iter().any(|s| msg.contains(s));
        let own = cue(&[
            "你刚",
            "你今天",
            "今天你",
            "你昨天",
            "刚才你",
            "你之前",
            "做了什么",
            "你干嘛",
            "你在忙",
            "what did you",
            "what were you",
        ]) && cue(&[
            "干", "做", "忙", "看", "聊", "发", "去哪", "画", "查", "what",
        ]);
        if own
            && !cue(&[
                "打算",
                "准备做",
                "计划",
                "接下来",
                "明天",
                "换号",
                "小号",
                "接着",
                "上次",
                "说到哪",
                "聊到哪",
                "另一个号",
            ])
        {
            let mut since = now - 3600000;
            let mut until = now;
            if cue(&["今天", "昨天", "today", "yesterday"]) {
                let tz = crate::model::resolve_timezone(zone);
                let today = jiff::Timestamp::from_millisecond(now)
                    .unwrap()
                    .to_zoned(tz.clone())
                    .date();
                let start = |d: jiff::civil::Date| {
                    d.at(0, 0, 0, 0)
                        .to_zoned(tz.clone())
                        .ok()
                        .map(|v| v.timestamp().as_millisecond())
                };
                if cue(&["昨天", "yesterday"]) {
                    until = start(today).unwrap_or(now) - 1;
                    since = today
                        .yesterday()
                        .ok()
                        .and_then(start)
                        .unwrap_or(until - 86400000);
                } else {
                    since = start(today).unwrap_or(now - 86400000);
                }
            }
            let rows:Vec<(i64,i64,i64,String)>=sqlx::query_as("SELECT id,turn_id,at_ms,kind FROM experience_activity
                WHERE at_ms BETWEEN ? AND ? AND turn_id<? AND (client_id,account,conversation)<>(?,?,?)
                ORDER BY at_ms DESC,id DESC LIMIT 12")
                .bind(since).bind(until).bind(p.seq).bind(&p.client_id).bind(&p.event.account).bind(&p.event.conversation)
                .fetch_all(&self.0).await?;
            let mut seen = std::collections::HashSet::new();
            let mut items = Vec::new();
            for (id, turn, at, kind) in rows {
                if !seen.insert(kind.clone()) {
                    continue;
                }
                if id > 0 {
                    deps.self_activity.push(id);
                }
                deps.global_events.push(turn);
                items.push(json!({"action":kind,"time":crate::model::time_value(Some(at),"core_activity",zone)}));
                if items.len() == 2 {
                    break;
                }
            }
            if !items.is_empty() {
                deps.recall_reason = Some("own_activity");
                return Ok(Some(Recall {
                    item: HistoryItem {
                        role: "experience_recall",
                        content: json!({"reason":"own_activity","sample":items}),
                    },
                    thought: None,
                }));
            }
        }
        let resume = cue(&[
            "接着",
            "接上",
            "刚才说",
            "刚才聊",
            "刚刚说",
            "刚刚聊",
            "上次聊到",
            "那件事",
            "那个约定",
            "换号",
            "另一个号",
            "小号",
            "换个号",
            "之前聊",
            "刚刚我",
            "刚才我",
            "刚刚在",
            "别的平台",
            "另一个平台",
            "说到哪",
            "聊到哪",
            "继续刚",
            "where were we",
            "last time",
            "other account",
        ]);
        if !resume && msg.trim().chars().count() < 3 {
            return Ok(None);
        }
        let rows: Vec<LinkedRow> = sqlx::query_as(LINKED)
            .bind(&p.client_id)
            .bind(&p.event.account)
            .bind(&p.event.conversation)
            .bind(&p.event.actor)
            .bind(p.seq)
            .bind(now)
            .fetch_all(&self.0)
            .await?;
        if rows.is_empty() {
            return Ok(None);
        }
        let labels = self.association_labels().await?;
        let query = Cue::new(&msg, &labels);
        let mut best = None;
        let mut best_score = 0;
        for (seq, turn, at, raw, reply, thought, follow) in rows {
            let content: Value = serde_json::from_str(&raw).unwrap_or_default();
            let Some(input) = super::super::evidence_text(&content) else {
                continue;
            };
            let relevance = [
                Some(&input),
                reply.as_ref(),
                thought.as_ref(),
                follow.as_ref(),
            ]
            .into_iter()
            .flatten()
            .map(|v| query.score(v))
            .max()
            .unwrap_or(0);
            let pending = cue(&["那件事", "那个约定"]) && (thought.is_some() || follow.is_some());
            let continuation = resume
                && !query.specific()
                && (now - at <= 7200000 || cue(&["上次聊到", "之前聊", "last time"]));
            let score = if relevance > 0 {
                4 + relevance
            } else if pending {
                2
            } else if continuation {
                1
            } else {
                0
            };
            // Newest wins ties, but an older, more specific match wins over a generic continuation.
            if score <= best_score {
                continue;
            }
            best_score = score;
            let reason = if relevance > 0 {
                "linked_topic"
            } else {
                "linked_resume"
            };
            let anchor = reply.is_some() && turn != seq;
            let thought_id = thought.as_ref().map(|_| seq);
            let item = HistoryItem {
                role: "experience_recall",
                content: json!({"reason":reason,
                "time":crate::model::time_value(Some(at),"core_received",zone),
                "speaker":excerpt(&input),"my_reply":reply,"thought":thought,"pending_topic":follow}),
            };
            best = Some((
                seq,
                anchor.then_some(turn),
                reason,
                Recall {
                    item,
                    thought: thought_id,
                },
            ));
        }
        Ok(best.map(|(seq, anchor, reason, result)| {
            deps.linked_source = Some(seq);
            deps.global_events.extend(anchor);
            deps.global_events.push(seq);
            deps.recall_reason = Some(reason);
            result
        }))
    }

    pub(super) async fn experience_detail(
        conn: &mut SqliteConnection,
        id: i64,
    ) -> Result<Option<Value>, Error> {
        let row:Option<(Option<String>,Option<String>)>=sqlx::query_as(
            "SELECT e.payload -> '$.content',CASE WHEN a.kind='sent' THEN substr(s.payload ->> '$.text',1,96) END
             FROM experience_activity a JOIN searchable_memory_events e ON e.seq=a.turn_id
             LEFT JOIN actions s ON s.action_id=a.action_id AND s.status='succeeded'
             WHERE a.id=? AND (e.client_id,e.account,json_extract(e.payload,'$.conversation'))=(a.client_id,a.account,a.conversation)
             AND e.payload ->> '$.kind' IN ('message','interaction','message.edit')")
             .bind(id).fetch_optional(conn).await?;
        Ok(row.map(|(raw, reply)| {
            let input = raw
                .and_then(|raw| serde_json::from_str(&raw).ok())
                .and_then(|v| super::super::evidence_text(&v));
            json!({"trigger":input.as_deref().map(excerpt),"my_reply":reply})
        }))
    }
}

impl Inbox {
    /// Calendar inspection exposes codes and clocks, never excerpts or tool parameters.
    pub async fn life_timeline(
        &self,
        date: jiff::civil::Date,
        zone: &str,
        now: i64,
    ) -> Result<Value, Error> {
        let timezone = crate::model::resolve_timezone(zone);
        let midnight = |d: jiff::civil::Date| {
            d.at(0, 0, 0, 0)
                .to_zoned(timezone.clone())
                .map(|v| v.timestamp().as_millisecond())
                .map_err(|_| Error::Protocol("date".into()))
        };
        let from = midnight(date)?;
        let until = midnight(
            date.tomorrow()
                .map_err(|_| Error::Protocol("date".into()))?,
        )?;
        let rows:Vec<(i64,String,String,Option<String>)>=sqlx::query_as(
        "WITH page AS MATERIALIZED (SELECT at_ms,kind,client_id,turn_id FROM experience_activity
          WHERE at_ms>=? AND at_ms<? ORDER BY at_ms DESC,id DESC LIMIT 51)
         SELECT p.at_ms,p.kind,coalesce(c.label,p.client_id),x.reason FROM page p
         LEFT JOIN clients c ON c.id=p.client_id LEFT JOIN turn_experience x ON x.turn_id=p.turn_id ORDER BY p.at_ms DESC")
            .bind(from.max(now-2592000000)).bind(until).fetch_all(&self.0).await?;
        let more = rows.len() > 50;
        let items=rows.into_iter().take(50).map(|(ms,kind,platform,reason)|{
            json!({"clock":crate::inbox::life::local(ms,zone).1,"kind":kind,"platform":platform,"recall":reason})
        }).collect::<Vec<_>>();
        let pending:(i64,i64)=sqlx::query_as("SELECT
            (SELECT count(*) FROM contact_thoughts t JOIN searchable_memory_events e ON e.seq=t.source_seq WHERE t.consumed=0 AND t.expires_ms>?1),
            (SELECT count(*) FROM direct_follow_ups f JOIN searchable_memory_events e ON e.seq=f.source_seq WHERE f.state='open' AND f.expires_ms>?1)")
            .bind(now).fetch_one(&self.0).await?;
        Ok(json!({"items":items,"more":more,"thoughts":pending.0,"follow_ups":pending.1}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inbox::GlobalMemoryQuery;
    async fn publish(db: &Inbox, client: &str, text: &str) -> PendingEvent {
        let event=serde_json::from_value(json!({"kind":"message","account":"bot","conversation":"dm","actor":"person","external_event_id":"m","conversation_kind":"direct","content":{"text":text}})).unwrap();
        let seq = db.publish(client, &event).await.unwrap().seq;
        sqlx::query("INSERT INTO turns(event_seq,outcome) VALUES (?,'silent')")
            .bind(seq)
            .execute(&db.0)
            .await
            .unwrap();
        sqlx::query("INSERT INTO turn_events(turn_id,event_seq) VALUES (?,?)")
            .bind(seq)
            .bind(seq)
            .execute(&db.0)
            .await
            .unwrap();
        PendingEvent {
            seq,
            event,
            client_id: client.into(),
        }
    }
    #[tokio::test]
    async fn associative_recall_prefers_specific_evidence_over_newer_chatter() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Inbox::open(&tmp.path().join("db")).await.unwrap();
        let a = publish(&db, "a", "晚安，我先去躺了").await;
        let c = publish(&db, "c", "有空一起去观星吧").await;
        let b = publish(&db, "b", "换号了").await;
        sqlx::query("INSERT INTO memory_identities VALUES ('a','bot','dm','person','same'),('b','bot','dm','person','same'),('c','bot','dm','person','same')").execute(&db.0).await.unwrap();
        let now = jiff::Timestamp::now().as_millisecond();
        for (question, expected) in [
            ("换号了，昨晚我几点睡的？", Some(a.seq)),
            ("还记得上次提过的流星吗", Some(c.seq)),
            ("今晚想看看星空", None),
            ("明天去睡觉", None),
            ("你还记得上次考试吗", None),
        ] {
            let mut deps = MemoryDependencies::default();
            let result = db
                .recall_experience(&b, question, now, "UTC", &mut deps)
                .await
                .unwrap();
            assert_eq!(result.is_some(), expected.is_some(), "{question}");
            assert_eq!(deps.global_events.first().copied(), expected, "{question}");
        }
        sqlx::query("UPDATE memory_labels SET enabled=0 WHERE id='astronomy'")
            .execute(&db.0)
            .await
            .unwrap();
        assert!(
            db.recall_experience(&b, "上次提过的流星", now, "UTC", &mut Default::default())
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn linked_only_relevant_and_invalidated() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Inbox::open(&tmp.path().join("db")).await.unwrap();
        let a = publish(&db, "a", "学校的陶艺比赛安排在下周").await;
        let b = publish(&db, "b", "聊到哪了？").await;
        let now = jiff::Timestamp::now().as_millisecond();
        let mut deps = MemoryDependencies::default();
        assert!(
            db.recall_experience(&b, "聊到哪了", now, "UTC", &mut deps)
                .await
                .unwrap()
                .is_none()
        );
        sqlx::query("INSERT INTO memory_identities VALUES ('a','bot','dm','person','same'),('b','bot','dm','person','same')").execute(&db.0).await.unwrap();
        assert!(
            db.recall_experience(&b, "我准备去吃午饭啦", now, "UTC", &mut deps)
                .await
                .unwrap()
                .is_none()
        );
        let result = db
            .recall_experience(&b, "陶艺比赛怎么样了", now, "UTC", &mut deps)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result.item.content["reason"], "linked_topic");
        assert_eq!(deps.global_events, [a.seq]);
        let mut tx = db.0.begin().await.unwrap();
        Inbox::record_memory_dependencies(&mut tx, b.seq, &deps)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert!(!db.turn_memory_invalidated(b.seq).await.unwrap());
        sqlx::query("UPDATE memory_identities SET person_id='other' WHERE client_id='a'")
            .execute(&db.0)
            .await
            .unwrap();
        assert!(db.turn_memory_invalidated(b.seq).await.unwrap());
        sqlx::query("UPDATE memory_identities SET person_id='same' WHERE client_id='a'")
            .execute(&db.0)
            .await
            .unwrap();
        assert!(!db.turn_memory_invalidated(b.seq).await.unwrap());
        sqlx::query("INSERT INTO blocked_conversations VALUES ('a','bot','dm')")
            .execute(&db.0)
            .await
            .unwrap();
        assert!(db.turn_memory_invalidated(b.seq).await.unwrap());
        assert!(
            db.recall_experience(&b, "聊到哪了", now, "UTC", &mut deps)
                .await
                .unwrap()
                .is_none()
        );
    }
    #[tokio::test]
    async fn timeline_only_success_no_arguments_and_receipt_consumes_thought() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Inbox::open(&tmp.path().join("db")).await.unwrap();
        let a = publish(&db, "a", "帮我看看天气").await;
        let b = publish(&db, "b", "刚才做了什么").await;
        let now = jiff::Timestamp::now().as_millisecond();
        let zone = "Asia/Shanghai";
        sqlx::query("INSERT INTO actions(event_seq,step_no,ordinal,payload,status,completed_ms) VALUES (?,0,0,?,'succeeded',?),(?,0,1,?,'unknown',?)")
            .bind(a.seq).bind(json!({"client_id":"host:search","tool":"web_search","arguments":{"query":"sensitive"}}).to_string()).bind(now)
            .bind(a.seq).bind(json!({"client_id":"host:web","tool":"web_fetch"}).to_string()).bind(now).execute(&db.0).await.unwrap();
        let lookup:i64=sqlx::query_scalar("INSERT INTO actions(event_seq,step_no,ordinal,payload,status) VALUES (?,0,0,?,'in_flight') RETURNING action_id")
            .bind(b.seq).bind(json!({"client_id":"host:memory","tool":"memory_search"}).to_string()).fetch_one(&db.0).await.unwrap();
        let filters: GlobalMemoryQuery = serde_json::from_value(
            json!({"kind":"experience","include_context":true,"since":"today"}),
        )
        .unwrap();
        let found = db
            .global_memory_search_in_timezone(lookup, &filters, zone)
            .await
            .unwrap();
        assert_eq!(found["entries"][0]["context"]["trigger"], "帮我看看天气");
        assert!(!found.to_string().contains("sensitive"));
        let log = db
            .life_timeline(crate::inbox::life::local(now, zone).0, zone, now)
            .await
            .unwrap();
        assert_eq!(log["items"].as_array().unwrap().len(), 1);
        assert_eq!(log["items"][0]["kind"], "web_search");
        sqlx::query("INSERT INTO contact_thoughts VALUES (?,'p','ask',?,0)")
            .bind(a.seq)
            .bind(now + 60000)
            .execute(&db.0)
            .await
            .unwrap();
        sqlx::query("INSERT INTO turn_experience VALUES (?,'linked_topic',?)")
            .bind(b.seq)
            .bind(a.seq)
            .execute(&db.0)
            .await
            .unwrap();
        let send:i64=sqlx::query_scalar("INSERT INTO actions(event_seq,step_no,ordinal,payload,status) VALUES (?,1,0,?,'in_flight') RETURNING action_id")
            .bind(b.seq).bind(json!({"client_id":"b","account":"bot","conversation":"dm","text":"好的"}).to_string()).fetch_one(&db.0).await.unwrap();
        for id in [lookup, send] {
            sqlx::query("UPDATE actions SET status='succeeded',completed_ms=? WHERE action_id=?")
                .bind(now)
                .bind(id)
                .execute(&db.0)
                .await
                .unwrap();
            assert_eq!(
                sqlx::query_scalar::<_, bool>("SELECT consumed FROM contact_thoughts")
                    .fetch_one(&db.0)
                    .await
                    .unwrap(),
                id == send
            );
        }
    }
}
