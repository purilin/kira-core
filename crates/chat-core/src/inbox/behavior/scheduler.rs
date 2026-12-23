use super::*;
use crate::{config::Budget, turn::Action};

#[derive(Deserialize)]
pub struct Job {
    pub id: i64,
    pub title: String,
    pub kind: String,
    pub url: Option<String>,
    pub evidence: Option<String>,
    pub fingerprint: Option<String>,
    pub action: Option<Action>,
    pub revision: i64,
    attempts: i64,
    interval_min: i64,
}

pub enum Progress {
    Evidence(String),
    Complete(String),
    Snapshot {
        fingerprint: String,
        excerpt: String,
    },
    Retry(&'static str),
    Defer(&'static str),
    Pause(&'static str),
}

impl Inbox {
    /// One short lease, never a write transaction across external I/O.
    pub async fn claim_intent(&self, now: i64) -> Result<Option<Job>, Error> {
        // An intent can be visible before its originating tool receipt commits.
        // Skip unfinished receipts both on the cheap read and under the lease lock.
        const NEXT: &str = "SELECT i.id FROM intentions i
            WHERE i.status IN ('waiting','running') AND i.due_ms<=?
            AND NOT EXISTS (SELECT 1 FROM actions a WHERE a.action_id=i.action_id
                            AND a.status IN ('pending','in_flight'))
            ORDER BY i.due_ms,i.id LIMIT 1";
        if sqlx::query_scalar::<_, i64>(NEXT)
            .bind(now)
            .fetch_optional(&self.0)
            .await?
            .is_none()
        {
            return Ok(None);
        }
        let mut tx = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let row: Option<i64> = sqlx::query_scalar(NEXT)
            .bind(now)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(id) = row else { return Ok(None) };
        let live:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM current_intentions i WHERE i.id=? AND
       (i.action_id IS NULL OR EXISTS(SELECT 1 FROM actions a WHERE a.action_id=i.action_id AND a.status='succeeded')))")
       .bind(id).fetch_one(&mut *tx).await?;
        if !live {
            sqlx::query("UPDATE intentions SET status='cancelled',evidence=NULL,result=NULL,revision=revision+1,updated_ms=?,reason='source_unavailable'
        WHERE id=? AND NOT EXISTS(SELECT 1 FROM actions WHERE action_id=intentions.action_id AND status='in_flight')")
        .bind(now).bind(id).execute(&mut *tx).await?;
            tx.commit().await?;
            return Ok(None);
        }
        sqlx::query(
            "UPDATE intentions SET status='running',due_ms=?,updated_ms=?,revision=revision+1,
      reason=CASE WHEN status='running' THEN 'recovered' ELSE 'started' END WHERE id=?",
        )
        .bind(now + 5 * MINUTE)
        .bind(now)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        let raw:String=sqlx::query_scalar("SELECT json_object('id',i.id,'title',i.title,'kind',i.kind,'url',i.url,'evidence',i.evidence,
      'fingerprint',i.fingerprint,'revision',i.revision,'attempts',i.attempts,'interval_min',i.interval_min,
      'action',json_set(a.payload,'$.action_id',a.action_id)) FROM intentions i LEFT JOIN actions a ON i.action_id=a.action_id WHERE i.id=?")
      .bind(id).fetch_one(&mut *tx).await?;
        let job = serde_json::from_str(&raw).map_err(|e| Error::Decode(Box::new(e)))?;
        tx.commit().await?;
        Ok(Some(job))
    }

    pub async fn reserve_intent_search(&self, job: &Job, day: &str) -> Result<bool, Error> {
        let result=sqlx::query("INSERT INTO web_search_usage(intent_id,revision,utc_day)
            SELECT i.id,i.revision,?3 FROM current_intentions i
            WHERE i.id=?1 AND i.revision=?2 AND i.status='running' AND i.kind='research'
            AND i.url IS NULL AND i.evidence IS NULL
            AND (i.action_id IS NULL OR EXISTS(SELECT 1 FROM actions a WHERE a.action_id=i.action_id AND a.status='succeeded'))
            AND (SELECT count(*) FROM web_search_usage WHERE utc_day=?3)<?4
            ON CONFLICT DO NOTHING").bind(job.id).bind(job.revision).bind(day).bind(Self::WEB_SEARCH_DAILY_LIMIT).execute(&self.0).await?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn release_intent_search(&self, job: &Job) -> Result<(), Error> {
        self.release_intent_search_key(job.id, job.revision).await
    }

    pub async fn release_intent_search_key(&self, intent_id: i64, revision: i64) -> Result<(), Error> {
        sqlx::query("DELETE FROM web_search_usage WHERE intent_id=?1 AND revision=?2")
            .bind(intent_id)
            .bind(revision)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    pub async fn reserve_intent_call(
        &self,
        job: &Job,
        day: &str,
        budget: &Budget,
    ) -> Result<bool, Error> {
        let mut tx = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM current_intentions WHERE id=? AND revision=? AND status='running')")
        .bind(job.id).bind(job.revision).fetch_one(&mut *tx).await?;
        let available = valid
            && Self::reserve_cloud_call_on(
                &mut tx,
                day,
                true,
                &Budget {
                    total_cloud_calls_per_day: budget.total_cloud_calls_per_day.saturating_sub(1),
                    proactive_cloud_calls_per_day: budget
                        .proactive_cloud_calls_per_day
                        .saturating_sub(1),
                },
            )
            .await?;
        tx.commit().await?;
        Ok(available)
    }

    /// Build a permission check for the original actor. Ordinary social
    /// follow-ups have no background data and require no additional role.
    pub async fn follow_up_read_check(&self, id: i64) -> Result<Option<Action>, Error> {
        let raw: Option<String> = sqlx::query_scalar(
            "SELECT CASE WHEN f.intent_id IS NULL THEN NULL ELSE
          coalesce((SELECT json_set(a.payload,'$.action_id',a.action_id,'$.tool','intent_read',
                                    '$.arguments',json_object('id',i.id),'$.effect','read')
          FROM current_intentions i JOIN actions a ON a.action_id=i.action_id
          WHERE i.id=f.intent_id AND i.source_seq=f.source_seq AND i.notify=1 AND i.status='done'
          AND a.status='succeeded' AND a.payload ->> '$.client_id'='host:intent'), '') END
          FROM direct_follow_ups f WHERE f.id=?",
        )
        .bind(id)
        .fetch_one(&self.0)
        .await?;
        raw.map(|json| serde_json::from_str(&json).map_err(|e| Error::Decode(Box::new(e))))
            .transpose()
    }

    pub async fn finish_intent(&self, job: &Job, step: Progress, now: i64) -> Result<bool, Error> {
        let mut attempts = job.attempts;
        let mut fingerprint = job.fingerprint.clone();
        let mut evidence = job.evidence.clone();
        let mut result = None;
        let (status, reason, delay) = match step {
            Progress::Evidence(data) => {
                evidence = Some(data.chars().take(6000).collect());
                attempts = 0;
                ("waiting", "collected", 0)
            }
            Progress::Complete(text) => {
                result = Some(text.chars().take(2400).collect::<String>());
                evidence = None;
                ("done", "completed", 0)
            }
            Progress::Snapshot {
                fingerprint: next,
                excerpt,
            } => {
                let reason = match fingerprint.as_ref() {
                    None => "baseline",
                    Some(old) if old == &next => "unchanged",
                    _ => "changed",
                };
                fingerprint = Some(next);
                attempts = 0;
                if reason != "unchanged" {
                    result = Some(excerpt.chars().take(1600).collect())
                }
                ("waiting", reason, job.interval_min)
            }
            Progress::Retry(why) => {
                attempts += 1;
                (
                    if attempts >= 3 { "failed" } else { "waiting" },
                    why,
                    5 * attempts,
                )
            }
            Progress::Defer(why) => ("waiting", why, if why == "busy" { 1 } else { 60 }),
            Progress::Pause(why) => ("paused", why, 0),
        };
        let mut tx = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let applied=sqlx::query("UPDATE intentions SET status=?,reason=?,updated_ms=?,due_ms=?,revision=revision+1,
       attempts=?,evidence=?,fingerprint=?,result=coalesce(?,result)
       WHERE id=? AND revision=? AND status='running' AND id IN (SELECT id FROM current_intentions WHERE id=?)")
       .bind(status).bind(reason).bind(now).bind(now+delay*MINUTE).bind(attempts).bind(evidence).bind(fingerprint).bind(&result)
       .bind(job.id).bind(job.revision).bind(job.id).execute(&mut *tx).await?.rows_affected()==1;
        if applied && status == "done" {
            // Ask the existing follow-up pipeline to decide whether to get in touch.
            // It owns quiet hours, the recipient check, budgets, and delivery.
            sqlx::query("INSERT OR IGNORE INTO direct_follow_ups(source_seq,topic,due_ms,expires_ms,intent_id)
          SELECT source_seq,'约定完成后通知对方，任务编号 '||id||'，主题 '||substr(title,1,80),?,?,id
          FROM intentions WHERE id=? AND notify=1 AND source_seq IS NOT NULL").bind(now).bind(now+DAY).bind(job.id).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(applied)
    }
}
