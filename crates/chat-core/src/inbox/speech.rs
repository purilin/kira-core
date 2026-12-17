use super::Inbox;

impl Inbox {
    pub async fn reserve_speech(&self, day: &str, limit: u32) -> Result<bool, sqlx::Error> {
        let result = sqlx::query(
            "INSERT INTO speech_usage(utc_day,calls) SELECT ?1,1 WHERE ?2>0
          ON CONFLICT(utc_day) DO UPDATE SET calls=calls+1 WHERE calls<?2",
        )
        .bind(day)
        .bind(limit)
        .execute(&self.0)
        .await?;
        Ok(result.rows_affected() == 1)
    }
    pub async fn release_speech(&self, day: &str) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE speech_usage SET calls=CASE WHEN calls>0 THEN calls-1 ELSE 0 END WHERE utc_day=?1",
        )
        .bind(day)
        .execute(&self.0)
        .await?;
        Ok(())
    }
    pub async fn speech_used(&self, day: &str) -> Result<u32, sqlx::Error> {
        Ok(
            sqlx::query_scalar("SELECT calls FROM speech_usage WHERE utc_day=?")
                .bind(day)
                .fetch_optional(&self.0)
                .await?
                .unwrap_or(0),
        )
    }
}
