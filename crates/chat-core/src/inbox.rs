//! SQLite entry point. The private modules share one pool and the existing turn transactions.
mod admin;
mod admin_bus;
pub mod behavior;
mod memory;
mod schema;
pub(crate) use memory::MemoryDependencies;
pub use memory::{
    AdminCatalogFilter, AdminLibraryKind, AdminMemoryCategory, AdminMemoryChange, AdminMemoryError,
    AdminMemoryFilter, AdminRelationshipChange, AdminRelationshipCreate, Consolidation,
    DialogueGuidance, FollowUp, FollowUpIntent, GLOBAL_MEMORY_TARGET, GLOBAL_MEMORY_TOOL,
    GlobalMemoryQuery, GuidanceError, GuidanceUpdate, LabelMerge, MemoryFact, MemoryIdentity,
    MemoryJob, MemoryLabel, MemoryProposal, MemorySummary, SemanticEvidence, SemanticMemoryClaim,
};
mod batches;
mod lanes;
pub use lanes::ActiveConversation;
mod clients;
pub use clients::ActorScope;
pub(crate) mod chat_wait;
mod contact;
mod conversation_attention;
mod conversation_block;
#[cfg(test)]
mod migration_tests;
pub use contact::ContactClaim;
mod history;
pub mod life;
pub use history::HistoryQuery;
mod media;
mod speech;
mod stickers;
pub use stickers::Sticker;
mod outbox;
mod processing;
mod turns;
pub(crate) use turns::{Continuation, StepResult};

use crate::catalog::Scope;
// Keep the original event imports available to adapter and plugin authors.
pub use crate::event::{ConversationKind, ConversationOptions, Delivery, Event, Hint};
use serde::{Deserialize, Serialize};
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqliteSynchronous},
};
use std::path::Path;

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub seq: i64,
}

pub struct PendingEvent {
    pub seq: i64,
    pub client_id: String,
    pub event: Event,
}

#[derive(Clone)]
pub struct Inbox(SqlitePool, std::sync::Arc<Wakeups>);

#[derive(Default)]
struct Wakeups {
    select: tokio::sync::Mutex<()>,
    active: std::sync::Mutex<Vec<Scope>>,
    turns: tokio::sync::Notify,
    outbox: tokio::sync::Notify,
    receipts: std::sync::Mutex<std::collections::HashMap<i64, usize>>,
    admin_bus: admin_bus::AdminEventBus,
}

impl Inbox {
    pub async fn open(path: &Path) -> Result<Self, sqlx::Error> {
        #[cfg(test)]
        migration_tests::seed_new_test_database(path).await?;
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(std::time::Duration::from_secs(5))
            .pragma("temp_store", "MEMORY")
            .pragma("cache_size", "-8000")
            .pragma("mmap_size", "0")
            .foreign_keys(true);
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(6)
            .idle_timeout(std::time::Duration::from_secs(120))
            .connect_with(options)
            .await?;
        schema::migrate(&mut *pool.acquire().await?).await?;
        Ok(Self(pool, Default::default()))
    }

    pub async fn publish(&self, client_id: &str, event: &Event) -> Result<Receipt, sqlx::Error> {
        self.publish_inner(client_id, None, event)
            .await?
            .ok_or(sqlx::Error::RowNotFound)
    }

    /// Check the adapter credential in the write transaction, including on
    /// replay. A token can be revoked from a separate CLI process.
    pub async fn publish_authenticated(
        &self,
        client_id: &str,
        digest: &str,
        event: &Event,
    ) -> Result<Option<Receipt>, sqlx::Error> {
        self.publish_inner(client_id, Some(digest), event).await
    }

    async fn publish_inner(
        &self,
        client_id: &str,
        digest: Option<&str>,
        event: &Event,
    ) -> Result<Option<Receipt>, sqlx::Error> {
        let payload =
            serde_json::to_string(event).map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
        // FTS5 can read its schema while preparing the first INSERT on a pooled
        // connection. Reserve the writer first to avoid SQLITE_BUSY_SNAPSHOT.
        let mut transaction = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let inserted = sqlx::query_scalar::<_, i64>(
            "INSERT INTO events(client_id, account, external_id, payload, received_ms)
             SELECT ?1, ?2, ?3, ?4, CAST(unixepoch('subsec') * 1000 AS INTEGER)
             WHERE ?5 IS NULL OR EXISTS(SELECT 1 FROM clients WHERE id=?1 AND token_digest=?5)
             ON CONFLICT(client_id, account, external_id) DO NOTHING RETURNING seq",
        )
        .bind(client_id)
        .bind(&event.account)
        .bind(&event.external_event_id)
        .bind(payload)
        .bind(digest)
        .fetch_optional(&mut *transaction)
        .await?;
        let seq = match inserted {
            Some(seq) => {
                sqlx::query("INSERT INTO pending_events(seq) SELECT ? WHERE NOT EXISTS(
                    SELECT 1 FROM blocked_conversations WHERE client_id=? AND account=? AND conversation=?)")
                    .bind(seq).bind(client_id).bind(&event.account).bind(&event.conversation)
                    .execute(&mut *transaction)
                    .await?;
                Some(seq)
            }
            None => {
                sqlx::query_scalar(
                    "SELECT seq FROM events WHERE client_id=?1 AND account=?2 AND external_id=?3
                 AND (?4 IS NULL OR EXISTS(SELECT 1 FROM clients WHERE id=?1 AND token_digest=?4))",
                )
                .bind(client_id)
                .bind(&event.account)
                .bind(&event.external_event_id)
                .bind(digest)
                .fetch_optional(&mut *transaction)
                .await?
            }
        };
        transaction.commit().await?;
        if let Some(seq) = inserted {
            self.1.admin_bus.push("event", Some(seq), "waiting");
            self.1.turns.notify_one();
        }
        Ok(seq.map(|seq| Receipt { seq }))
    }

    pub async fn pending(&self, limit: u32) -> Result<Vec<PendingEvent>, sqlx::Error> {
        let rows: Vec<(i64, String, String, i64)> = sqlx::query_as(
            "SELECT e.seq, e.client_id, e.payload, e.received_ms FROM pending_events p JOIN events e ON p.seq = e.seq              ORDER BY e.seq LIMIT ?",
        ).bind(limit).fetch_all(&self.0).await?;
        rows.into_iter()
            .map(|(seq, client, payload, received)| {
                Self::decode_pending(seq, client, &payload, received)
            })
            .collect()
    }

    pub async fn unread_count(&self, target: &Scope) -> Result<u32, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT count(*) FROM pending_inputs WHERE client_id=? AND account=? AND room=?",
        )
        .bind(&target.client_id)
        .bind(&target.account)
        .bind(&target.conversation)
        .fetch_one(&self.0)
        .await
    }

    fn decode_pending(
        seq: i64,
        client_id: String,
        payload: &str,
        received_ms: i64,
    ) -> Result<PendingEvent, sqlx::Error> {
        let mut event: Event =
            serde_json::from_str(payload).map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
        event.conversation_options.received_ms = (received_ms > 0).then_some(received_ms);
        Ok(PendingEvent {
            seq,
            client_id,
            event,
        })
    }

    pub async fn observation_available(
        &self,
        day: &str,
        cap: u32,
        budget: &crate::config::Budget,
    ) -> Result<bool, sqlx::Error> {
        if cap == 0 || budget.proactive_cloud_calls_per_day == 0 {
            return Ok(false);
        }
        sqlx::query_scalar("SELECT NOT EXISTS(SELECT 1 FROM cloud_usage WHERE utc_day=? AND (observations>=? OR proactive>=? OR total>=?))")
          .bind(day).bind(cap).bind(budget.proactive_cloud_calls_per_day).bind(budget.total_cloud_calls_per_day).fetch_one(&self.0).await
    }

    pub async fn total_budget_spent(
        &self,
        day: &str,
        budget: &crate::config::Budget,
    ) -> Result<bool, sqlx::Error> {
        let used: Option<u32> = sqlx::query_scalar("SELECT total FROM cloud_usage WHERE utc_day=?")
            .bind(day)
            .fetch_optional(&self.0)
            .await?;
        Ok(used.unwrap_or_default() >= budget.total_cloud_calls_per_day)
    }

    pub async fn reserve_cloud_call(
        &self,
        utc_day: &str,
        proactive: bool,
        budget: &crate::config::Budget,
    ) -> Result<bool, sqlx::Error> {
        let mut conn = self.0.acquire().await?;
        Self::reserve_cloud_call_on(&mut conn, utc_day, proactive, budget).await
    }

    async fn reserve_cloud_call_on(
        conn: &mut sqlx::SqliteConnection,
        utc_day: &str,
        proactive: bool,
        budget: &crate::config::Budget,
    ) -> Result<bool, sqlx::Error> {
        Self::reserve_metered(conn, utc_day, proactive, budget, None).await
    }

    pub(crate) async fn reserve_step(
        &self,
        day: &str,
        proactive: bool,
        budget: &crate::config::Budget,
        cap: Option<u32>,
    ) -> Result<bool, sqlx::Error> {
        Self::reserve_metered(&mut *self.0.acquire().await?, day, proactive, budget, cap).await
    }

    async fn reserve_metered(
        conn: &mut sqlx::SqliteConnection,
        utc_day: &str,
        proactive: bool,
        budget: &crate::config::Budget,
        cap: Option<u32>,
    ) -> Result<bool, sqlx::Error> {
        if cap == Some(0) {
            return Ok(false);
        }
        let units = i64::from(proactive);
        let result = sqlx::query(
            "INSERT INTO cloud_usage(utc_day, total, proactive, observations)
             SELECT ?, 1, ?, ? WHERE ? > 0 AND ? <= ?
             ON CONFLICT(utc_day) DO UPDATE SET
               total = cloud_usage.total + 1, observations=cloud_usage.observations+excluded.observations,
               proactive = cloud_usage.proactive + excluded.proactive
             WHERE (excluded.observations=0 OR cloud_usage.observations<?) AND cloud_usage.total < ?
               AND (excluded.proactive = 0 OR cloud_usage.proactive < ?)",
        )
        .bind(utc_day)
        .bind(units)
        .bind(i64::from(cap.is_some()))
        .bind(budget.total_cloud_calls_per_day)
        .bind(units)
        .bind(budget.proactive_cloud_calls_per_day)
        .bind(cap.unwrap_or_default())
        .bind(budget.total_cloud_calls_per_day)
        .bind(budget.proactive_cloud_calls_per_day)
        .execute(conn)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn wait_for_turn(&self) {
        self.1.turns.notified().await;
    }

    pub async fn wait_for_outbox(&self) {
        self.1.outbox.notified().await;
    }

    pub async fn close(&self) {
        self.0.close().await;
    }
}
