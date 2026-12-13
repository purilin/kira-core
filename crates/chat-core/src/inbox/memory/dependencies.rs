//! Track what influenced a turn so later invalidation can stop stale delivery.
use super::*;

impl Inbox {
    pub(crate) async fn record_memory_dependencies(
        conn: &mut SqliteConnection,
        turn_id: i64,
        dependencies: &MemoryDependencies,
    ) -> Result<(), sqlx::Error> {
        if let Some(id) = dependencies.guidance {
            sqlx::query("INSERT OR IGNORE INTO turn_dialogue_guidance VALUES (?,?)")
                .bind(turn_id)
                .bind(id)
                .execute(&mut *conn)
                .await?;
        }
        for source in &dependencies.observations {
            sqlx::query("INSERT OR IGNORE INTO turn_recent_observations VALUES (?,?)")
                .bind(turn_id)
                .bind(source)
                .execute(&mut *conn)
                .await?;
        }
        for source in &dependencies.global_events {
            sqlx::query("INSERT OR IGNORE INTO turn_global_memory_sources VALUES (?,'event',?)")
                .bind(turn_id)
                .bind(source)
                .execute(&mut *conn)
                .await?;
        }
        if let Some(reason) = dependencies.recall_reason {
            sqlx::query("INSERT OR IGNORE INTO turn_experience(turn_id,reason) VALUES (?,?)")
                .bind(turn_id)
                .bind(reason)
                .execute(&mut *conn)
                .await?;
        }
        for activity in &dependencies.self_activity {
            sqlx::query("INSERT OR IGNORE INTO turn_self_activity_sources VALUES (?,?)")
                .bind(turn_id)
                .bind(activity)
                .execute(&mut *conn)
                .await?;
        }
        if !dependencies.facts.is_empty() || !dependencies.episodes.is_empty() {
            Self::record_admin_memory_snapshot(conn, turn_id, dependencies.admin_revision).await?;
        }
        for id in &dependencies.facts {
            sqlx::query("INSERT OR IGNORE INTO turn_memory_facts(turn_id,fact_id) VALUES(?1,?2)")
                .bind(turn_id)
                .bind(id)
                .execute(&mut *conn)
                .await?;
        }
        if let Some((job, through)) = dependencies.summary {
            sqlx::query("INSERT OR IGNORE INTO turn_memory_summaries(turn_id,job_id,through_seq) VALUES(?1,?2,?3)")
                .bind(turn_id).bind(job).bind(through).execute(&mut *conn).await?;
        }
        for id in &dependencies.episodes {
            sqlx::query("INSERT INTO turn_memory_episodes VALUES (?,?) ON CONFLICT DO NOTHING")
                .bind(turn_id)
                .bind(id)
                .execute(&mut *conn)
                .await?;
        }
        Ok(())
    }

    pub(crate) async fn has_invalid_memory(
        conn: &mut SqliteConnection,
        turn_id: i64,
    ) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM invalid_turn_memory WHERE turn_id=?1 UNION ALL SELECT 1 FROM invalid_turn_episodes WHERE turn_id=?1 UNION ALL SELECT 1 FROM invalid_turn_guidance WHERE turn_id=?1 UNION ALL SELECT 1 FROM invalid_turn_observations WHERE turn_id=?1 UNION ALL SELECT 1 FROM invalid_turn_global_memory WHERE turn_id=?1 UNION ALL SELECT 1 FROM invalid_turn_admin_memory WHERE turn_id=?1)")
            .bind(turn_id)
            .fetch_one(conn)
            .await
    }

    pub(crate) async fn turn_memory_invalidated(&self, turn_id: i64) -> Result<bool, sqlx::Error> {
        let mut conn = self.0.acquire().await?;
        Self::has_invalid_memory(&mut conn, turn_id).await
    }
}
