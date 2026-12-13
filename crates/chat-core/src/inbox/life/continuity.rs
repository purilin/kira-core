//! Ephemeral continuity, derived at read time. No platform, user, prompt or URL
//! is copied into a calendar entry or the planner's input.
use super::*;
use crate::inbox::MemoryDependencies;

const WINDOW: i64 = 15 * 60_000;

impl Inbox {
    pub async fn schedule_activity(
        &self,
        day: &Day,
        ms: i64,
        zone: &str,
    ) -> Result<Option<Value>, Error> {
        self.activity_context(day, ms, zone, &mut MemoryDependencies::default())
            .await
    }

    pub(super) async fn activity_context(
        &self,
        day: &Day,
        ms: i64,
        zone: &str,
        deps: &mut MemoryDependencies,
    ) -> Result<Option<Value>, Error> {
        let (date, clock) = local(ms, zone);
        let entry = &day.plan[day.index(&clock)];
        if day.day != date.to_string()
            || entry.edited
            || matches!(entry.slot.mode, Mode::Sleep | Mode::Meal)
        {
            return Ok(None);
        }
        // Only successful actions with a safe, fixed description. Do not treat
        // ordinary sends as interruptions or every conversation becomes "chatting".
        let row: Option<(i64, i64, i64, String)> = sqlx::query_as(
            "SELECT id,turn_id,at_ms,kind FROM experience_activity WHERE at_ms>?1 AND at_ms<=?2
           AND kind IN ('web_search','web_fetch','image_generate','published','commented')
           UNION ALL
           SELECT 0,coalesce(source_seq,0),updated_ms,kind FROM current_intentions
           WHERE updated_ms>?1 AND updated_ms<=?2 AND status='done' AND reason='completed'
           AND kind IN ('create','task','research')
           ORDER BY 3 DESC,1 DESC LIMIT 1",
        )
        .bind(ms - WINDOW)
        .bind(ms)
        .fetch_optional(&self.0)
        .await?;
        let Some((id, turn, at, kind)) = row else {
            return Ok(None);
        };
        let (when, time) = local(at, zone);
        if when != date || time < entry.slot.start {
            return Ok(None);
        }
        let activity = match kind.as_str() {
            "research" => "刚整理完研究资料",
            "task" => "刚整理完一些文字",
            "create" => "刚写完一份文稿",
            "web_search" => "刚查过资料",
            "web_fetch" => "刚看过网页",
            "image_generate" => "刚画完图",
            "published" => "刚发过动态",
            "commented" => "刚回过评论",
            _ => return Ok(None),
        };
        if id > 0 {
            deps.self_activity.push(id)
        }
        if turn > 0 {
            deps.global_events.push(turn);
        }
        Ok(Some(
            json!({"activity":activity,"time":time,"minutes_ago":(ms-at)/60_000}),
        ))
    }

    // Optional, once per planning round. Only indexes into the already approved
    // menu are returned, including for topics mentioned in shareable messages.
    pub async fn planning_signals(
        &self,
        request: &Planning,
        ms: i64,
        zone: &str,
    ) -> Result<Value, Error> {
        self.planning_context(request, ms, zone, true).await
    }
    pub async fn planning_context(
        &self,
        request: &Planning,
        ms: i64,
        zone: &str,
        global: bool,
    ) -> Result<Value, Error> {
        let mut topics = std::collections::HashSet::new();
        let mut reserved = std::collections::BTreeSet::new();
        if global {
            let since = ms - 86_400_000;
            topics = self.recent_activity_terms(since, ms).await?;
            let tools: Vec<String> = sqlx::query_scalar(
                "SELECT kind FROM experience_activity
             WHERE at_ms BETWEEN ? AND ? AND kind IN ('image_generate','web_fetch','web_search')
             ORDER BY at_ms DESC,id DESC LIMIT 12",
            )
            .bind(since)
            .bind(ms)
            .fetch_all(&self.0)
            .await?;
            for tool in tools {
                let words: &[&str] = if tool == "image_generate" {
                    &["画画", "绘画", "插画", "画稿", "灵感"]
                } else {
                    &["阅读", "查资料", "读书", "学点"]
                };
                topics.extend(words.iter().map(|v| v.to_string()));
            }
            let due:Vec<i64>=sqlx::query_scalar("SELECT f.due_ms FROM direct_follow_ups f
           JOIN searchable_memory_events e ON e.seq=f.source_seq
           WHERE f.state='open' AND f.due_ms BETWEEN ? AND ? AND f.expires_ms>? ORDER BY f.due_ms LIMIT 16")
           .bind(ms).bind(ms+86_400_000).bind(ms).fetch_all(&self.0).await?;

            for time in due {
                let (date, clock) = local(time, zone);
                if date.to_string() == request.day.day {
                    reserved.insert(request.day.index(&clock));
                }
            }
        }
        let interests = self.self_interests(ms).await?;
        let labels = self.memory_labels().await?;
        let mut avoided = Vec::new();
        for label in labels {
            if let Some(row) = interests.iter().find(|r| r["id"] == label.id) {
                if row["affinity"] == -1 {
                    avoided.extend(label.aliases);
                } else if row["affinity"] == 1 || global && row["score"].as_i64().unwrap_or(0) > 0 {
                    topics.extend(label.aliases);
                }
            }
        }
        let mut avoid = Vec::new();
        let mut related = Vec::new();
        for slot in request.input["candidates"].as_array().into_iter().flatten() {
            for (i, text) in slot["choices"].as_array().into_iter().flatten().enumerate() {
                let choice = text.as_str().unwrap_or_default().to_lowercase();
                if avoided.iter().any(|term| choice.contains(term)) {
                    avoid.push(json!([slot["slot"], i]));
                } else if topics.iter().any(|term| choice.contains(term)) {
                    related.push(json!([slot["slot"], i]))
                }
            }
        }
        Ok(json!({"avoid_choices":avoid,"related_choices":related,"commitment_slots":reserved}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Budget;
    #[tokio::test]
    async fn receipts_summarize_without_parameters_and_expire_or_disappear_on_block() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Inbox::open(&tmp.path().join("db")).await.unwrap();
        let now =
            Timestamp::now().as_millisecond().div_euclid(86_400_000) * 86_400_000 + 9 * 3_600_000;
        let (today, clock) = local(now, "UTC");
        let (rev, mut settings) = db.routine().await.unwrap();
        settings.autonomous = true;
        settings.jitter = 0;
        assert!(
            db.save_routine(rev, &settings, today, &clock)
                .await
                .unwrap()
        );
        let event=serde_json::from_value(json!({"kind":"message","account":"bot","conversation":"dm","actor":"someone","external_event_id":"1","conversation_kind":"direct","content":{"text":"private"}})).unwrap();
        let seq = db.publish("test", &event).await.unwrap().seq;
        sqlx::query("INSERT INTO actions(event_seq,step_no,ordinal,payload,status,completed_ms) VALUES (?,0,0,?,'succeeded',?),(?,0,1,?,'unknown',?)")
            .bind(seq).bind(json!({"client_id":"host:image_generation","tool":"image_generate","arguments":{"prompt":"private"}}).to_string()).bind(now-1)
            .bind(seq).bind(json!({"client_id":"host:web","tool":"web_fetch"}).to_string()).bind(now).execute(&db.0).await.unwrap();
        let mut deps = MemoryDependencies::default();
        let base = db
            .life_context(now, "UTC", false, &mut deps)
            .await
            .unwrap()
            .content;
        assert!(base.get("recent_activity").is_none());
        assert!(deps.global_events.is_empty());
        let data = db
            .life_context(now, "UTC", true, &mut deps)
            .await
            .unwrap()
            .content;
        assert_eq!(data["recent_activity"]["activity"], "刚画完图");
        assert!(!data.to_string().contains("private"));
        assert_eq!(deps.global_events, [seq]);
        let day = db.life_now(now, "UTC").await.unwrap().unwrap().0;
        assert!(
            db.schedule_activity(&day, now + WINDOW, "UTC")
                .await
                .unwrap()
                .is_none()
        );
        db.change_intent(
            None,
            &crate::inbox::behavior::Change {
                op: "add".into(),
                kind: "create".into(),
                title: "private task".into(),
                ..Default::default()
            },
            now,
        )
        .await
        .unwrap();
        let job = db.claim_intent(now).await.unwrap().unwrap();
        db.finish_intent(
            &job,
            crate::inbox::behavior::Progress::Complete("private result".into()),
            now,
        )
        .await
        .unwrap();
        let hint = db
            .schedule_activity(&day, now, "UTC")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(hint["activity"], "刚写完一份文稿");
        assert!(!hint.to_string().contains("private"));
        assert!(
            db.life_context(now, "UTC", false, &mut deps)
                .await
                .unwrap()
                .content
                .get("recent_activity")
                .is_none()
        );
        db.trim_intents(now + 61 * 86400000).await.unwrap();
        let plan = db
            .claim_planning(
                now,
                "UTC",
                "day",
                &Budget {
                    total_cloud_calls_per_day: 5,
                    proactive_cloud_calls_per_day: 0,
                },
            )
            .await
            .unwrap()
            .unwrap();
        let signals = db.planning_signals(&plan, now, "UTC").await.unwrap();
        assert!(
            signals["related_choices"]
                .as_array()
                .unwrap()
                .contains(&json!([3, 0]))
        );
        assert!(!signals.to_string().contains("private"));
        sqlx::query("INSERT INTO blocked_conversations VALUES ('test','bot','dm')")
            .execute(&db.0)
            .await
            .unwrap();
        assert!(
            db.schedule_activity(&day, now, "UTC")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            db.planning_signals(&plan, now, "UTC").await.unwrap()["related_choices"],
            json!([])
        );
    }
}
