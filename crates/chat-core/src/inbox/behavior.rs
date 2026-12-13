//! Deferred, read-only personal work. A chat may only inspect and manage its
//! own speaker's tasks. No job can dispatch a message or an arbitrary tool.
mod dashboard;
mod scheduler;
use super::Inbox;
pub use scheduler::{Job, Progress};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Error, SqliteConnection};

const MINUTE: i64 = 60_000;
const DAY: i64 = 1440 * MINUTE;
pub const TARGET: &str = "host:intent";

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Change {
    pub op: String,
    pub id: Option<i64>,
    pub kind: String,
    pub title: String,
    pub url: Option<String>,
    pub delay_minutes: i64,
    pub interval_minutes: Option<i64>,
    pub notify: bool,
}

impl Change {
    pub fn valid(&self) -> bool {
        if self.op != "add" {
            return matches!(self.op.as_str(), "pause" | "resume" | "cancel")
                && self.id.is_some_and(|id| id > 0);
        }
        matches!(
            self.kind.as_str(),
            "task" | "create" | "research" | "watch" | "feed" | "revisit"
        ) && !self.title.trim().is_empty()
            && self.title.len() <= 512
            && !self.title.chars().any(char::is_control)
            && (0..=525600).contains(&self.delay_minutes)
            && match self.kind.as_str() {
                "watch" | "feed" => {
                    self.url.is_some()
                        && (30..=43200).contains(&self.interval_minutes.unwrap_or(360))
                        && !self.notify
                }
                "research" => self.interval_minutes.is_none(),
                _ => self.url.is_none() && self.interval_minutes.is_none(),
            }
            && self.url.as_deref().is_none_or(|u| {
                u.len() <= 1024
                    && url::Url::parse(u).is_ok_and(|x| {
                        x.scheme() == "https"
                            && x.username().is_empty()
                            && x.password().is_none()
                            && x.port().is_none()
                    })
            })
    }
}

async fn origin(
    conn: &mut SqliteConnection,
    action: Option<i64>,
    name: &str,
) -> Result<Option<i64>, Error> {
    let Some(id) = action else { return Ok(None) };
    sqlx::query_scalar::<_,i64>("SELECT e.seq FROM actions a JOIN searchable_memory_events e ON a.event_seq=e.seq
      WHERE a.action_id=? AND a.status='in_flight' AND a.payload ->> '$.tool'=? AND a.payload ->> '$.client_id'='host:intent'
      AND e.payload ->> '$.conversation_kind'='direct'
      AND NOT EXISTS(SELECT 1 FROM turn_events b JOIN events m ON m.seq=b.event_seq WHERE b.turn_id=e.seq AND
      (m.payload ->> '$.actor' IS NOT e.payload ->> '$.actor' OR m.payload ->> '$.conversation_kind' IS NOT 'direct'))")
      .bind(id).bind(name).fetch_one(conn).await.map(Some)
}

const SAME:&str="(?1 IS NULL OR EXISTS (SELECT 1 FROM events e JOIN events o ON o.seq=?1
 WHERE e.seq=i.source_seq AND (e.client_id,e.account,e.payload ->> '$.conversation',e.payload ->> '$.actor')
 =(o.client_id,o.account,o.payload ->> '$.conversation',o.payload ->> '$.actor')))";

impl Inbox {
    pub async fn change_intent(
        &self,
        action: Option<i64>,
        change: &Change,
        now: i64,
    ) -> Result<Value, Error> {
        if !change.valid() || (action.is_none() && change.notify) {
            return Err(Error::Protocol("invalid_intent".into()));
        }
        let mut tx = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let source = origin(&mut tx, action, "intent_manage").await?;
        let id = if change.op == "add" {
            let due = now.saturating_add(change.delay_minutes * MINUTE);
            let interval = if matches!(change.kind.as_str(), "feed" | "watch") {
                change.interval_minutes.unwrap_or(360)
            } else {
                0
            };
            sqlx::query_scalar::<_,i64>("INSERT INTO intentions(action_id,source_seq,kind,title,url,status,due_ms,updated_ms,interval_min,notify)
        VALUES(?,?,?,?,?,'waiting',?,?,?,?) RETURNING id").bind(action).bind(source).bind(&change.kind).bind(change.title.trim())
        .bind(&change.url).bind(due).bind(now).bind(interval).bind(change.notify).fetch_one(&mut *tx).await?
        } else {
            let id = change.id.ok_or(Error::RowNotFound)?;
            let status = match change.op.as_str() {
                "pause" => "paused",
                "resume" => "waiting",
                _ => "cancelled",
            };
            let changed=sqlx::query(&format!("UPDATE intentions AS i SET status=?3,due_ms=?4,updated_ms=?4,revision=revision+1,attempts=0,reason=?5,
        evidence=CASE WHEN ?3='cancelled' THEN NULL ELSE evidence END,result=CASE WHEN ?3='cancelled' THEN NULL ELSE result END
        WHERE {SAME} AND i.id=?2 AND i.status NOT IN ('done','cancelled')
        AND (?3<>'waiting' OR i.status IN ('paused','failed')) AND (?3<>'paused' OR i.status IN ('waiting','running'))"))
        .bind(source).bind(id).bind(status).bind(now).bind(&change.op).execute(&mut *tx).await?;
            if changed.rows_affected() == 0 {
                return Err(Error::RowNotFound);
            }
            id
        };
        tx.commit().await?;
        Ok(json!({"id":id,"op":change.op}))
    }

    pub async fn read_intents(
        &self,
        action: Option<i64>,
        id: Option<i64>,
        now: i64,
    ) -> Result<Value, Error> {
        let mut tx = self.0.begin().await?;
        let source = origin(&mut tx, action, "intent_read").await?;
        let rows:Vec<(Option<i64>,String)>=sqlx::query_as(&format!("SELECT i.source_seq,json_object('id',i.id,'kind',i.kind,'title',i.title,'state',i.status,
      'url',i.url,'due',i.due_ms,'updated',i.updated_ms,'interval',i.interval_min,'reason',i.reason,
      'result',substr(i.result,1,CASE WHEN ?2 IS NULL THEN 120 ELSE 2400 END)) FROM current_intentions i
      WHERE {SAME} AND (?2 IS NULL OR i.id=?2) AND i.status!='cancelled'
      ORDER BY i.updated_ms DESC,i.id DESC LIMIT ?3")).bind(source).bind(id).bind(if action.is_some(){6}else{80}).fetch_all(&mut *tx).await?;
        let social: Vec<(i64, String)> = if id.is_none() {
            sqlx::query_as(&format!("SELECT i.source_seq,json_object('id',i.id,'kind',i.kind,'title',i.title,'due',i.due_ms,'expires',i.expires_ms)
        FROM social_intents i WHERE {SAME} AND i.expires_ms>?2 ORDER BY coalesce(i.due_ms,i.expires_ms) LIMIT ?3"))
        .bind(source).bind(now).bind(if action.is_some(){3}else{32}).fetch_all(&mut *tx).await?
        } else {
            vec![]
        };
        tx.commit().await?;
        if let Some(turn) = source {
            let mut write = self.0.begin_with("BEGIN IMMEDIATE").await?;
            for seq in rows
                .iter()
                .filter_map(|r| r.0)
                .chain(social.iter().map(|r| r.0))
            {
                sqlx::query("INSERT OR IGNORE INTO turn_intent_sources VALUES(?,?)")
                    .bind(turn)
                    .bind(seq)
                    .execute(&mut *write)
                    .await?;
            }
            if Self::has_invalid_memory(&mut write, turn).await? {
                return Err(Error::RowNotFound);
            }
            write.commit().await?;
        }
        let decode = |s: &str| serde_json::from_str::<Value>(s).unwrap_or_default();
        Ok(
            json!({"tasks":rows.iter().map(|r|decode(&r.1)).collect::<Vec<_>>(),"social":social.iter().map(|r|decode(&r.1)).collect::<Vec<_>>() }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Budget;
    fn add(kind: &str) -> Change {
        Change {
            op: "add".into(),
            kind: kind.into(),
            title: "研究游戏".into(),
            ..Default::default()
        }
    }
    #[tokio::test]
    async fn research_retries_charge_once_per_lease_and_share_the_daily_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Inbox::open(&tmp.path().join("db")).await.unwrap();
        db.change_intent(None, &add("research"), 1).await.unwrap();
        let first = db.claim_intent(2).await.unwrap().unwrap();
        assert!(db.reserve_intent_search(&first, "day").await.unwrap());
        assert!(!db.reserve_intent_search(&first, "day").await.unwrap());
        db.finish_intent(&first, Progress::Retry("search_failed"), 3)
            .await
            .unwrap();
        let next = db.claim_intent(6 * MINUTE).await.unwrap().unwrap();
        assert!(!db.reserve_intent_search(&first, "later").await.unwrap());
        assert!(db.reserve_intent_search(&next, "day").await.unwrap());
        sqlx::query(
            "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<18)
            INSERT INTO web_search_usage(intent_id,revision,utc_day) SELECT 100+i,1,'day' FROM n",
        )
        .execute(&db.0)
        .await
        .unwrap();
        let last = db.claim_intent(12 * MINUTE).await.unwrap().unwrap();
        assert!(!db.reserve_intent_search(&last, "day").await.unwrap());
        assert!(db.reserve_intent_search(&last, "later").await.unwrap());
    }

    #[tokio::test]
    async fn restart_resume_race_budget_and_interest_decay() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("db");
        let db = Inbox::open(&file).await.unwrap();
        let mut draft = add("research");
        draft.url = Some("https://example.org".into());
        db.change_intent(None, &draft, 1).await.unwrap();
        let (a, b) = tokio::join!(db.claim_intent(2), db.claim_intent(2));
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_ne!(a.is_none(), b.is_none());
        let first = a.or(b).unwrap();
        assert!(
            db.finish_intent(&first, Progress::Evidence("reference".into()), 3)
                .await
                .unwrap()
        );
        db.close().await;
        let db = Inbox::open(&file).await.unwrap();
        let second = db.claim_intent(4).await.unwrap().unwrap();
        assert_eq!(second.evidence.as_deref(), Some("reference"));
        let id = Some(second.id);
        let op = |kind: &str| Change {
            op: kind.into(),
            id,
            ..Default::default()
        };
        db.change_intent(None, &op("pause"), 5).await.unwrap();
        assert!(
            !db.finish_intent(&second, Progress::Complete("late".into()), 6)
                .await
                .unwrap()
        );
        assert!(db.claim_intent(DAY).await.unwrap().is_none());
        db.change_intent(None, &op("resume"), 7).await.unwrap();
        let old = db.claim_intent(8).await.unwrap().unwrap();
        let job = db.claim_intent(DAY).await.unwrap().unwrap();
        assert!(
            !db.finish_intent(&old, Progress::Complete("late".into()), DAY)
                .await
                .unwrap()
        );
        let budget = Budget {
            total_cloud_calls_per_day: 5,
            proactive_cloud_calls_per_day: 2,
        };
        assert!(db.reserve_intent_call(&job, "day", &budget).await.unwrap());
        assert!(!db.reserve_intent_call(&job, "day", &budget).await.unwrap());
        assert!(
            db.finish_intent(&job, Progress::Complete("ready".into()), DAY)
                .await
                .unwrap()
        );
        let data = db.behavior_overview(DAY).await.unwrap();
        assert_eq!(data["tasks"][0]["result"], "ready");
        assert_eq!(data["interests"][0]["id"], "games");
        let later = db.behavior_overview(DAY * 30).await.unwrap();
        assert!(later["interests"][0]["score"].as_i64() < data["interests"][0]["score"].as_i64());
        db.set_affinity("games", -1).await.unwrap();
        assert!(
            db.self_interests(DAY)
                .await
                .unwrap()
                .iter()
                .all(|r| r["score"] == 0)
        );
    }
    #[tokio::test]
    async fn requested_result_is_delivered_only_as_scoped_follow_up_context() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Inbox::open(&tmp.path().join("db")).await.unwrap();
        let event=serde_json::from_value(json!({"kind":"message","actor":"a","external_event_id":"one","conversation_kind":"direct","account":"bot","conversation":"dm","content":{"text":"写完告诉我"}})).unwrap();
        let seq = db.publish("client", &event).await.unwrap().seq;
        sqlx::query("DELETE FROM pending_events")
            .execute(&db.0)
            .await
            .unwrap();
        sqlx::query("INSERT INTO turns(event_seq,outcome) VALUES(?,'silent')")
            .bind(seq)
            .execute(&db.0)
            .await
            .unwrap();
        sqlx::query("INSERT INTO turn_events(turn_id,event_seq) VALUES(?,?)")
            .bind(seq)
            .bind(seq)
            .execute(&db.0)
            .await
            .unwrap();
        let payload = json!({"tool":"intent_manage","client_id":TARGET,"account":"bot","conversation":"dm","origin":{"client_id":"client","account":"bot","conversation":"dm"}});
        sqlx::query("INSERT INTO actions(action_id,event_seq,step_no,ordinal,payload,status) VALUES(1,?,0,0,?,'in_flight')").bind(seq).bind(payload.to_string()).execute(&db.0).await.unwrap();
        db.change_intent(
            Some(1),
            &Change {
                notify: true,
                ..add("create")
            },
            1,
        )
        .await
        .unwrap();
        // An earlier intention awaiting its receipt must not block unrelated work.
        db.change_intent(
            None,
            &Change {
                title: "another task".into(),
                ..add("create")
            },
            2,
        )
        .await
        .unwrap();
        let ready = db.claim_intent(2).await.unwrap().unwrap();
        assert_eq!(ready.title, "another task");
        db.finish_intent(&ready, Progress::Complete("done".into()), 2)
            .await
            .unwrap();
        assert!(db.claim_intent(2).await.unwrap().is_none());
        sqlx::query("UPDATE actions SET status='succeeded'")
            .execute(&db.0)
            .await
            .unwrap();
        let job = db.claim_intent(2).await.unwrap().unwrap();
        db.finish_intent(
            &job,
            Progress::Complete(format!("已写好{}正文末尾", "字".repeat(610))),
            3,
        )
        .await
        .unwrap();
        let follow = db.due_follow_ups(4).await.unwrap().pop().unwrap();
        assert!(!follow.topic.contains("已写好"));
        let check = db.follow_up_read_check(follow.id).await.unwrap().unwrap();
        assert_eq!(check.tool.as_deref(), Some("intent_read"));
        assert_eq!(check.origin.unwrap().client_id, "client");
        let budget = Budget {
            total_cloud_calls_per_day: 3,
            proactive_cloud_calls_per_day: 2,
        };
        let claim = db
            .claim_follow_up(follow.id, 4, "day", &budget)
            .await
            .unwrap()
            .unwrap();
        let thought = claim.thought.as_ref().unwrap();
        assert!(thought.contains("已写好") && !thought.contains("正文末尾"));
        assert!(
            db.claim_follow_up(follow.id, 5, "day", &budget)
                .await
                .unwrap()
                .is_none()
        );
        sqlx::query("INSERT INTO blocked_conversations VALUES('client','bot','dm')")
            .execute(&db.0)
            .await
            .unwrap();
        assert!(db.follow_up_read_check(follow.id).await.is_err());
        assert!(db.turn_memory_invalidated(claim.turn_id()).await.unwrap());
    }

    #[tokio::test]
    async fn task_results_remain_bound_to_actor_and_retraction() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Inbox::open(&tmp.path().join("db")).await.unwrap();
        for (n, actor) in [(1, "a"), (2, "b"), (3, "a")] {
            let event=serde_json::from_value(json!({"kind":"message","actor":actor,"external_event_id":n.to_string(),"conversation_kind":"direct","account":"bot","conversation":"dm","content":{"text":"hi"}})).unwrap();
            let seq = db.publish("client", &event).await.unwrap().seq;
            sqlx::query("INSERT INTO turns(event_seq,outcome) VALUES(?,'silent')")
                .bind(seq)
                .execute(&db.0)
                .await
                .unwrap();
            let payload =
                json!({"tool":if n==1{"intent_manage"}else{"intent_read"},"client_id":TARGET});
            sqlx::query("INSERT INTO actions(action_id,event_seq,step_no,ordinal,payload,status) VALUES(?,?,0,0,?,'in_flight')").bind(n).bind(seq).bind(payload.to_string()).execute(&db.0).await.unwrap();
            if n == 1 {
                db.change_intent(Some(1), &add("create"), 1).await.unwrap();
            }
        }
        assert_eq!(
            db.read_intents(Some(2), None, 8).await.unwrap()["tasks"],
            json!([])
        );
        assert_eq!(
            db.read_intents(Some(3), None, 8).await.unwrap()["tasks"][0]["title"],
            "研究游戏"
        );
        sqlx::query("INSERT INTO blocked_conversations VALUES('client','bot','dm')")
            .execute(&db.0)
            .await
            .unwrap();
        assert!(db.turn_memory_invalidated(3).await.unwrap());
        assert_eq!(
            db.read_intents(None, None, 9).await.unwrap()["tasks"],
            json!([])
        );
    }
}
