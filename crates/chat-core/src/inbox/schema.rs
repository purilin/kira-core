//! The on-disk user_version is the number of successfully applied migrations.
use sqlx::{Connection, Error, SqliteConnection};

pub(super) const MIGRATIONS: &[&str] = include!(concat!(env!("OUT_DIR"), "/migrations.rs"));

async fn version(db: &mut SqliteConnection) -> Result<usize, Error> {
    let version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(db)
        .await?;
    if version < 0 || version > MIGRATIONS.len() as i64 {
        return Err(Error::Protocol(format!(
            "unsupported database schema version {version} (host supports up to {})",
            MIGRATIONS.len()
        )));
    }
    Ok(version as usize)
}

pub(super) async fn migrate(db: &mut SqliteConnection) -> Result<(), Error> {
    if version(db).await? == MIGRATIONS.len() {
        return Ok(());
    }
    let mut tx = db.begin_with("BEGIN IMMEDIATE").await?;
    // Another process may have completed the upgrade while we waited.
    let start = version(&mut tx).await?;
    for sql in &MIGRATIONS[start..] {
        sqlx::raw_sql(sql).execute(&mut *tx).await?;
    }
    sqlx::query(&format!("PRAGMA user_version={}", MIGRATIONS.len()))
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}
