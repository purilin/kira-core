//! One outstanding pause per private conversation. Never poll a model while waiting.
use super::{ContactClaim, Inbox, contact::ContactSource};
use crate::{
    catalog::Scope,
    config::{Attention, Budget},
    model::RequestedCall,
};
use sqlx::SqliteConnection;

#[derive(Clone, Copy)]
pub(crate) struct Check {
    pub number: u32,
    pub limit: u32,
    pub minutes: u32,
}

pub(crate) struct Wait {
    note: String,
    delay: i64,
}

impl Wait {
    pub fn from_send(call: &RequestedCall, default: u32) -> Option<Self> {
        Self::parse(&call.arguments.as_ref()?["chat_wait"], default)
    }

    pub fn parse(args: &serde_json::Value, default: u32) -> Option<Self> {
        let note = args["note"].as_str()?.trim();
        let minutes = args
            .get("minutes")
            .map_or(Some(u64::from(default)), |v| v.as_u64())?;
        if note.is_empty() || note.chars().count() > 120 || !(1..=60).contains(&minutes) {
            return None;
        }
        Some(Self {
            note: note.into(),
            delay: minutes as i64 * 60_000,
        })
    }

    pub(super) async fn schedule(
        &self,
        db: &mut SqliteConnection,
        anchor: i64,
        turn: i64,
        person: Option<&str>,
        now: i64,
    ) -> Result<(), sqlx::Error> {
        // No timer until all messages in this turn have succeeded. A newer
        // inbound event during generation also prevents creating the pause.
        sqlx::query("INSERT INTO chat_waits(anchor,turn_id,inbound_seq,person_key,note,checks,delay_ms,expires_ms)
          SELECT ?1,?2,?1,?3,?4,0,?5,?6 FROM conversation_scopes WHERE last_seq=?1")
          .bind(anchor).bind(turn).bind(person).bind(&self.note).bind(self.delay).bind(now+self.delay+900_000)
          .execute(db).await?;
        Ok(())
    }

    pub(super) async fn extend(
        &self,
        db: &mut SqliteConnection,
        turn: i64,
        sending: bool,
    ) -> Result<(), sqlx::Error> {
        let due = jiff::Timestamp::now().as_millisecond() + self.delay;
        sqlx::query("INSERT INTO chat_waits(anchor,turn_id,inbound_seq,person_key,note,checks,delay_ms,due_ms,expires_ms)
          SELECT ?1,?1,c.inbound_seq,c.person_key,?2,c.check_no,?3,?4,?5 FROM contact_claims c
          JOIN conversation_scopes s ON s.last_seq=c.event_seq WHERE c.event_seq=?1 AND c.check_no>0")
          .bind(turn).bind(&self.note).bind(self.delay).bind((!sending).then_some(due)).bind(due+900_000)
          .execute(db).await?;
        Ok(())
    }
}

impl Inbox {
    pub(crate) async fn conversational_turn(&self, turn: i64) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM turn_attempts WHERE turn_id=? AND attempt=1 AND delivery='conversational')")
          .bind(turn).fetch_one(&self.0).await
    }

    pub async fn due_chat_waits(&self, now: i64) -> Result<Vec<(i64, Scope)>, sqlx::Error> {
        let rows: Vec<(i64, String, String, String)> = sqlx::query_as(
            "SELECT w.anchor,s.client_id,s.account,s.conversation
          FROM chat_waits w JOIN conversation_scopes s ON s.last_seq=w.anchor
          WHERE w.due_ms<=?1 AND w.expires_ms>?1 ORDER BY w.due_ms",
        )
        .bind(now)
        .fetch_all(&self.0)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, client_id, account, conversation)| {
                (
                    id,
                    Scope {
                        client_id,
                        account,
                        conversation,
                    },
                )
            })
            .collect())
    }

    pub async fn clear_chat_waits(&self, now: i64, enabled: bool) -> Result<(), sqlx::Error> {
        if sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM chat_waits WHERE NOT ? OR expires_ms<=?)",
        )
        .bind(enabled)
        .bind(now)
        .fetch_one(&self.0)
        .await?
        {
            sqlx::query("DELETE FROM chat_waits WHERE NOT ? OR expires_ms<=?")
                .bind(enabled)
                .bind(now)
                .execute(&self.0)
                .await?;
        }
        Ok(())
    }

    pub async fn claim_chat_wait(
        &self,
        anchor: i64,
        now: i64,
        day: &str,
        budget: &Budget,
        settings: &Attention,
    ) -> Result<Option<ContactClaim>, sqlx::Error> {
        if !settings.continuation_enabled || budget.proactive_cloud_calls_per_day == 0 {
            return Ok(None);
        }
        // Avoid taking the writer every tick when the proactive budget is spent.
        if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM cloud_usage WHERE utc_day=? AND (proactive>=? OR total>=?))")
            .bind(day).bind(budget.proactive_cloud_calls_per_day).bind(budget.total_cloud_calls_per_day)
            .fetch_one(&self.0).await? {return Ok(None)}
        let mut tx = self.0.begin_with("BEGIN IMMEDIATE").await?;
        type WaitRow = (
            String,
            String,
            String,
            i64,
            Option<String>,
            String,
            u32,
            i64,
        );
        let row:Option<WaitRow>=sqlx::query_as(
          "SELECT s.client_id,s.account,s.conversation,w.inbound_seq,w.person_key,w.note,w.checks,w.turn_id
           FROM chat_waits w JOIN conversation_scopes s ON s.last_seq=w.anchor
           LEFT JOIN contact_preferences p ON p.person_key=w.person_key
           WHERE w.anchor=?1 AND w.due_ms<=?2 AND w.expires_ms>?2 AND w.checks<?3
           AND COALESCE(p.muted,0)=0 AND COALESCE(p.snooze_until_ms,0)<=?2
           AND NOT EXISTS(SELECT 1 FROM blocked_conversations b WHERE b.client_id=s.client_id AND b.account=s.account AND b.conversation=s.conversation)
           AND EXISTS(SELECT 1 FROM searchable_memory_events e WHERE e.seq=w.inbound_seq)
           AND NOT EXISTS(SELECT 1 FROM pending_inputs i WHERE i.client_id=s.client_id AND i.account=s.account AND i.room=s.conversation)")
          .bind(anchor).bind(now).bind(settings.max_checks).fetch_optional(&mut *tx).await?;
        let Some((client_id, account, conversation, inbound_seq, person, note, checks, turn)) = row
        else {
            return Ok(None);
        };
        if Self::has_invalid_memory(&mut tx, turn).await? {
            sqlx::query("DELETE FROM chat_waits WHERE anchor = ?1")
                .bind(anchor)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            return Ok(None);
        }
        if !Self::reserve_cloud_call_on(&mut tx, day, true, budget).await? {
            return Ok(None);
        }
        let scope = Scope {
            client_id,
            account,
            conversation,
        };
        let key = person.unwrap_or_else(|| format!("chat_wait:{inbound_seq}"));
        let trigger = Self::insert_contact(
            &mut tx,
            &scope,
            now,
            ContactSource {
                person: &key,
                inbound_seq,
                thought_seq: None,
                check_no: checks + 1,
            },
        )
        .await?;
        tx.commit().await?;
        Ok(Some(ContactClaim {
            trigger,
            thought: Some(note),
            pause: Some(Check {
                number: checks + 1,
                limit: settings.max_checks,
                minutes: settings.wait_minutes,
            }),
        }))
    }
}
