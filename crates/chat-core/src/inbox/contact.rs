use super::{Inbox, PendingEvent};
use crate::{catalog::Scope, config::Budget, turn::ContactPreference};
use sqlx::SqliteConnection;

use crate::config::ContactPace;
const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

#[derive(Debug, PartialEq)]
struct Timing {
    away: i64,
    after_send: i64,
    after_silence: i64,
}

fn timing(pace: ContactPace, thought: bool, regular: bool) -> Timing {
    let (away, after_send) = match pace {
        ContactPace::Quiet => (4 * HOUR, 7 * DAY),
        ContactPace::Frequent => (45 * MINUTE, DAY),
        ContactPace::Adaptive if thought => (45 * MINUTE, DAY),
        ContactPace::Adaptive if regular => (75 * MINUTE, 30 * HOUR),
        ContactPace::Adaptive => (2 * HOUR, 2 * DAY),
    };
    // Silence means no delivery was attempted. Reconsider at a stable cadence
    // even if the same conversation has been quiet for several checks.
    let after_silence = match pace {
        ContactPace::Quiet => 6 * HOUR,
        ContactPace::Frequent => HOUR,
        ContactPace::Adaptive => 2 * HOUR,
    };
    Timing {
        away,
        after_send,
        after_silence,
    }
}

pub(super) struct ContactSource<'a> {
    pub person: &'a str,
    pub inbound_seq: i64,
    pub thought_seq: Option<i64>,
    pub check_no: u32,
}

pub struct ContactClaim {
    pub(crate) pause: Option<super::chat_wait::Check>,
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
             JOIN searchable_memory_events e ON e.seq = t.source_seq
             WHERE t.person_key = ? AND t.consumed = 0 AND t.expires_ms > ?
               AND e.client_id = ? AND e.account = ? AND json_extract(e.payload, '$.conversation') = ?
               AND e.payload ->> '$.conversation_kind' = 'direct'
             ORDER BY t.source_seq DESC LIMIT 1",
        )
        .bind(person).bind(now_ms).bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation)
        .fetch_optional(conn).await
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
    /// Interrupted attempts back off briefly. Delivery risk keeps the longer cooldown.
    pub async fn claim_contact(
        &self,
        person: &str,
        scope: &Scope,
        now_ms: i64,
        utc_day: &str,
        budget: &Budget,
    ) -> Result<Option<ContactClaim>, sqlx::Error> {
        self.claim_contact_with_pace(
            person,
            scope,
            now_ms,
            utc_day,
            budget,
            ContactPace::default(),
        )
        .await
    }

    pub async fn claim_contact_with_pace(
        &self,
        person: &str,
        scope: &Scope,
        now_ms: i64,
        utc_day: &str,
        budget: &Budget,
        pace: ContactPace,
    ) -> Result<Option<ContactClaim>, sqlx::Error> {
        if budget.proactive_cloud_calls_per_day == 0 {
            return Ok(None);
        }
        // Bound the scoring read. Eligibility, current contact preferences and
        // outstanding deliveries are still checked atomically below.
        let latest:Option<(i64,i64)>=sqlx::query_as("SELECT seq,received_ms FROM events WHERE client_id=? AND account=? AND json_extract(payload,'$.conversation')=?
            AND payload ->> '$.kind'='message' ORDER BY seq DESC LIMIT 1")
          .bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation).fetch_optional(&self.0).await?;
        let Some((last, at)) = latest else {
            return Ok(None);
        };
        if now_ms.saturating_sub(at) < 45 * MINUTE {
            return Ok(None);
        }
        let regular = if pace == ContactPace::Adaptive {
            sqlx::query_scalar("WITH recent AS MATERIALIZED (
                SELECT seq,received_ms FROM events WHERE client_id=?1 AND account=?2 AND json_extract(payload,'$.conversation')=?3
                ORDER BY seq DESC LIMIT 96)
             SELECT count(DISTINCT d.utc_day)>=2 FROM recent r CROSS JOIN direct_reply_turns d ON d.seq=r.seq
             WHERE r.received_ms>=?4 AND d.actor=(SELECT payload ->> '$.actor' FROM events WHERE seq=?5)")
                .bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation).bind(now_ms.saturating_sub(14*DAY)).bind(last).fetch_one(&self.0).await?
        } else {
            false
        };
        let mut txn = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let thought = Self::find_contact_thought(&mut txn, person, scope, now_ms).await?;
        let timing = timing(pace, thought.is_some(), regular);
        // A newer live message or a newer thought can resume the usual away
        // interval. A thought is still pending until delivery, so compare its
        // source against the claim to avoid accelerating every check.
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
               AND (?4 NOT LIKE 'relationship:%' OR EXISTS (
                   SELECT 1 FROM eligible_contact_relationships rel WHERE rel.person_key = ?4
                     AND rel.client_id = ?1 AND rel.account = ?2 AND rel.conversation = ?3
                     AND rel.actor = m.payload ->> '$.actor'))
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
               AND NOT EXISTS (SELECT 1 FROM conversation_scopes s JOIN chat_waits w ON w.anchor=s.last_seq
                   WHERE s.client_id=?1 AND s.account=?2 AND s.conversation=?3 AND w.expires_ms>?5)
               AND NOT EXISTS (SELECT 1 FROM contact_claims c WHERE c.person_key = ?4 AND
                   ((c.check_no=0 AND c.claimed_ms + CASE
                        WHEN EXISTS(SELECT 1 FROM actions a WHERE a.event_seq=c.event_seq AND a.status IN ('pending','in_flight','succeeded','unknown'))
                            THEN ?7 * COALESCE(pref.interval_multiplier, 1)
                        WHEN EXISTS(SELECT 1 FROM turns t WHERE t.event_seq=c.event_seq AND t.outcome='silent')
                            THEN CASE WHEN m.seq > c.event_seq OR ?9 > COALESCE(c.thought_seq,0)
                                      THEN ?10 ELSE ?8 END
                        ELSE 1800000 END > ?5)
                    OR (m.seq <= c.event_seq AND EXISTS (
                       SELECT 1 FROM actions a WHERE a.event_seq = c.event_seq
                       AND a.status IN ('pending','in_flight','succeeded','unknown')))))",
        ).bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation).bind(person).bind(now_ms)
         .bind(now_ms.saturating_sub(timing.away)).bind(timing.after_send).bind(timing.after_silence)
         .bind(thought.as_ref().map(|(seq,_)| *seq)).bind(timing.away)
         .fetch_optional(&mut *txn).await?;
        let Some(inbound_seq) = inbound else {
            return Ok(None);
        };
        if !Self::reserve_cloud_call_on(&mut txn, utc_day, true, budget).await? {
            return Ok(None);
        }
        let trigger = Self::insert_contact(
            &mut txn,
            scope,
            now_ms,
            ContactSource {
                person,
                inbound_seq,
                thought_seq: thought.as_ref().map(|(id, _)| *id),
                check_no: 0,
            },
        )
        .await?;
        txn.commit().await?;
        self.notify_admin("turn", None, "contact_claimed");
        Ok(Some(ContactClaim {
            trigger,
            pause: None,
            thought: thought.map(|(_, text)| text),
        }))
    }

    pub(super) async fn insert_contact(
        db: &mut SqliteConnection,
        scope: &Scope,
        now_ms: i64,
        source: ContactSource<'_>,
    ) -> Result<PendingEvent, sqlx::Error> {
        let ContactSource {
            person,
            inbound_seq,
            thought_seq,
            check_no,
        } = source;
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
        .fetch_one(&mut *db)
        .await?;
        sqlx::query("INSERT INTO contact_claims(event_seq,person_key,inbound_seq,thought_seq,claimed_ms,check_no) VALUES(?,?,?,?,?,?)")
            .bind(seq).bind(person).bind(inbound_seq).bind(thought_seq).bind(now_ms).bind(check_no)
            .execute(&mut *db).await?;
        sqlx::query("INSERT INTO turns(event_seq,outcome) VALUES(?,'contact_claimed')")
            .bind(seq)
            .execute(&mut *db)
            .await?;
        sqlx::query("INSERT INTO turn_events(turn_id,event_seq) VALUES(?,?)")
            .bind(seq)
            .bind(seq)
            .execute(&mut *db)
            .await?;

        let trigger = Self::decode_pending(seq, scope.client_id.clone(), &payload, now_ms)?;
        Ok(trigger)
    }
}

impl Inbox {
    pub(crate) async fn save_relationship(
        conn: &mut SqliteConnection,
        person: &str,
        source: i64,
        reason: &str,
        invited: bool,
    ) -> Result<bool, sqlx::Error> {
        let changed = sqlx::query("INSERT INTO contact_relationships(person_key,evidence_seq,reason,invited)
            SELECT ?1,seq,?3,?4 FROM contact_nomination_evidence WHERE seq=?2 AND (?4 OR repeated)
            ON CONFLICT(person_key) DO UPDATE SET evidence_seq=excluded.evidence_seq, reason=excluded.reason, invited=excluded.invited
            WHERE excluded.evidence_seq>=contact_relationships.evidence_seq
              AND (excluded.invited OR NOT contact_relationships.invited OR NOT EXISTS (
                  SELECT 1 FROM contact_nomination_evidence n WHERE n.seq=contact_relationships.evidence_seq))")
            .bind(person).bind(source).bind(reason).bind(invited).execute(conn).await?;
        Ok(changed.rows_affected() > 0)
    }

    pub async fn relationship_routes(
        &self,
    ) -> Result<Vec<crate::config::ContactRoute>, sqlx::Error> {
        let rows: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT r.person_key,r.client_id,r.account,r.conversation
             FROM eligible_contact_relationships r
             LEFT JOIN contact_preferences p USING(person_key)
             WHERE COALESCE(p.muted,0) = 0
                AND COALESCE(p.snooze_until_ms,0) <= CAST(unixepoch('subsec') * 1000 AS INTEGER)
             ORDER BY (SELECT max(c.claimed_ms) FROM contact_claims c WHERE c.person_key = r.person_key),
               r.evidence_seq DESC")
             .fetch_all(&self.0).await?;
        Ok(rows
            .into_iter()
            .map(
                |(person, client_id, account, conversation)| crate::config::ContactRoute {
                    person,
                    scope: Scope {
                        client_id,
                        account,
                        conversation,
                    },
                },
            )
            .collect())
    }

    pub async fn relationship_available(
        &self,
        person: &str,
        scope: &Scope,
    ) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM eligible_contact_relationships r
            WHERE r.person_key=?1 AND r.client_id=?2 AND r.account=?3 AND r.conversation=?4
              AND r.actor = (SELECT e.payload ->> '$.actor' FROM events e
                 WHERE e.client_id=?2 AND e.account=?3 AND json_extract(e.payload,'$.conversation')=?4
                   AND e.payload ->> '$.kind'='message' ORDER BY e.seq DESC LIMIT 1))")
            .bind(person).bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation)
            .fetch_one(&self.0).await
    }
}
