//! Editable label catalog, with conversation-only proposals until adopted.

use super::{Inbox, episodes::grounded_excerpt};
use serde::{Deserialize, Serialize};
use sqlx::SqliteConnection;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryLabel {
    pub id: String,
    pub name: String,
    pub description: String,
    pub enabled: bool,
    pub aliases: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LabelMerge {
    pub from: String,
    pub into: String,
}

fn alias(text: &str) -> Option<String> {
    let text = text.trim();
    (text.len() <= 64
        && text
            .chars()
            .filter(|ch| ch.is_alphanumeric())
            .take(2)
            .count()
            == 2
        && !text.chars().any(char::is_control))
    .then(|| text.to_lowercase())
}

impl Inbox {
    pub async fn memory_labels(&self) -> Result<Vec<MemoryLabel>, sqlx::Error> {
        let rows: Vec<(String, String, String, bool)> =
            sqlx::query_as("SELECT id,name,description,enabled FROM memory_labels ORDER BY id")
                .fetch_all(&self.0)
                .await?;
        let aliases: Vec<(String, String)> =
            sqlx::query_as("SELECT label_id,alias FROM memory_label_aliases ORDER BY alias")
                .fetch_all(&self.0)
                .await?;
        Ok(rows
            .into_iter()
            .map(|(id, name, description, enabled)| {
                let aliases = aliases
                    .iter()
                    .filter(|(owner, _)| owner == &id)
                    .map(|(_, alias)| alias.clone())
                    .collect();
                MemoryLabel {
                    id,
                    name,
                    description,
                    enabled,
                    aliases,
                }
            })
            .collect())
    }

    pub async fn set_memory_label(&self, label: &MemoryLabel) -> Result<bool, sqlx::Error> {
        if label.id.is_empty()
            || label.id.len() > 48
            || !label
                .id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b))
            || label.name.trim().is_empty()
            || label.description.len() > 240
            || label.aliases.len() > 16
        {
            return Ok(false);
        }
        let Some(mut aliases) = label
            .aliases
            .iter()
            .chain([&label.name, &label.id])
            .map(|s| alias(s))
            .collect::<Option<Vec<_>>>()
        else {
            return Ok(false);
        };
        aliases.sort_unstable();
        aliases.dedup();
        let mut tx = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let old_name: Option<String> =
            sqlx::query_scalar("SELECT name FROM memory_labels WHERE id=?")
                .bind(&label.id)
                .fetch_optional(&mut *tx)
                .await?;
        if let Some(old) = old_name.as_deref().and_then(alias)
            && !aliases.contains(&old)
        {
            aliases.push(old);
        }
        for term in &aliases {
            let taken: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM memory_label_aliases WHERE alias=? AND label_id<>?)",
            )
            .bind(term)
            .bind(&label.id)
            .fetch_one(&mut *tx)
            .await?;
            if taken {
                return Ok(false);
            }
        }
        sqlx::query(
            "INSERT INTO memory_labels VALUES (?,?,?,?) ON CONFLICT(id) DO UPDATE SET
             name=excluded.name,description=excluded.description,enabled=excluded.enabled",
        )
        .bind(&label.id)
        .bind(label.name.trim())
        .bind(label.description.trim())
        .bind(label.enabled)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM memory_label_aliases WHERE label_id=?")
            .bind(&label.id)
            .execute(&mut *tx)
            .await?;
        for term in &aliases {
            sqlx::query("INSERT INTO memory_label_aliases VALUES (?,?)")
                .bind(term)
                .bind(&label.id)
                .execute(&mut *tx)
                .await?;
            if label.enabled {
                sqlx::query("UPDATE memory_interests SET label=? WHERE label=?")
                    .bind(&label.id)
                    .bind(format!("~{term}"))
                    .execute(&mut *tx)
                    .await?;
            }
        }
        tx.commit().await?;
        Ok(true)
    }

    pub async fn merge_memory_labels(&self, merge: &LabelMerge) -> Result<bool, sqlx::Error> {
        if merge.from == merge.into {
            return Ok(false);
        }
        let mut tx = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM memory_labels WHERE enabled AND id IN (?,?)")
                .bind(&merge.from)
                .bind(&merge.into)
                .fetch_one(&mut *tx)
                .await?;
        if count != 2 {
            return Ok(false);
        }
        sqlx::query("UPDATE memory_label_aliases SET label_id=? WHERE label_id=?")
            .bind(&merge.into)
            .bind(&merge.from)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE memory_interests SET label=? WHERE label=?")
            .bind(&merge.into)
            .bind(&merge.from)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE memory_labels SET enabled=0 WHERE id=?")
            .bind(&merge.from)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }
}

pub(super) async fn resolve_label(
    conn: &mut SqliteConnection,
    proposed: &str,
    evidence: &[&str],
) -> Result<Option<String>, sqlx::Error> {
    let Some(key) = alias(proposed) else {
        return Ok(None);
    };
    let known: Option<(String, bool)> = sqlx::query_as(
        "SELECT l.id,l.enabled FROM memory_label_aliases a JOIN memory_labels l ON l.id=a.label_id WHERE a.alias=?"
    ).bind(&key).fetch_optional(&mut *conn).await?;
    match known {
        Some((id, true)) => {
            let terms: Vec<String> =
                sqlx::query_scalar("SELECT alias FROM memory_label_aliases WHERE label_id=?")
                    .bind(&id)
                    .fetch_all(conn)
                    .await?;
            Ok(evidence
                .iter()
                .any(|text| {
                    terms
                        .iter()
                        .any(|term| grounded_excerpt(text, term).is_some())
                })
                .then_some(id))
        }
        Some(_) => Ok(None),
        None => Ok(evidence
            .iter()
            .any(|text| grounded_excerpt(text, proposed).is_some())
            .then(|| format!("~{key}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn topics_can_be_adopted_renamed_and_merged_with_grounded_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let db = Inbox::open(&dir.path().join("db")).await.unwrap();
        let mut conn = db.0.acquire().await.unwrap();
        assert_eq!(
            resolve_label(&mut conn, "机械键盘", &["我试了一把机械键盘"])
                .await
                .unwrap()
                .as_deref(),
            Some("~机械键盘")
        );
        assert!(
            resolve_label(&mut conn, "机械键盘", &["我在煮饭"])
                .await
                .unwrap()
                .is_none()
        );
        drop(conn);

        let mut label = MemoryLabel {
            id: "keyboards".into(),
            name: "机械键盘".into(),
            description: "Mechanical keyboards".into(),
            enabled: true,
            aliases: vec!["机键".into()],
        };
        assert!(db.set_memory_label(&label).await.unwrap());
        label.name = "机械式键盘".into();
        assert!(db.set_memory_label(&label).await.unwrap());
        let mut conn = db.0.acquire().await.unwrap();
        assert_eq!(
            resolve_label(&mut conn, "keyboards", &["我试了一把机械键盘"])
                .await
                .unwrap()
                .as_deref(),
            Some("keyboards")
        );
        drop(conn);
        label.id = "other".into();
        assert!(!db.set_memory_label(&label).await.unwrap());

        let target = MemoryLabel {
            id: "hardware".into(),
            name: "电脑硬件".into(),
            description: "Computer hardware".into(),
            enabled: true,
            aliases: vec![],
        };
        assert!(db.set_memory_label(&target).await.unwrap());
        assert!(
            db.merge_memory_labels(&LabelMerge {
                from: "keyboards".into(),
                into: "hardware".into()
            })
            .await
            .unwrap()
        );
        let mut conn = db.0.acquire().await.unwrap();
        assert_eq!(
            resolve_label(&mut conn, "机械键盘", &["我试了一把机械键盘"])
                .await
                .unwrap()
                .as_deref(),
            Some("hardware")
        );
    }
}
