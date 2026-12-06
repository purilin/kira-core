use super::{Inbox, PendingEvent};
use serde_json::{Value, json};
use sqlx::SqliteConnection;

type PreviousMessage = (
    i64,
    Option<String>,
    Option<String>,
    Option<i64>,
    String,
    i64,
);

impl Inbox {
    pub(super) async fn record_model_attempt(
        conn: &mut SqliteConnection,
        turn: i64,
        attempt: usize,
        step: i64,
        ended: i64,
        result: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO turn_attempts(turn_id,attempt,step_no,ended_ms,result) VALUES (?,?,?,?,?)
             ON CONFLICT(turn_id,attempt) DO UPDATE SET
                step_no=excluded.step_no,ended_ms=excluded.ended_ms,result=excluded.result",
        )
        .bind(turn)
        .bind(attempt as i64)
        .bind(step)
        .bind(ended)
        .bind(result)
        .execute(conn)
        .await?;
        Ok(())
    }

    pub(crate) async fn record_continuation_failure(
        &self,
        turn: i64,
        attempt: usize,
        step: i64,
        reason: &str,
    ) -> Result<(), sqlx::Error> {
        let mut conn = self.0.acquire().await?;
        Self::record_model_attempt(
            &mut conn,
            turn,
            attempt,
            step,
            jiff::Timestamp::now().as_millisecond(),
            reason,
        )
        .await
    }

    pub(crate) async fn conversation_status(
        &self,
        current: &PendingEvent,
        timezone: &str,
    ) -> Result<Option<Value>, sqlx::Error> {
        // Use the previous message from this speaker. A message bundled into the
        // current turn has no independent outcome to explain yet.
        let row: Option<PreviousMessage> =
            sqlx::query_as(
                "WITH previous AS (
                    SELECT e.seq,e.received_ms,te.turn_id
                    FROM events e LEFT JOIN turn_events te ON te.event_seq=e.seq
                    WHERE e.client_id=?1 AND e.account=?2 AND json_extract(e.payload,'$.conversation')=?3
                      AND e.seq<?4 AND e.received_ms>=?5 AND e.payload ->> '$.actor'=?6
                      AND e.payload ->> '$.kind' IN ('message','message.edit','interaction')
                      AND (te.turn_id IS NULL OR te.turn_id<>?4)
                      AND NOT EXISTS (SELECT 1 FROM invalidated_image_sources x WHERE x.seq=e.seq)
                    ORDER BY e.seq DESC LIMIT 1
                 )
                 SELECT p.received_ms,t.outcome,a.result AS model_result,a.ended_ms AS model_ended_ms,
                    (SELECT json_group_array(s.status) FROM (
                        SELECT a.status FROM actions a WHERE a.event_seq=t.event_seq
                          AND a.payload ->> '$.tool' IS NULL
                          AND (a.payload ->> '$.client_id',a.payload ->> '$.account',a.payload ->> '$.conversation')=(?1,?2,?3)
                        ORDER BY a.action_id LIMIT 8
                    ) s) AS sends,
                    (SELECT count(*) FROM turn_events siblings WHERE siblings.turn_id=t.event_seq) AS batch_count
                 FROM previous p LEFT JOIN turns t ON t.event_seq=p.turn_id
                 LEFT JOIN turn_attempts a ON a.turn_id=t.event_seq AND a.attempt=(
                    SELECT max(latest.attempt) FROM turn_attempts latest WHERE latest.turn_id=t.event_seq
                 )",
            ).bind(&current.client_id).bind(&current.event.account)
            .bind(&current.event.conversation).bind(current.seq)
            .bind(jiff::Timestamp::now().as_millisecond() - 15 * 60_000)
            .bind(&current.event.actor).fetch_optional(&self.0).await?;
        let Some((received_ms, outcome, model_result, model_ended_ms, sends, batch_count)) = row
        else {
            return Ok(None);
        };
        let sends: Vec<String> =
            serde_json::from_str(&sends).map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
        Ok(Some(json!({
            "previous_message_time": crate::model::time_value(Some(received_ms), "core_received", timezone),
            "turn_outcome": outcome.unwrap_or_else(|| "not_yet_processed".into()),
            "latest_model_attempt": model_result.map(|result| json!({
                "result": result,
                "time": crate::model::time_value(model_ended_ms, "core_model", timezone),
            })),
            "send_statuses": sends, "batch_count": batch_count,
            "usage": "Use only to explain the prior message if asked. Two events in one batch may share a reply. Succeeded confirms a send, unknown means unconfirmed, and superseded means the draft was replaced. A failed latest model attempt is not deliberate silence. You are able to respond now if you are producing this answer."
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::{Attention, Budget, Turn},
        event::Event,
        model::{ModelDriver, ModelRequest, ModelStep},
        turn::{ActionStatus, run_configured},
    };

    struct Broken;

    impl ModelDriver for Broken {
        async fn step(&self, _: &Event) -> Result<ModelStep, String> {
            Err("provider timed out: private diagnostic".into())
        }
    }

    struct Inspect {
        recover: bool,
        explain: bool,
    }

    impl ModelDriver for Inspect {
        async fn step(&self, _: &Event) -> Result<ModelStep, String> {
            unreachable!()
        }

        async fn complete(&self, request: &ModelRequest<'_>) -> Result<ModelStep, String> {
            let history = request.context.history;
            assert_eq!(
                history
                    .iter()
                    .filter(|item| item.content["recovery_candidate"] == true)
                    .count(),
                if self.recover { 2 } else { 0 }
            );
            let status = history
                .iter()
                .find(|item| item.role == "conversation_status");
            assert_eq!(status.is_some(), self.explain);
            if let Some(item) = status {
                assert_eq!(item.content["turn_outcome"], "provider_failed");
                assert_eq!(item.content["latest_model_attempt"]["result"], "timeout");
                assert_eq!(item.content["send_statuses"], json!([]));
                assert!(!item.content.to_string().contains("private diagnostic"));
            }
            Ok(ModelStep {
                text: "one reply".into(),
                ..ModelStep::default()
            })
        }
    }

    #[tokio::test]
    async fn private_recovery_uses_recent_failed_messages_and_status_without_a_tool_round() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = Inbox::open(&dir.path().join("state.sqlite")).await.unwrap();
        let attention = Attention {
            direct_quiet_ms: 0,
            pace_replies: false,
            ..Attention::default()
        };
        let settings = Turn::default();
        let budget = Budget::default();
        let publish = |id: &str, text: &str, delivery: &str| {
            serde_json::from_value::<Event>(json!({
                "account":"bot","conversation":"private","actor":"person","external_event_id":id,
                "kind":"message","hint":"wake","conversation_kind":"direct","delivery":delivery,
                "share_memory":true,"content":{"text":text}
            }))
            .unwrap()
        };
        for (id, text) in [
            ("old", "expired failed message"),
            ("1", "first failed message"),
            ("2", "second failed message"),
        ] {
            let seq = inbox
                .publish("adapter", &publish(id, text, "conversational"))
                .await
                .unwrap()
                .seq;
            let error = run_configured(
                &inbox,
                &Broken,
                &budget,
                (&settings, &attention),
                "test",
                false,
                |_| std::future::ready(ActionStatus::Succeeded),
            )
            .await
            .unwrap_err();
            assert_eq!(error, "provider timed out: private diagnostic");
            let detail = inbox.admin_turn(seq).await.unwrap().unwrap();
            assert_eq!(detail["model_attempts"][0]["result"], "timeout");
            let observed: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM shareable_recent_observations WHERE seq=?)",
            )
            .bind(seq)
            .fetch_one(&inbox.0)
            .await
            .unwrap();
            assert!(!observed);
            if id == "old" {
                sqlx::query("UPDATE events SET received_ms=received_ms-180000 WHERE seq=?")
                    .bind(seq)
                    .execute(&inbox.0)
                    .await
                    .unwrap();
            }
        }
        inbox
            .publish(
                "adapter",
                &publish("3", "你刚才为什么没回？", "conversational"),
            )
            .await
            .unwrap();
        let mut sends = Vec::new();
        run_configured(
            &inbox,
            &Inspect {
                recover: true,
                explain: true,
            },
            &budget,
            (&settings, &attention),
            "test",
            false,
            |action| {
                sends.push(action.text);
                std::future::ready(ActionStatus::Succeeded)
            },
        )
        .await
        .unwrap();
        assert_eq!(sends, ["one reply"]);

        inbox
            .publish(
                "adapter",
                &publish("4", "又来一条普通消息", "conversational"),
            )
            .await
            .unwrap();
        run_configured(
            &inbox,
            &Inspect {
                recover: false,
                explain: false,
            },
            &budget,
            (&settings, &attention),
            "test",
            false,
            |_| std::future::ready(ActionStatus::Succeeded),
        )
        .await
        .unwrap();
    }
}
