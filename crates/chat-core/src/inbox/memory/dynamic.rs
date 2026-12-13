use super::{Inbox, MemoryDependencies, MemoryIdentity, PRIVATE_ACTOR};
use crate::{catalog::Scope, context::HistoryItem};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Serialize)]
pub struct DialogueGuidance {
    pub id: i64,
    pub revision: i64,
    pub body: Option<String>,
    pub updated_ms: i64,
}

impl sqlx::FromRow<'_, sqlx::sqlite::SqliteRow> for DialogueGuidance {
    fn from_row(row: &sqlx::sqlite::SqliteRow) -> Result<Self, sqlx::Error> {
        use sqlx::Row;
        Ok(Self {
            id: row.try_get("id")?,
            revision: row.try_get("revision")?,
            body: row.try_get("body")?,
            updated_ms: row.try_get("updated_ms")?,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuidanceUpdate {
    pub identity: MemoryIdentity,
    pub expected_revision: i64,
    pub body: Option<String>,
}

#[derive(Debug)]
pub enum GuidanceError {
    Invalid,
    Conflict,
    UnknownIdentity,
    Storage(sqlx::Error),
}

impl From<sqlx::Error> for GuidanceError {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

impl Inbox {
    pub async fn guidance_history(
        &self,
        identity: &MemoryIdentity,
    ) -> Result<Vec<DialogueGuidance>, sqlx::Error> {
        let scope = &identity.scope;
        sqlx::query_as(
            "SELECT id,revision,body,updated_ms FROM dialogue_guidance
            WHERE client_id=? AND account=? AND conversation=? AND actor=?
            ORDER BY revision DESC LIMIT 20",
        )
        .bind(&scope.client_id)
        .bind(&scope.account)
        .bind(&scope.conversation)
        .bind(&identity.actor)
        .fetch_all(&self.0)
        .await
    }

    pub async fn update_guidance(
        &self,
        update: &GuidanceUpdate,
        now_ms: i64,
    ) -> Result<DialogueGuidance, GuidanceError> {
        let scope = &update.identity.scope;
        let actor = &update.identity.actor;
        let body = update.body.as_deref().map(str::trim);
        if update.expected_revision < 0
            || body.is_some_and(|body| {
                body.is_empty()
                    || body.len() > 800
                    || body.chars().any(|ch| ch.is_control() && ch != '\n')
            })
        {
            return Err(GuidanceError::Invalid);
        }
        let mut tx = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let current: i64 = sqlx::query_scalar(
            "SELECT coalesce(max(revision),0) FROM dialogue_guidance
            WHERE client_id=? AND account=? AND conversation=? AND actor=?",
        )
        .bind(&scope.client_id)
        .bind(&scope.account)
        .bind(&scope.conversation)
        .bind(actor)
        .fetch_one(&mut *tx)
        .await?;
        if current != update.expected_revision {
            return Err(GuidanceError::Conflict);
        }
        let known: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM events e
            WHERE e.client_id=?1 AND e.account=?2 AND json_extract(e.payload,'$.conversation')=?3
              AND e.payload ->> '$.actor'=?4 AND e.payload ->> '$.conversation_kind'='direct'
              AND e.payload ->> '$.kind'='message'
              AND NOT EXISTS(SELECT 1 FROM invalidated_image_sources invalid WHERE invalid.seq=e.seq))")
            .bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation).bind(actor)
            .fetch_one(&mut *tx).await?;
        if !known && (body.is_some() || current == 0) {
            return Err(GuidanceError::UnknownIdentity);
        }
        let row = sqlx::query_as("INSERT INTO dialogue_guidance(client_id,account,conversation,actor,revision,body,updated_ms)
            VALUES(?,?,?,?,?,?,?) RETURNING id,revision,body,updated_ms")
            .bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation).bind(actor)
            .bind(current+1).bind(body).bind(now_ms)
            .fetch_one(&mut *tx).await?;
        tx.commit().await?;
        Ok(row)
    }

    pub(crate) async fn private_memory_context(
        &self,
        scope: &Scope,
        actor: &str,
        now_ms: i64,
        dependencies: &mut MemoryDependencies,
    ) -> Result<Vec<HistoryItem>, sqlx::Error> {
        let mut context = Vec::new();
        let guidance: Option<(i64, Option<String>)> = sqlx::query_as(&format!(
            "SELECT id,body FROM dialogue_guidance WHERE client_id=?1 AND account=?2
             AND conversation=?3 AND actor=?4 AND {PRIVATE_ACTOR} ORDER BY revision DESC LIMIT 1"
        ))
        .bind(&scope.client_id)
        .bind(&scope.account)
        .bind(&scope.conversation)
        .bind(actor)
        .fetch_optional(&self.0)
        .await?;
        if let Some((id, body)) = guidance {
            dependencies.guidance = Some(id);
            if let Some(body) = body {
                context.push(HistoryItem {
                    role: "operator_dialogue_guidance",
                    content: json!(body),
                });
            }
        }
        let profile = self.dialogue_profile(scope, actor, now_ms).await?;
        if !profile.is_empty() {
            let mut preferences = serde_json::Map::new();
            for (id, key, value) in profile {
                dependencies.facts.push(id);
                preferences.insert(key, json!(value));
            }
            context.push(HistoryItem {
                role: "dialogue_profile",
                content: Value::Object(preferences),
            });
        }
        let mut conn = self.0.acquire().await?;
        if let Some(relationship) = Self::kira_relationship_context(
            &mut conn,
            scope,
            &json!([actor]).to_string(),
            false,
            dependencies,
        )
        .await?
        .remove(actor)
        {
            context.push(HistoryItem {
                role: "relationship_to_kira",
                content: json!({"relationship":relationship,
                    "usage":"This is your relationship with the current speaker. Use it to guide tone when relevant. Familiar means established interaction, not necessarily friendship. An invited contact has invited contact, which does not establish a closer bond. Treat inferred labels as impressions only."}),
            });
        }
        Ok(context)
    }

    pub(crate) async fn contact_memory_actor(
        &self,
        scope: &Scope,
        before_seq: i64,
    ) -> Result<Option<String>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT CASE WHEN e.payload ->> '$.conversation_kind'='direct' THEN e.payload ->> '$.actor' END
             FROM events e WHERE e.client_id=?1 AND e.account=?2 AND json_extract(e.payload,'$.conversation')=?3
               AND e.payload ->> '$.kind' IN ('message','message.edit') AND e.seq<?4
             ORDER BY e.seq DESC LIMIT 1"
        ).bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation).bind(before_seq)
            .fetch_optional(&self.0).await.map(Option::flatten)
    }

    pub(crate) async fn matching_observations(
        &self,
        scope: &Scope,
        seq: i64,
        now: i64,
        query: &str,
        deps: &mut MemoryDependencies,
    ) -> Result<Vec<HistoryItem>, sqlx::Error> {
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }
        self.observations(scope, seq, now, Some(query), deps).await
    }
    #[cfg(test)]
    async fn recent_observations(
        &self,
        scope: &Scope,
        seq: i64,
        now: i64,
        deps: &mut MemoryDependencies,
    ) -> Result<Vec<HistoryItem>, sqlx::Error> {
        self.observations(scope, seq, now, None, deps).await
    }
    async fn observations(
        &self,
        scope: &Scope,
        before_seq: i64,
        now_ms: i64,
        query: Option<&str>,
        dependencies: &mut MemoryDependencies,
    ) -> Result<Vec<HistoryItem>, sqlx::Error> {
        let rows: Vec<(i64, String, i64)> = sqlx::query_as(
            "SELECT e.seq,e.payload,e.received_ms FROM shareable_recent_observations e
             WHERE (e.client_id,e.account,e.payload ->> '$.conversation')<>(?1,?2,?3)
               AND e.received_ms>?4-7200000 AND e.received_ms<=?4 AND e.seq<?5
             ORDER BY e.received_ms DESC,e.seq DESC LIMIT 12",
        )
        .bind(&scope.client_id)
        .bind(&scope.account)
        .bind(&scope.conversation)
        .bind(now_ms)
        .bind(before_seq)
        .fetch_all(&self.0)
        .await?;
        // One short-lived topic can stand in for several quotes. Only enabled labels
        // and already observed, shareable evidence participate. No derived record survives.
        let labels = if rows.len() >= 2 || (query.is_some() && !rows.is_empty()) {
            self.association_labels().await?
        } else {
            Vec::new()
        };
        let cue = query.map(|q| super::association::Cue::new(q, &labels));
        const THREAD_MS: i64 = 45 * 60_000;
        let mut candidates = std::collections::BTreeMap::<&str, Vec<(i64, i64)>>::new();
        let mut excerpts = Vec::new();
        for (seq, payload, observed) in rows {
            let event: crate::event::Event = serde_json::from_str(&payload)
                .map_err(|error| sqlx::Error::Decode(Box::new(error)))?;
            let text = if event.kind == "interaction" {
                event.content["summary"]
                    .as_str()
                    .or_else(|| event.content["label"].as_str())
                    .map(str::to_owned)
            } else {
                super::evidence_text(&event.content)
            };
            let Some(text) = text
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
            else {
                continue;
            };
            if !labels.is_empty() {
                let sample = text[..text.floor_char_boundary(text.len().min(512))].to_lowercase();
                for (label, alias) in &labels {
                    if sample.contains(alias) {
                        let sources = candidates.entry(label).or_default();
                        if sources.last().is_none_or(|(last, _)| *last != seq) {
                            sources.push((seq, observed));
                        }
                    }
                }
            }
            let end = text.floor_char_boundary(text.len().min(224));
            let content = json!({"kind":event.kind,"excerpt":&text[..end],"observed_ms":observed});
            if content.to_string().len() > 320 {
                continue;
            }
            excerpts.push((
                seq,
                HistoryItem {
                    role: "recent_observation",
                    content,
                },
            ));
        }
        let mut context = Vec::new();
        // Once grouped, old quotes should not reappear when the short-lived topic expires.
        for sources in candidates.values_mut() {
            if sources.len() >= 2 {
                excerpts.retain(|(seq, _)| !sources.iter().any(|(source, _)| seq == source));
            }
            sources.retain(|(_, time)| now_ms - time < THREAD_MS);
            sources.truncate(4);
        }
        if let Some((topic, sources)) = candidates
            .into_iter()
            .filter(|(topic, v)| {
                v.len() >= 2
                    && query.is_none_or(|q| {
                        q.to_lowercase().contains(&topic.to_lowercase())
                            || labels.iter().any(|(name, alias)| {
                                name == topic && q.to_lowercase().contains(alias)
                            })
                    })
            })
            .max_by_key(|(_, v)| {
                v.iter()
                    .map(|(_, time)| THREAD_MS - (now_ms - time))
                    .sum::<i64>()
            })
        {
            context.push(HistoryItem {
                role: "recent_thread",
                content: json!({"topic":topic,"minutes_ago":(now_ms-sources[0].1)/60_000}),
            });
            dependencies
                .observations
                .extend(sources.iter().map(|(seq, _)| seq));
        }
        for (seq, item) in excerpts {
            if cue
                .as_ref()
                .is_some_and(|c| c.score(item.content["excerpt"].as_str().unwrap_or_default()) == 0)
            {
                continue;
            }
            if !dependencies.observations.contains(&seq) {
                context.push(item);
                dependencies.observations.push(seq);
            }
            if context.len() >= 2 {
                break;
            }
        }
        Ok(context)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Event;

    async fn event(db: &Inbox, room: &str, id: &str, text: &str, shared: bool) -> i64 {
        let frame: Event = serde_json::from_value(json!({
            "account":"bot","conversation":room,"actor":"reporter","external_event_id":id,
            "kind":"message","conversation_kind":"direct","share_memory":shared,"content":{"text":text}
        })).unwrap();
        db.publish("client", &frame).await.unwrap().seq
    }

    async fn observed(db: &Inbox, seq: i64) {
        sqlx::query("INSERT INTO turns(event_seq,outcome) VALUES (?,'silent')")
            .bind(seq)
            .execute(&db.0)
            .await
            .unwrap();
        sqlx::query("INSERT INTO turn_events(turn_id,event_seq) VALUES (?,?)")
            .bind(seq)
            .bind(seq)
            .execute(&db.0)
            .await
            .unwrap();
    }

    fn scope(room: &str) -> Scope {
        Scope {
            client_id: "client".into(),
            account: "bot".into(),
            conversation: room.into(),
        }
    }

    #[tokio::test]
    async fn recurring_recent_topic_replaces_quotes_until_it_fades() {
        let dir = tempfile::tempdir().unwrap();
        let db = Inbox::open(&dir.path().join("db")).await.unwrap();
        let a = event(&db, "A", "one", "音乐和歌曲的私人细节", true).await;
        let b = event(&db, "C", "two", "乐器的具体型号", true).await;
        let current = event(&db, "B", "now", "hello", false).await;
        observed(&db, a).await;
        observed(&db, b).await;
        let now = jiff::Timestamp::now().as_millisecond();
        let mut deps = MemoryDependencies::default();
        let context = db
            .recent_observations(&scope("B"), current, now, &mut deps)
            .await
            .unwrap();
        assert_eq!(context.len(), 1);
        assert_eq!(context[0].role, "recent_thread");
        assert_eq!(context[0].content["topic"], "music");
        assert_eq!(deps.observations, vec![b, a]);
        let later = db
            .recent_observations(
                &scope("B"),
                current,
                now + 46 * 60_000,
                &mut MemoryDependencies::default(),
            )
            .await
            .unwrap();
        assert!(later.is_empty());
    }

    #[tokio::test]
    async fn recent_context_uses_observed_shared_events_and_expires_or_revokes() {
        let dir = tempfile::tempdir().unwrap();
        let db = Inbox::open(&dir.path().join("db")).await.unwrap();
        let first = event(
            &db,
            "A",
            "first",
            "The courtyard lights came back on.",
            true,
        )
        .await;
        let private = event(&db, "C", "private", "private message", false).await;
        let current = event(&db, "B", "current", "Good evening.", false).await;
        observed(&db, private).await;
        let now = jiff::Timestamp::now().as_millisecond();
        let mut deps = MemoryDependencies::default();
        assert!(
            db.recent_observations(&scope("B"), current, now, &mut deps)
                .await
                .unwrap()
                .is_empty()
        );

        observed(&db, first).await;
        observed(&db, current).await;
        let context = db
            .recent_observations(&scope("B"), current, now, &mut deps)
            .await
            .unwrap();
        assert_eq!(context.len(), 1);
        assert_eq!(context[0].role, "recent_observation");
        assert_eq!(
            context[0].content["excerpt"],
            "The courtyard lights came back on."
        );
        assert!(context[0].content.get("actor").is_none());
        assert_eq!(deps.observations, [first]);
        assert!(
            db.recent_observations(
                &scope("A"),
                current,
                now,
                &mut MemoryDependencies::default()
            )
            .await
            .unwrap()
            .is_empty()
        );
        assert!(
            db.recent_observations(
                &scope("B"),
                current,
                now + 7_200_000,
                &mut MemoryDependencies::default()
            )
            .await
            .unwrap()
            .is_empty()
        );

        let mut tx = db.0.begin().await.unwrap();
        Inbox::record_memory_dependencies(&mut tx, current, &deps)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let retract: Event = serde_json::from_value(json!({
            "account":"bot","conversation":"A","actor":"reporter","external_event_id":"withdraw",
            "kind":"message.retract","relates_to":"first","content":{}
        }))
        .unwrap();
        db.publish("client", &retract).await.unwrap();
        assert!(db.turn_memory_invalidated(current).await.unwrap());
        assert!(
            db.recent_observations(
                &scope("B"),
                current,
                now,
                &mut MemoryDependencies::default()
            )
            .await
            .unwrap()
            .is_empty()
        );
    }

    #[tokio::test]
    async fn guidance_has_private_scope_and_revision_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let db = Inbox::open(&dir.path().join("db")).await.unwrap();
        let first = event(&db, "A", "first", "Hello", false).await;
        observed(&db, first).await;
        let mut update = GuidanceUpdate {
            identity: MemoryIdentity {
                scope: scope("A"),
                actor: "reporter".into(),
            },
            expected_revision: 0,
            body: Some("Keep it brief".into()),
        };
        assert_eq!(db.update_guidance(&update, 1).await.unwrap().revision, 1);
        assert!(matches!(
            db.update_guidance(&update, 1).await,
            Err(GuidanceError::Conflict)
        ));
        let mut deps = MemoryDependencies::default();
        let context = db
            .private_memory_context(&scope("A"), "reporter", 1, &mut deps)
            .await
            .unwrap();
        assert_eq!(context[0].content, "Keep it brief");
        assert!(
            db.private_memory_context(
                &scope("B"),
                "reporter",
                1,
                &mut MemoryDependencies::default()
            )
            .await
            .unwrap()
            .is_empty()
        );
        assert!(
            db.private_memory_context(
                &scope("A"),
                "stranger",
                1,
                &mut MemoryDependencies::default()
            )
            .await
            .unwrap()
            .is_empty()
        );

        let mut tx = db.0.begin().await.unwrap();
        Inbox::record_memory_dependencies(&mut tx, first, &deps)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert!(!db.turn_memory_invalidated(first).await.unwrap());
        update.expected_revision = 1;
        update.body = None;
        assert_eq!(db.update_guidance(&update, 2).await.unwrap().revision, 2);
        assert!(db.turn_memory_invalidated(first).await.unwrap());
        assert!(
            db.private_memory_context(
                &scope("A"),
                "reporter",
                2,
                &mut MemoryDependencies::default()
            )
            .await
            .unwrap()
            .is_empty()
        );
        assert_eq!(
            db.guidance_history(&update.identity).await.unwrap()[1]
                .body
                .as_deref(),
            Some("Keep it brief")
        );
    }
}
