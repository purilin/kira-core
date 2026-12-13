//! SQLite entry point. The private modules share one pool and the existing turn transactions.
mod admin;
pub mod behavior;
mod memory;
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
    sqlite::{SqliteConnectOptions, SqliteJournalMode},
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
}

impl Inbox {
    pub async fn open(path: &Path) -> Result<Self, sqlx::Error> {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .foreign_keys(true);
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(6)
            .idle_timeout(std::time::Duration::from_secs(120))
            .connect_with(options)
            .await?;
        let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
        let version: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&mut *transaction)
            .await?;
        if version > 49 {
            return Err(sqlx::Error::Protocol(format!(
                "database schema version {version} is newer than this host"
            )));
        }
        if version == 0 {
            sqlx::raw_sql(include_str!("../migrations/0001_inbox.sql"))
                .execute(&mut *transaction)
                .await?;
        }
        if version < 2 {
            sqlx::raw_sql(include_str!("../migrations/0002_ordered_actions.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 2")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 3 {
            sqlx::raw_sql(include_str!("../migrations/0003_conversation_batches.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 3")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 4 {
            sqlx::raw_sql(include_str!("../migrations/0004_platform_tools.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 4")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 5 {
            sqlx::raw_sql(include_str!("../migrations/0005_turn_continuations.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 5")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 6 {
            sqlx::raw_sql(include_str!("../migrations/0006_turn_images.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 6")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 7 {
            sqlx::raw_sql(include_str!(
                "../migrations/0007_action_completion_time.sql"
            ))
            .execute(&mut *transaction)
            .await?;
            sqlx::query("PRAGMA user_version = 7")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 8 {
            sqlx::raw_sql(include_str!("../migrations/0008_social_contact.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 8")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 9 {
            sqlx::raw_sql(include_str!("../migrations/0009_relationships.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 9")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 10 {
            sqlx::raw_sql(include_str!("../migrations/0010_same_scope.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 10")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 11 {
            sqlx::raw_sql(include_str!("../migrations/0011_memory.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 11")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 12 {
            sqlx::raw_sql(include_str!("../migrations/0012_media_projections.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 12")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 13 {
            sqlx::raw_sql(include_str!("../migrations/0013_memory_dependencies.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 13")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 14 {
            sqlx::raw_sql(include_str!("../migrations/0014_admin_events.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 14")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 15 {
            sqlx::raw_sql(include_str!("../migrations/0015_reply_pacing.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 15")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 16 {
            sqlx::raw_sql(include_str!("../migrations/0016_adapter_roles.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 16")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 17 {
            sqlx::raw_sql(include_str!("../migrations/0017_episodic_memory.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 17")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 18 {
            sqlx::raw_sql(include_str!("../migrations/0018_mutual_interactions.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 18")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 19 {
            sqlx::raw_sql(include_str!(
                "../migrations/0019_batched_profile_corrections.sql"
            ))
            .execute(&mut *transaction)
            .await?;
            sqlx::query("PRAGMA user_version = 19")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 20 {
            sqlx::raw_sql(include_str!("../migrations/0020_memory_context.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 20")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 21 {
            sqlx::raw_sql(include_str!("../migrations/0021_memory_labels.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 21")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 22 {
            sqlx::raw_sql(include_str!("../migrations/0022_global_memory_lookup.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 22")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 23 {
            sqlx::raw_sql(include_str!("../migrations/0023_admin_memory_editing.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 23")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 24 {
            sqlx::raw_sql(include_str!(
                "../migrations/0024_conversation_attention.sql"
            ))
            .execute(&mut *transaction)
            .await?;
            sqlx::query("PRAGMA user_version = 24")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 25 {
            sqlx::raw_sql(include_str!("../migrations/0025_group_people.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 25")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 26 {
            sqlx::raw_sql(include_str!("../migrations/0026_scheduler.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 26")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 27 {
            sqlx::raw_sql(include_str!("../migrations/0027_blocked_conversations.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 27")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 28 {
            sqlx::raw_sql(include_str!("../migrations/0028_event_change_lookups.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 28")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 29 {
            sqlx::raw_sql(include_str!("../migrations/0029_self_activity.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 29")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 30 {
            sqlx::raw_sql(include_str!("../migrations/0030_turn_processing.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 30")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 31 {
            sqlx::raw_sql(include_str!(
                "../migrations/0031_relationship_confidence.sql"
            ))
            .execute(&mut *transaction)
            .await?;
            sqlx::query("PRAGMA user_version = 31")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 32 {
            sqlx::raw_sql(include_str!("../migrations/0032_kira_relationships.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 32")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 33 {
            sqlx::raw_sql(include_str!("../migrations/0033_actor_scope.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 33")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 34 {
            sqlx::raw_sql(include_str!("../migrations/0034_image_generation.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 34")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 35 {
            sqlx::raw_sql(include_str!("../migrations/0035_room_history.sql"))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("PRAGMA user_version = 35")
                .execute(&mut *transaction)
                .await?;
        }
        if version < 36 {
            sqlx::raw_sql(include_str!("../migrations/0036_observation_budget.sql"))
                .execute(&mut *transaction)
                .await?;
        }
        if version < 37 {
            sqlx::raw_sql(include_str!("../migrations/0037_reply_media.sql"))
                .execute(&mut *transaction)
                .await?;
        }
        if version < 38 {
            sqlx::raw_sql(include_str!("../migrations/0038_group_familiarity.sql"))
                .execute(&mut *transaction)
                .await?;
        }
        if version < 39 {
            sqlx::raw_sql(include_str!("../migrations/0039_read_route.sql"))
                .execute(&mut *transaction)
                .await?;
        }
        if version < 40 {
            sqlx::raw_sql(include_str!("../migrations/0040_admin_reads.sql"))
                .execute(&mut *transaction)
                .await?;
        }
        if version < 41 {
            sqlx::raw_sql(include_str!("../migrations/0041_group_context.sql"))
                .execute(&mut *transaction)
                .await?;
        }
        if version < 42 {
            sqlx::raw_sql(include_str!("../migrations/0042_daily_life.sql"))
                .execute(&mut *transaction)
                .await?;
        }
        if version < 43 {
            sqlx::raw_sql(include_str!("../migrations/0043_experience.sql"))
                .execute(&mut *transaction)
                .await?;
        }
        if version < 44 {
            sqlx::raw_sql(include_str!("../migrations/0044_history_search.sql"))
                .execute(&mut *transaction)
                .await?;
        }
        if version < 45 {
            sqlx::raw_sql(include_str!("../migrations/0045_linked_recall.sql"))
                .execute(&mut *transaction)
                .await?;
        }
        if version < 46 {
            sqlx::raw_sql(include_str!("../migrations/0046_behavior.sql"))
                .execute(&mut *transaction)
                .await?;
        }
        if version < 47 {
            sqlx::raw_sql(include_str!("../migrations/0047_intent_followups.sql"))
                .execute(&mut *transaction)
                .await?;
        }
        if version < 48 {
            sqlx::raw_sql(include_str!("../migrations/0048_activity_window.sql"))
                .execute(&mut *transaction)
                .await?;
        }
        if version < 49 {
            sqlx::raw_sql(include_str!("../migrations/0049_search_attempts.sql"))
                .execute(&mut *transaction)
                .await?;
        }
        transaction.commit().await?;
        Ok(Self(pool, Default::default()))
    }

    pub async fn publish(&self, client_id: &str, event: &Event) -> Result<Receipt, sqlx::Error> {
        let payload =
            serde_json::to_string(event).map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
        // FTS5 can read its schema while preparing the first INSERT on a pooled
        // connection. Reserve the writer first to avoid SQLITE_BUSY_SNAPSHOT.
        let mut transaction = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let inserted = sqlx::query_scalar::<_, i64>(
            "INSERT INTO events(client_id, account, external_id, payload, received_ms) VALUES (?, ?, ?, ?, CAST(unixepoch('subsec') * 1000 AS INTEGER))              ON CONFLICT(client_id, account, external_id) DO NOTHING RETURNING seq",
        )
        .bind(client_id).bind(&event.account).bind(&event.external_event_id).bind(payload)
        .fetch_optional(&mut *transaction).await?;
        let seq = match inserted {
            Some(seq) => {
                sqlx::query("INSERT INTO pending_events(seq) SELECT ? WHERE NOT EXISTS(
                    SELECT 1 FROM blocked_conversations WHERE client_id=? AND account=? AND conversation=?)")
                    .bind(seq).bind(client_id).bind(&event.account).bind(&event.conversation)
                    .execute(&mut *transaction)
                    .await?;
                seq
            }
            None => sqlx::query_scalar(
                "SELECT seq FROM events WHERE client_id = ? AND account = ? AND external_id = ?",
            )
            .bind(client_id)
            .bind(&event.account)
            .bind(&event.external_event_id)
            .fetch_one(&mut *transaction)
            .await?,
        };
        transaction.commit().await?;
        if inserted.is_some() {
            self.1.turns.notify_one();
        }
        Ok(Receipt { seq })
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
