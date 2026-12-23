//! Only the owner can approve a workspace image for all audiences. Adapter
//! collections are scoped to the original room and depend on a live source.
use super::Inbox;
use crate::catalog::Scope;
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Debug, Serialize)]
pub struct Sticker {
    pub id: i64,
    pub path: String,
    pub digest: String,
    pub mime: String,
    pub description: String,
    pub uses: i64,
    pub last_used_ms: Option<i64>,
    pub shared: bool,
}
type Row = (i64, String, String, String, String, i64, Option<i64>, bool);
fn sticker((id, path, digest, mime, description, uses, last_used_ms, shared): Row) -> Sticker {
    Sticker {
        id,
        path,
        digest,
        mime,
        description,
        uses,
        last_used_ms,
        shared,
    }
}
const VISIBLE: &str = "SELECT id,path,digest,mime,description,uses,last_used_ms,source_seq IS NULL
    FROM stickers s WHERE ((client_id=?1 AND account=?2 AND conversation=?3) OR source_seq IS NULL)
    AND (source_seq IS NULL OR NOT EXISTS(SELECT 1 FROM invalidated_image_sources i WHERE i.seq=s.source_seq))";

impl Inbox {
    pub async fn save_sticker(
        &self,
        source: Option<(&Scope, i64)>,
        path: &str,
        digest: &str,
        mime: &str,
        description: &str,
    ) -> Result<Option<i64>, sqlx::Error> {
        let normalized: String = description
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let description: String = normalized
            .chars()
            .filter(|c| !c.is_control())
            .take(96)
            .collect();
        let description = description.trim();
        if description.is_empty() {
            return Ok(None);
        }
        let (client, account, room, seq) = source.map_or(("", "", "", None), |(scope, seq)| {
            (
                scope.client_id.as_str(),
                scope.account.as_str(),
                scope.conversation.as_str(),
                Some(seq),
            )
        });
        // Re-approving the same digest updates its metadata, never the image behind an ID.
        sqlx::query_scalar("INSERT INTO stickers(client_id,account,conversation,source_seq,path,digest,mime,description)
            SELECT ?1,?2,?3,?4,?5,?6,?7,?8 WHERE ?4 IS NULL OR EXISTS (
                SELECT 1 FROM events WHERE seq=?4 AND client_id=?1 AND account=?2 AND payload ->> '$.conversation'=?3
                AND NOT EXISTS(SELECT 1 FROM invalidated_image_sources WHERE seq=?4))
            ON CONFLICT(client_id,account,conversation,digest) DO UPDATE SET
              path=excluded.path,source_seq=excluded.source_seq,description=excluded.description RETURNING id")
            .bind(client).bind(account).bind(room).bind(seq).bind(path).bind(digest).bind(mime).bind(description).fetch_optional(&self.0).await
    }

    pub async fn sticker(&self, scope: &Scope, id: i64) -> Result<Option<Sticker>, sqlx::Error> {
        Ok(sqlx::query_as::<_, Row>(&format!("{VISIBLE} AND id=?4"))
            .bind(&scope.client_id)
            .bind(&scope.account)
            .bind(&scope.conversation)
            .bind(id)
            .fetch_optional(&self.0)
            .await?
            .map(sticker))
    }
    pub async fn sticker_library(&self, before: i64) -> Result<Vec<Value>, sqlx::Error> {
        let rows: Vec<String> = sqlx::query_scalar("SELECT json_object('id',id,'path',path,'description',description,'uses',uses,
            'last_used_ms',last_used_ms,'client_id',client_id,'account',account,'conversation',conversation,'shared',source_seq IS NULL)
            FROM stickers s WHERE id<? AND (source_seq IS NULL OR NOT EXISTS(SELECT 1 FROM invalidated_image_sources WHERE seq=s.source_seq))
            ORDER BY id DESC LIMIT 40").bind(before).fetch_all(&self.0).await?;
        Ok(rows
            .iter()
            .filter_map(|s| serde_json::from_str(s).ok())
            .collect())
    }
    pub async fn forget_sticker(&self, id: i64) -> Result<bool, sqlx::Error> {
        Ok(sqlx::query("DELETE FROM stickers WHERE id=?")
            .bind(id)
            .execute(&self.0)
            .await?
            .rows_affected()
            > 0)
    }
    pub async fn sticker_choices(
        &self,
        scope: &Scope,
        text: &str,
        now: i64,
    ) -> Result<Vec<Value>, sqlx::Error> {
        // Indexed recent windows keep the cost independent of other conversations.
        let mut matches = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for (client, account, room) in [
            (&*scope.client_id, &*scope.account, &*scope.conversation),
            ("", "", ""),
        ] {
            let rows: Vec<(i64, String, String, i64, Option<i64>)> = sqlx::query_as(
                "SELECT id,description,digest,uses,last_used_ms FROM stickers s
                WHERE client_id=? AND account=? AND conversation=?
                AND (source_seq IS NULL OR NOT EXISTS(SELECT 1 FROM invalidated_image_sources WHERE seq=s.source_seq))
                ORDER BY id DESC LIMIT 128")
                .bind(client).bind(account).bind(room).fetch_all(&self.0).await?;
            for (id, description, digest, uses, last) in rows {
                if !seen.insert(digest) || last.is_some_and(|ms| now.saturating_sub(ms) < 120_000) {
                    continue;
                }
                let score = relevance(&description, text);
                let preference = uses.min(5)
                    - if last.is_some_and(|ms| now.saturating_sub(ms) < 86_400_000) {
                        6
                    } else {
                        0
                    };
                matches.push((score, preference, id, description));
            }
        }
        matches.sort_unstable_by(|a, b| b.cmp(a));
        // Keep up to two wildcards so small sticker libraries stay discoverable.
        let mut wildcards = 0usize;
        Ok(matches
            .into_iter()
            .filter(|(score, ..)| {
                if *score > 0 {
                    true
                } else if wildcards < 2 {
                    wildcards += 1;
                    true
                } else {
                    false
                }
            })
            .take(6)
            .map(|(_, _, id, description)| json!({"id":id,"description":description}))
            .collect())
    }
}

fn relevance(description: &str, text: &str) -> i32 {
    let d = description.to_lowercase();
    let mut score = 0;
    for words in [
        &["困", "累", "睡", "早八", "熬夜", "晚安", "打哈欠"][..],
        &["哈哈", "好笑", "笑死", "乐了", "偷笑", "爆笑", "😂"],
        &["开心", "高兴", "庆祝", "太棒", "成功", "好耶", "撒花"],
        &["委屈", "难过", "伤心", "哭", "呜呜", "抱抱", "安慰"],
        &["无语", "无奈", "扶额", "尴尬", "离谱", "白眼"],
        &["生气", "愤怒", "气死", "炸毛"],
        &["喜欢", "爱你", "亲亲", "害羞", "心动", "贴贴"],
        &["惊讶", "震惊", "居然", "竟然", "震撼"],
        &["早安", "早上好", "你好", "打招呼", "挥手"],
    ] {
        if words.iter().any(|w| d.contains(w)) && words.iter().any(|w| text.contains(w)) {
            score += 6
        }
    }
    for tag in d
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| s.chars().count() >= 2)
    {
        if text.contains(tag) {
            score += 10
        } else if !tag.is_ascii()
            && tag
                .char_indices()
                .zip(
                    tag.char_indices()
                        .skip(2)
                        .map(|(i, _)| i)
                        .chain([tag.len()]),
                )
                .any(|((start, _), end)| text.contains(&tag[start..end]))
        {
            score += 2
        }
    }
    score
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn visibility_delivery_cooldown_and_source_retraction() {
        let dir = tempfile::tempdir().unwrap();
        let db = Inbox::open(&dir.path().join("stickers.db")).await.unwrap();
        let here = Scope {
            client_id: "c".into(),
            account: "bot".into(),
            conversation: "one".into(),
        };
        let other = Scope {
            conversation: "two".into(),
            ..here.clone()
        };
        sqlx::query(r#"INSERT INTO events VALUES(1,'c','bot','img','{"kind":"message","conversation":"one"}',1000)"#)
            .execute(&db.0).await.unwrap();
        let id = db
            .save_sticker(Some((&here, 1)), "secret.png", "hash", "image/png", "困猫")
            .await
            .unwrap()
            .unwrap();
        assert!(db.sticker(&other, id).await.unwrap().is_none());
        assert!(
            db.save_sticker(Some((&other, 1)), "secret.png", "hash", "image/png", "困猫")
                .await
                .unwrap()
                .is_none()
        );
        let shared = db
            .save_sticker(None, "other.png", "shared", "image/png", "哈哈")
            .await
            .unwrap()
            .unwrap();
        let items = db.sticker_choices(&here, "好累", 2000).await.unwrap();
        assert_eq!(items[0], json!({"id":id,"description":"困猫"}));
        assert_eq!(
            db.sticker_choices(&other, "好累", 2000).await.unwrap()[0]["id"],
            shared
        );
        sqlx::query("INSERT INTO actions(event_seq,step_no,ordinal,payload,status) VALUES(1,0,0,json_object('sticker_id',?), 'in_flight')")
            .bind(id).execute(&db.0).await.unwrap();
        sqlx::query("UPDATE actions SET status='succeeded',completed_ms=3000,result_data=json_object('message',json_object('sticker',json_object('id',?)))")
            .bind(id).execute(&db.0).await.unwrap();
        assert_eq!(db.sticker(&here, id).await.unwrap().unwrap().uses, 1);
        assert_eq!(
            db.sticker_choices(&here, "好累", 4000).await.unwrap().len(),
            1
        );
        assert_eq!(
            db.sticker_choices(&here, "好累", 605000)
                .await
                .unwrap()
                .len(),
            2
        );
        sqlx::query(r#"INSERT INTO events VALUES(2,'c','bot','del','{"kind":"message.retract","conversation":"one","relates_to":"img"}',700000)"#)
            .execute(&db.0).await.unwrap();
        assert!(db.sticker(&here, id).await.unwrap().is_none());
        assert!(db.forget_sticker(shared).await.unwrap());
        assert!(db.sticker_library(i64::MAX).await.unwrap().is_empty());
    }
}
