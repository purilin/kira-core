use super::{Inbox, PendingEvent};
use crate::{catalog::Scope, config::Budget, turn::ContactPreference};
use sqlx::SqliteConnection;

const DAY_MS: i64 = 86_400_000;
const WEEK_MS: i64 = 7 * DAY_MS;

pub struct ContactClaim {
    pub(crate) trigger: PendingEvent,
    pub(crate) thought: Option<String>,
}

impl ContactClaim {
    pub fn turn_id(&self) -> i64 {
        self.trigger.seq
    }
}

impl Inbox {
    pub async fn contact_thought(
        &self,
        person: &str,
        scope: &Scope,
        now_ms: i64,
    ) -> Result<Option<(i64, String)>, sqlx::Error> {
        let mut conn = self.0.acquire().await?;
        Self::find_contact_thought(&mut conn, person, scope, now_ms).await
    }

    async fn find_contact_thought(
        conn: &mut SqliteConnection,
        person: &str,
        scope: &Scope,
        now_ms: i64,
    ) -> Result<Option<(i64, String)>, sqlx::Error> {
        sqlx::query_as(
            "SELECT t.source_seq, t.thought FROM contact_thoughts t
             JOIN events e ON e.seq = t.source_seq
             WHERE t.person_key = ? AND t.consumed = 0 AND t.expires_ms > ?
               AND e.client_id = ? AND e.account = ? AND json_extract(e.payload, '$.conversation') = ?
               AND e.payload ->> '$.conversation_kind' = 'direct'
               AND NOT EXISTS (SELECT 1 FROM invalidated_image_sources i WHERE i.seq = t.source_seq)
             ORDER BY t.source_seq DESC LIMIT 1",
        )
        .bind(person).bind(now_ms).bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation)
        .fetch_optional(conn).await
    }

    pub(crate) async fn consume_contact_thought(
        conn: &mut SqliteConnection,
        seq: i64,
    ) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE contact_thoughts SET consumed = 1 WHERE source_seq = ?")
            .bind(seq)
            .execute(conn)
            .await?;
        Ok(())
    }

    pub(crate) async fn save_contact_thought(
        conn: &mut SqliteConnection,
        person: &str,
        source_seq: i64,
        text: &str,
        expires_ms: i64,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO contact_thoughts(source_seq, person_key, thought, expires_ms)
             SELECT seq, ?, ?, ? FROM events WHERE seq = ?
               AND payload ->> '$.conversation_kind' = 'direct'
               AND payload ->> '$.kind' IN ('message','message.edit')
             ON CONFLICT(source_seq) DO NOTHING",
        )
        .bind(person)
        .bind(text)
        .bind(expires_ms)
        .bind(source_seq)
        .execute(conn)
        .await?;
        Ok(())
    }

    pub(crate) async fn set_contact_preference(
        conn: &mut SqliteConnection,
        person: &str,
        preference: &ContactPreference,
        now_ms: i64,
    ) -> Result<(), sqlx::Error> {
        sqlx::query("INSERT OR IGNORE INTO contact_preferences(person_key) VALUES (?)")
            .bind(person)
            .execute(&mut *conn)
            .await?;
        let query = match preference {
            ContactPreference::Mute => {
                sqlx::query("UPDATE contact_preferences SET muted = 1 WHERE person_key = ?")
            }
            ContactPreference::Resume => sqlx::query(
                "UPDATE contact_preferences SET muted = 0, snooze_until_ms = 0 WHERE person_key = ?",
            ),
            ContactPreference::Snooze { hours } => sqlx::query(
                "UPDATE contact_preferences SET snooze_until_ms = ? WHERE person_key = ?",
            )
            .bind(now_ms.saturating_add(i64::from(*hours) * 3_600_000)),
            ContactPreference::LessOften => sqlx::query(
                "UPDATE contact_preferences SET interval_multiplier = min(8, interval_multiplier * 2) WHERE person_key = ?",
            ),
            ContactPreference::MoreOften => sqlx::query(
                "UPDATE contact_preferences SET interval_multiplier = max(1, interval_multiplier / 2) WHERE person_key = ?",
            ),
        };
        query.bind(person).execute(conn).await?;
        Ok(())
    }

    /// Reserves the proactive cloud call and consumes one opportunity together.
    /// A crash after commit spends that opportunity, so it cannot produce another greeting on restart.
    pub async fn claim_contact(
        &self,
        person: &str,
        scope: &Scope,
        now_ms: i64,
        utc_day: &str,
        budget: &Budget,
    ) -> Result<Option<ContactClaim>, sqlx::Error> {
        let mut txn = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let inbound: Option<i64> = sqlx::query_scalar(
            "WITH room AS (
                SELECT e.* FROM events e WHERE client_id = ?1 AND account = ?2
                  AND json_extract(payload,'$.conversation') = ?3
                  AND NOT EXISTS (SELECT 1 FROM contact_claims c WHERE c.event_seq = e.seq)
             ), last_message AS (
                SELECT m.* FROM room m WHERE m.payload ->> '$.kind' = 'message'
                  AND NOT EXISTS (SELECT 1 FROM room r WHERE r.seq > m.seq
                    AND r.payload ->> '$.kind' = 'message.retract'
                    AND r.payload ->> '$.relates_to' = m.external_id)
                ORDER BY m.seq DESC LIMIT 1
             ), replies AS (
                SELECT a.* FROM actions a JOIN room r ON r.seq = a.event_seq
                WHERE a.payload ->> '$.tool' IS NULL AND a.payload ->> '$.client_id' = ?1
                  AND a.payload ->> '$.account' = ?2 AND a.payload ->> '$.conversation' = ?3
             )
             SELECT m.seq FROM last_message m
             LEFT JOIN contact_preferences pref ON pref.person_key = ?4
             WHERE m.payload ->> '$.conversation_kind' = 'direct'
               AND NOT EXISTS (SELECT 1 FROM room r WHERE r.seq >= m.seq AND
                   COALESCE(r.payload ->> '$.conversation_kind', 'direct') != 'direct')
               AND COALESCE(pref.muted, 0) = 0 AND COALESCE(pref.snooze_until_ms, 0) <= ?5
               AND NOT EXISTS (SELECT 1 FROM room r WHERE r.received_ms > ?6)
               AND NOT EXISTS (SELECT 1 FROM room r JOIN pending_events p USING(seq))
               AND NOT EXISTS (SELECT 1 FROM room r JOIN turn_continuations t ON t.turn_id = r.seq)
               AND EXISTS (SELECT 1 FROM replies a JOIN turn_events te ON te.turn_id = a.event_seq
                   JOIN room r ON r.seq = te.event_seq
                   WHERE a.status = 'succeeded' AND r.payload ->> '$.conversation_kind' = 'direct'
                     AND r.payload ->> '$.kind' = 'message')
               AND NOT EXISTS (SELECT 1 FROM replies WHERE status IN ('pending','in_flight') OR completed_ms > ?6)
               AND NOT EXISTS (SELECT 1 FROM contact_claims c WHERE c.person_key = ?4 AND
                   (c.claimed_ms + ?7 * COALESCE(pref.interval_multiplier, 1) > ?5
                    OR (m.seq <= c.event_seq AND EXISTS (
                       SELECT 1 FROM actions a WHERE a.event_seq = c.event_seq
                       AND a.status IN ('pending','in_flight','succeeded','unknown')))))",
        ).bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation).bind(person).bind(now_ms)
         .bind(now_ms.saturating_sub(DAY_MS)).bind(WEEK_MS)
         .fetch_optional(&mut *txn).await?;
        let Some(inbound_seq) = inbound else {
            return Ok(None);
        };
        if !Self::reserve_cloud_call_on(&mut txn, utc_day, true, budget).await? {
            return Ok(None);
        }
        let thought = Self::find_contact_thought(&mut txn, person, scope, now_ms).await?;
        // The private claim row (and never the event's kind) authenticates this trigger.
        let (seq, payload): (i64, String) = sqlx::query_as(
            "INSERT INTO events(client_id, account, external_id, received_ms, payload)
             SELECT ?1, ?2, id, ?4, json_object('account', ?2, 'conversation', ?3,
                'external_event_id', id, 'kind','host.contact','actor','host',
                'conversation_kind','direct','content',json_object())
             FROM (SELECT 'host.contact.' || hex(randomblob(16)) AS id LIMIT 1)
             RETURNING seq, payload",
        )
        .bind(&scope.client_id)
        .bind(&scope.account)
        .bind(&scope.conversation)
        .bind(now_ms)
        .fetch_one(&mut *txn)
        .await?;
        sqlx::query("INSERT INTO contact_claims(event_seq,person_key,inbound_seq,thought_seq,claimed_ms) VALUES(?,?,?,?,?)")
            .bind(seq).bind(person).bind(inbound_seq).bind(thought.as_ref().map(|(id,_)| *id)).bind(now_ms)
            .execute(&mut *txn).await?;
        sqlx::query("INSERT INTO turns(event_seq,outcome) VALUES(?,'contact_claimed')")
            .bind(seq)
            .execute(&mut *txn)
            .await?;
        sqlx::query("INSERT INTO turn_events(turn_id,event_seq) VALUES(?,?)")
            .bind(seq)
            .bind(seq)
            .execute(&mut *txn)
            .await?;
        if let Some((id, _)) = &thought {
            Self::consume_contact_thought(&mut txn, *id).await?;
        }
        let trigger = Self::decode_pending(seq, scope.client_id.clone(), &payload)?;
        txn.commit().await?;
        Ok(Some(ContactClaim {
            trigger,
            thought: thought.map(|(_, text)| text),
        }))
    }
}
