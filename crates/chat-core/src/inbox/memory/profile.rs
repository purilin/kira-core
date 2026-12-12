//! Small, conversation-scoped reply preferences stored as revisioned memory facts.

use super::{Inbox, MemoryProposal, PRIVATE_ACTOR, SOURCE_LIVE, episodes::grounded_excerpt};
use crate::{catalog::Scope, event::ConversationKind, inbox::PendingEvent};
use sqlx::SqliteConnection;

const MAX_PREFERENCE_BYTES: usize = 120;

pub(super) fn valid_profile_value(topic: &str, value: &str, shared: bool) -> bool {
    matches!(
        topic,
        "dialogue.address" | "dialogue.tone" | "dialogue.length" | "dialogue.format"
    ) && !shared
        && !value.is_empty()
        && value.len() <= MAX_PREFERENCE_BYTES
        && !value.chars().any(char::is_control)
}

impl Inbox {
    pub(crate) async fn dialogue_profile(
        &self,
        scope: &Scope,
        actor: &str,
        now_ms: i64,
    ) -> Result<Vec<(i64, String, String)>, sqlx::Error> {
        sqlx::query_as(&format!(
            "SELECT f.fact_id, substr(f.topic_key, 10), f.value FROM memory_facts f
             WHERE f.client_id=?1 AND f.account=?2 AND f.conversation=?3 AND f.actor=?4
               AND {PRIVATE_ACTOR} AND {SOURCE_LIVE}
               AND NOT EXISTS (SELECT 1 FROM events source WHERE source.seq=f.source_seq
                   AND source.payload ->> '$.conversation_kind'='group')
               AND f.topic_key IN ('dialogue.address','dialogue.tone','dialogue.length','dialogue.format')
               AND f.audience='conversation' AND f.ended_ms IS NULL
               AND f.valid_from_ms<=?5 AND (f.valid_until_ms IS NULL OR f.valid_until_ms>?5)
               AND length(CAST(f.value AS BLOB)) BETWEEN 1 AND {MAX_PREFERENCE_BYTES}
             ORDER BY f.topic_key LIMIT 4"
        ))
        .bind(&scope.client_id)
        .bind(&scope.account)
        .bind(&scope.conversation)
        .bind(actor)
        .bind(now_ms)
        .fetch_all(&self.0)
        .await
    }

    pub(crate) async fn remember_from_turn(
        conn: &mut SqliteConnection,
        trigger: &PendingEvent,
        batch: &[PendingEvent],
        proposal: &MemoryProposal,
        now_ms: i64,
    ) -> Result<bool, sqlx::Error> {
        let key = proposal.topic.trim().to_ascii_lowercase();
        if !key.starts_with("dialogue.") {
            return Self::save_memory_fact(conn, trigger.seq, proposal, now_ms).await;
        }
        if !valid_profile_value(&key, proposal.value.trim(), proposal.share_with_linked_dm) {
            return Ok(false);
        }

        // A preference may have arrived as the last message in a merged turn.
        for source in batch.iter().rev() {
            let event = &source.event;
            if event.kind != "message"
                || event.conversation_options.conversation_kind != Some(ConversationKind::Direct)
                || event.actor != trigger.event.actor
            {
                continue;
            }
            let Some(text) = super::evidence_text(&event.content) else {
                continue;
            };
            let Some(value) = grounded_excerpt(&text, &proposal.value) else {
                continue;
            };
            return Self::save_memory_fact(
                conn,
                source.seq,
                &MemoryProposal {
                    topic: key,
                    value: value.to_owned(),
                    share_with_linked_dm: false,
                    ttl_days: proposal.ttl_days,
                },
                now_ms,
            )
            .await;
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::{Attention, Budget, Turn},
        event::Event,
        model::ModelRequest,
        turn::{ActionStatus, ModelDriver, ModelStep, RequestedCall, run_configured},
    };
    use serde_json::json;

    struct Reply<'a> {
        profile: Option<&'a str>,
        change: Option<&'a str>,
    }

    impl ModelDriver for Reply<'_> {
        async fn step(&self, _: &Event) -> Result<ModelStep, String> {
            unreachable!("turns include a model context")
        }

        async fn complete(&self, request: &ModelRequest<'_>) -> Result<ModelStep, String> {
            let prompt = request.text_context();
            let profile = prompt["history"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["role"] == "dialogue_profile");
            assert_eq!(
                profile.and_then(|item| item["content"]["length"].as_str()),
                self.profile
            );
            let mut calls = Vec::new();
            if let Some(value) = self.change {
                assert!(
                    request
                        .tools
                        .iter()
                        .any(|tool| tool.name == "memory_manage")
                );
                calls.push(RequestedCall {
                    id: Some("save".into()),
                    name: "memory_manage".into(),
                    arguments: Some(
                        json!({"operation":"remember","topic":"dialogue.length","value":value}),
                    ),
                });
            }
            calls.push(RequestedCall {
                id: Some("send".into()),
                name: "message_send".into(),
                arguments: Some(json!({"text":"received"})),
            });
            Ok(ModelStep {
                calls,
                ..Default::default()
            })
        }
    }

    async fn publish(db: &Inbox, id: &str, room: &str, kind: &str, text: &str) -> i64 {
        let event = serde_json::from_value(json!({
            "account":"bot","conversation":room,"actor":"speaker","external_event_id":id,
            "kind":"message","conversation_kind":kind,"hint":"interactive","delivery":"conversational",
            "content":{"text":text}
        })).unwrap();
        db.publish("client", &event).await.unwrap().seq
    }

    async fn run(db: &Inbox, profile: Option<&str>, change: Option<&str>) {
        let mut sent = Vec::new();
        run_configured(
            db,
            &Reply { profile, change },
            &Budget::default(),
            (
                &Turn::default(),
                &Attention {
                    direct_quiet_ms: 0,
                    group_quiet_ms: 0,
                    pace_replies: false,
                    ..Default::default()
                },
            ),
            "day",
            false,
            |action| {
                sent.push(action.text);
                std::future::ready(ActionStatus::Succeeded)
            },
        )
        .await
        .unwrap();
        assert_eq!(sent, ["received"]);
    }

    #[tokio::test]
    async fn profile_is_automatic_and_batched_corrections_remain_local() {
        let dir = tempfile::tempdir().unwrap();
        let db = Inbox::open(&dir.path().join("memory.db")).await.unwrap();
        let first = publish(&db, "first", "dm", "direct", "以后回复两三句就好").await;
        sqlx::query("INSERT INTO contact_relationships(person_key,evidence_seq,reason,invited) VALUES('test',?1,'invited',1)")
            .bind(first).execute(&db.0).await.unwrap();
        run(&db, None, Some("回复两三句就好")).await;

        publish(&db, "hello", "dm", "direct", "早上好").await;
        run(&db, Some("回复两三句就好"), None).await;

        let gesture = serde_json::from_value(json!({
            "account":"bot","conversation":"dm","actor":"speaker","external_event_id":"gesture",
            "kind":"interaction","conversation_kind":"direct","hint":"interactive",
            "content":{"type":"wave","label":"挥手"}
        }))
        .unwrap();
        db.publish("client", &gesture).await.unwrap();
        run(&db, Some("回复两三句就好"), None).await;

        publish(&db, "batch-first", "dm", "direct", "对了还有件事").await;
        let correction = publish(
            &db,
            "batch-correction",
            "dm",
            "direct",
            "以后可以多讲些细节",
        )
        .await;
        run(&db, Some("回复两三句就好"), Some("可以多讲些细节")).await;
        let facts = db.list_memories(8, None).await.unwrap();
        assert_eq!(facts[0].source_seq, correction);
        assert_eq!(facts[0].revision, 2);

        publish(&db, "later", "dm", "direct", "今天有点冷").await;
        run(&db, Some("可以多讲些细节"), None).await;

        publish(&db, "other", "other", "direct", "在吗").await;
        for room in ["dm", "other"] {
            assert!(
                db.link_memory_identity(
                    "linked",
                    &super::super::MemoryIdentity {
                        scope: super::super::tests::scope(room),
                        actor: "speaker".into(),
                    },
                )
                .await
                .unwrap()
            );
        }
        run(&db, None, None).await;
        publish(&db, "group", "dm", "group", "都在吗").await;
        run(&db, None, None).await;

        assert!(
            db.forget_memory(facts[0].fact_id, jiff::Timestamp::now().as_millisecond())
                .await
                .unwrap()
        );
        publish(&db, "forgotten", "dm", "direct", "到家了").await;
        run(&db, None, None).await;
    }
}
