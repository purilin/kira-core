use super::*;
impl Inbox {
    pub async fn set_affinity(&self, label: &str, value: i64) -> Result<(), Error> {
        if !(-1..=1).contains(&value) {
            return Err(Error::RowNotFound);
        }
        sqlx::query("INSERT INTO self_preferences VALUES (?,?) ON CONFLICT(label_id) DO UPDATE SET affinity=excluded.affinity")
       .bind(label).bind(value).execute(&self.0).await?;
        Ok(())
    }

    /// Distinct days of deliberate work count, passive mentions never count here.
    pub async fn self_interests(&self, now: i64) -> Result<Vec<Value>, Error> {
        let labels = self.memory_labels().await?;
        let preferences: std::collections::HashMap<String, i64> =
            sqlx::query_as("SELECT label_id,affinity FROM self_preferences")
                .fetch_all(&self.0)
                .await?
                .into_iter()
                .collect();
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT i.title,l.at_ms FROM behavior_log l JOIN current_intentions i ON i.id=l.intent
        WHERE l.at_ms BETWEEN ? AND ? AND i.status!='cancelled' AND i.kind!='revisit'
        AND l.reason IN ('completed','baseline','changed') ORDER BY l.id DESC LIMIT 128",
        )
        .bind(now - 60 * DAY)
        .bind(now)
        .fetch_all(&self.0)
        .await?;
        let mut all = Vec::new();
        for label in labels.into_iter().filter(|l| l.enabled) {
            let affinity = preferences.get(&label.id).copied().unwrap_or(0);
            let days: std::collections::BTreeSet<_> = rows
                .iter()
                .filter(|(t, _)| label.aliases.iter().any(|w| t.to_lowercase().contains(w)))
                .map(|(_, ms)| (now - ms) / DAY)
                .collect();
            let signal = days
                .iter()
                .take(7)
                .map(|d| 0.5_f64.powf(*d as f64 / 14.))
                .sum::<f64>();
            let score = if affinity < 0 {
                0
            } else {
                (affinity * 50 + (signal * 20.) as i64).min(100)
            };
            all.push(json!({"id":label.id,"name":label.name,"score":score,"affinity":affinity,"days":days.len()}));
        }
        all.sort_by_key(|v| std::cmp::Reverse(v["score"].as_i64()));
        Ok(all)
    }

    pub async fn behavior_overview(&self, now: i64) -> Result<Value, Error> {
        let mut data = self.read_intents(None, None, now).await?;
        data["interests"] = json!(self.self_interests(now).await?);
        let rows:Vec<(i64,i64,String,String)>=sqlx::query_as("SELECT l.intent,l.at_ms,l.status,l.reason FROM behavior_log l JOIN current_intentions i ON i.id=l.intent ORDER BY l.id DESC LIMIT 40").fetch_all(&self.0).await?;
        data["log"]=json!(rows.into_iter().map(|(id,at,status,reason)|json!({"id":id,"at":at,"state":status,"reason":reason})).collect::<Vec<_>>());
        let attention:Vec<(String,String,String,i64)>=sqlx::query_as("SELECT client_id,account,conversation,focus_until_ms FROM conversation_attention WHERE focus_until_ms>? ORDER BY focus_until_ms LIMIT 24").bind(now).fetch_all(&self.0).await?;
        data["focus"] = json!(attention);
        Ok(data)
    }

    pub async fn trim_intents(&self, now: i64) -> Result<(), Error> {
        sqlx::query("DELETE FROM intentions WHERE id IN (SELECT id FROM intentions WHERE status IN ('done','cancelled','failed') AND updated_ms<? LIMIT 64)").bind(now-60*DAY).execute(&self.0).await?;
        Ok(())
    }
}
