use super::{GlobalMemoryQuery, Inbox, Position, SearchBounds};
use crate::{
    context::HistoryItem,
    inbox::{MemoryDependencies, PendingEvent},
};
use jiff::Timestamp;
use serde_json::{Value, json};
use sqlx::SqliteConnection;

const RETENTION_MS: i64 = 30 * 86_400_000;

#[derive(serde::Deserialize)]
struct ActivityRow {
    id: i64,
    origin: i64,
    kind: String,
    at_ms: i64,
    platform: String,
    account: String,
    conversation: String,
    title: Option<String>,
    actor: Option<String>,
    interaction: Option<String>,
    messages: Option<i64>,
    delivery: Option<String>,
    matches: i64,
}

impl Inbox {
    pub(crate) async fn record_viewed_activity(
        conn: &mut SqliteConnection,
        pending: &PendingEvent,
        now_ms: i64,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT OR IGNORE INTO self_activity(turn_id,client_id,account,conversation,kind,at_ms)
             SELECT ?1,?2,?3,?4,'viewed',?5
             WHERE EXISTS (SELECT 1 FROM turn_events t JOIN events e ON e.seq=t.event_seq
                 WHERE t.turn_id=?1 AND e.payload ->> '$.kind' IN ('message','message.edit','interaction'))",
        )
        .bind(pending.seq)
        .bind(&pending.client_id)
        .bind(&pending.event.account)
        .bind(&pending.event.conversation)
        .bind(now_ms)
        .execute(conn)
        .await?;
        Ok(())
    }

    /// Remove a bounded batch during idle maintenance.
    pub async fn prune_self_activity(&self, now_ms: i64) -> Result<(), sqlx::Error> {
        let cutoff = now_ms.saturating_sub(RETENTION_MS);
        let expired: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM self_activity WHERE at_ms<?)")
                .bind(cutoff)
                .fetch_one(&self.0)
                .await?;
        if expired {
            sqlx::query(
                "DELETE FROM self_activity WHERE id IN (
                    SELECT id FROM self_activity WHERE at_ms<? ORDER BY at_ms,id LIMIT 256)",
            )
            .bind(cutoff)
            .execute(&self.0)
            .await?;
        }
        Ok(())
    }

    /// Derive a short-lived state from confirmed activity. Only fixed labels
    /// leave the source room, never names, arguments, results or message text.
    pub(crate) async fn current_self_state(
        &self,
        turn: i64,
        now: i64,
        zone: &str,
        deps: &mut MemoryDependencies,
    ) -> Result<Option<HistoryItem>, sqlx::Error> {
        let rows: Vec<(i64, i64, String, Option<String>)> = sqlx::query_as(
            "WITH recent AS MATERIALIZED (
                SELECT id FROM self_activity WHERE at_ms BETWEEN ?1 AND ?2 AND turn_id<?3
                ORDER BY at_ms DESC,id DESC LIMIT 32)
             SELECT a.id,a.at_ms,a.kind,s.payload ->> '$.text'
             FROM recent r CROSS JOIN visible_self_activity a ON a.id=r.id
             JOIN searchable_memory_events origin ON origin.seq=a.turn_id
             LEFT JOIN actions s ON s.action_id=a.action_id AND s.status='succeeded'
             WHERE a.kind<>'viewed' ORDER BY a.at_ms DESC,a.id DESC",
        )
        .bind(now - 3_600_000)
        .bind(now)
        .bind(turn)
        .fetch_all(&self.0)
        .await?;
        let mut entries = Vec::new();
        let mut domains = std::collections::HashSet::new();
        for (id, at, kind, text) in rows {
            let (domain, state) = match kind.as_str() {
                "published" | "commented" | "reacted" => ("activity", kind.as_str()),
                "sent" => match text
                    .as_deref()
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches(['。', '！', '~', '～', '!'])
                {
                    "我还没吃" | "我还没吃饭" => ("meal", "此前说还没吃饭"),
                    "我刚吃完" | "我吃过了" | "我吃了" | "我已经吃过了" => {
                        ("meal", "此前说吃过饭了")
                    }
                    "我有点困" | "我好困" => ("energy", "此前说有点困"),
                    "我刚睡醒" | "我刚醒" => ("energy", "此前说刚醒"),
                    _ if now - at < 900_000 => ("activity", "刚刚在聊天"),
                    _ => continue,
                },
                _ => continue,
            };
            if domains.insert(domain) {
                deps.self_activity.push(id);
                entries.push(json!({"state":state,"time":crate::model::time_value(Some(at),"core_activity",zone)}));
            }
        }
        Ok((!entries.is_empty()).then(||HistoryItem{role:"self_state",content:json!({"recent":entries,"usage":"仅作短期连续性参考。此前的自述不证明真实经历，不要主动复述或编造生活细节。"})}))
    }

    pub(crate) async fn recent_own_activity(
        &self,
        current: &PendingEvent,
        now_ms: i64,
        timezone: &str,
        deps: &mut MemoryDependencies,
    ) -> Result<Option<HistoryItem>, sqlx::Error> {
        let rows: Vec<(i64, String, i64)> = sqlx::query_as(
            "SELECT a.id,a.kind,a.at_ms
             FROM visible_self_activity a JOIN searchable_memory_events origin ON origin.seq=a.turn_id
             WHERE a.at_ms BETWEEN ?1 AND ?2 AND a.turn_id<?3
               AND origin.payload ->> '$.conversation_kind'='group'
               AND (origin.client_id,origin.account,json_extract(origin.payload,'$.conversation'))
                   =(a.client_id,a.account,a.conversation)
               AND (a.client_id,a.account,a.conversation)<>(?4,?5,?6)
             ORDER BY a.at_ms DESC,a.id DESC LIMIT 2",
        ).bind(now_ms-3_600_000).bind(now_ms).bind(current.seq)
            .bind(&current.client_id).bind(&current.event.account).bind(&current.event.conversation)
            .fetch_all(&self.0).await?;
        if rows.is_empty() {
            return Ok(None);
        }
        let entries: Vec<_> = rows
            .into_iter()
            .map(|(id, kind, at)| {
                deps.self_activity.push(id);
                json!({"action":kind,"setting":"another_group",
                "time":crate::model::time_value(Some(at),"core_activity",timezone)})
            })
            .collect();
        Ok(Some(HistoryItem {
            role: "recent_own_activity",
            content: json!(entries),
        }))
    }

    pub(super) async fn search_self_activity(
        conn: &mut SqliteConnection,
        turn: i64,
        filters: &GlobalMemoryQuery,
        bounds: SearchBounds,
        timezone: &str,
    ) -> Result<Value, sqlx::Error> {
        let now = Timestamp::now().as_millisecond();
        let as_of = bounds.before.map_or(now, |position| position.as_of);
        let mut since = bounds
            .since
            .unwrap_or_else(|| {
                if filters.recent_minutes.is_none() && bounds.until.is_none() {
                    as_of - 86_400_000
                } else {
                    now - RETENTION_MS
                }
            })
            .max(now - RETENTION_MS);
        if let Some(minutes) = filters.recent_minutes {
            since = since.max(as_of - i64::from(minutes.clamp(1, 120)) * 60_000);
        }
        let limit = filters.limit.unwrap_or(6).clamp(1, 8) as usize;
        // The same filtered snapshot drives the overview and the result page.
        let (summary, rows): (String, String) = sqlx::query_as(include_str!("self_activity.sql"))
            .bind(turn)
            .bind(since)
            .bind(bounds.until)
            .bind(as_of)
            .bind(&filters.platform)
            .bind(&filters.account)
            .bind(&filters.conversation)
            .bind(filters.other_conversations)
            .bind(filters.linked_identity_only)
            .bind(json!(filters.terms()).to_string())
            .bind(bounds.before.map(|p| p.matches))
            .bind(bounds.before.map(|p| p.time))
            .bind(bounds.before.map(|p| p.record_id))
            .bind((limit + 1) as i64)
            .bind(matches!(
                filters.kind,
                Some(super::MemoryLookupKind::Experience)
            ))
            .fetch_one(&mut *conn)
            .await?;
        let decode = |error| sqlx::Error::Decode(Box::new(error));
        let summary: Value = serde_json::from_str(&summary).map_err(decode)?;
        let rows: Vec<ActivityRow> = serde_json::from_str(&rows).map_err(decode)?;
        let more = rows.len() > limit;
        let mut entries = Vec::with_capacity(limit);
        let mut cursor = None;
        for row in rows.into_iter().take(limit) {
            if row.id > 0 {
                sqlx::query("INSERT OR IGNORE INTO turn_self_activity_sources VALUES (?,?)")
                    .bind(turn)
                    .bind(row.id)
                    .execute(&mut *conn)
                    .await?;
            }
            if row.id < 0 || filters.include_context {
                sqlx::query(
                    "INSERT OR IGNORE INTO turn_global_memory_sources VALUES (?,'event',?)",
                )
                .bind(turn)
                .bind(row.origin)
                .execute(&mut *conn)
                .await?;
            }
            let responded = row.actor.is_some() && row.kind == "sent";
            entries.push(json!({
                "kind": if row.interaction.is_some() && responded { "responded_to_interaction" }
                    else if responded { "replied" } else { &row.kind },
                "at": crate::model::time_value(Some(row.at_ms), "core_activity", timezone),
                "platform": row.platform, "account": row.account,
                "conversation": row.conversation, "conversation_title": row.title,
                "recipient": row.actor, "interaction": row.interaction,
                "event_count": row.messages, "delivery": row.delivery
            }));
            if filters.include_context
                && let Some(detail) = Self::experience_detail(conn, row.id).await?
            {
                entries.last_mut().unwrap()["context"] = detail;
            }
            cursor = Some(
                Position {
                    matches: row.matches,
                    time: row.at_ms,
                    record_type: 5,
                    record_id: row.id,
                    as_of,
                }
                .cursor(),
            );
        }
        if !entries.is_empty() {
            let revision = sqlx::query_scalar("SELECT coalesce(max(id),0) FROM memory_admin_edits")
                .fetch_one(&mut *conn)
                .await?;
            Self::record_admin_memory_snapshot(conn, turn, revision).await?;
        }
        Ok(json!({"entries":entries,"summary":summary,"next_before_id":cursor.filter(|_| more)}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::{Attention, Budget, Turn},
        event::Event,
        inbox::{GLOBAL_MEMORY_TARGET, GLOBAL_MEMORY_TOOL},
        model::ModelStep,
        turn::{ActionStatus, ModelDriver, TurnOutcome, run_configured},
    };

    struct Silent;

    impl ModelDriver for Silent {
        async fn step(&self, _: &Event) -> Result<ModelStep, String> {
            Ok(ModelStep::default())
        }
    }

    #[tokio::test]
    async fn activity_context_is_brief_opt_in_and_preserves_search_on_request() {
        use crate::{
            catalog::{Catalog, CatalogTool, EffectKind, Scope, ToolSpec},
            model::ModelRequest,
            turn::run_with_catalog,
        };

        struct Inspect {
            search: bool,
            activity: bool,
        }
        impl ModelDriver for Inspect {
            async fn step(&self, _: &Event) -> Result<ModelStep, String> {
                unreachable!()
            }

            async fn complete(&self, request: &ModelRequest<'_>) -> Result<ModelStep, String> {
                assert_eq!(
                    request
                        .tools
                        .iter()
                        .any(|tool| tool.name == GLOBAL_MEMORY_TOOL),
                    self.search
                );
                let entry = request
                    .context
                    .history
                    .iter()
                    .find(|item| item.role == "recent_own_activity");
                let recalled = request
                    .context
                    .history
                    .iter()
                    .find(|i| i.role == "experience_recall");
                assert_eq!(entry.is_some(), self.activity && !self.search);
                assert_eq!(recalled.is_some(), self.activity && self.search);
                if let Some(r) = recalled {
                    assert_eq!(r.content["sample"][0]["action"], "viewed");
                }
                if let Some(entry) = entry {
                    assert_eq!(entry.content.as_array().unwrap().len(), 1);
                    assert_eq!(entry.content[0]["action"], "viewed");
                    assert_eq!(entry.content[0]["setting"], "another_group");
                    assert!(!entry.content.to_string().contains("remote"));
                }
                assert!(!request.context.history.iter().any(|item| {
                    item.content.to_string().contains("活动测试群")
                        || item
                            .content
                            .to_string()
                            .contains("An ordinary group message")
                }));
                Ok(ModelStep::default())
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let inbox = Inbox::open(&dir.path().join("db")).await.unwrap();
        let group: Event = serde_json::from_value(json!({
            "account":"account","conversation":"group","actor":"member",
            "external_event_id":"activity-context","kind":"message","hint":"wake",
            "conversation_kind":"group","conversation_title":"活动测试群",
            "content":{"text":"An ordinary group message"}
        }))
        .unwrap();
        inbox.publish("remote", &group).await.unwrap();
        let attention = Attention {
            group_quiet_ms: 0,
            direct_quiet_ms: 0,
            ..Attention::default()
        };
        run_configured(
            &inbox,
            &Silent,
            &Budget::default(),
            (&Turn::default(), &attention),
            "test",
            false,
            |_| std::future::ready(ActionStatus::Succeeded),
        )
        .await
        .unwrap();
        let catalog = Catalog {
            tools: vec![CatalogTool {
                model_name: GLOBAL_MEMORY_TOOL.into(),
                platform: "memory".into(),
                target: Scope {
                    client_id: GLOBAL_MEMORY_TARGET.into(),
                    account: "account".into(),
                    conversation: "direct".into(),
                },
                spec: ToolSpec {
                    id: GLOBAL_MEMORY_TOOL.into(),
                    category: "memory".into(),
                    description: "Search memory".into(),
                    usage: String::new(),
                    effect: EffectKind::Read,
                    activity_kind: None,
                    min_role: None,
                    input_schema: json!({"type":"object"}),
                    output_schema: json!({"type":"object"}),
                },
            }],
            ..Default::default()
        };
        let disabled = Catalog::default();
        for (id, text, active_catalog, search, activity) in [
            ("disabled", "早上好", &disabled, false, false),
            ("hello", "你来了", &catalog, false, true),
            ("recall", "你今天都做了些什么？", &catalog, true, true),
        ] {
            let event: Event = serde_json::from_value(json!({
                "account":"account","conversation":"direct","actor":"viewer",
                "external_event_id":id,"kind":"message","hint":"wake",
                "conversation_kind":"direct","content":{"text":text}
            }))
            .unwrap();
            inbox.publish("local", &event).await.unwrap();
            run_with_catalog(
                &inbox,
                &Inspect { search, activity },
                &Budget::default(),
                (&Turn::default(), &attention),
                ("test", false),
                active_catalog,
                |_| std::future::ready(ActionStatus::Succeeded),
            )
            .await
            .unwrap();
        }
    }

    #[tokio::test]
    async fn recall_uses_completed_batches_and_confirmed_receipts() {
        use super::super::MemoryLookupKind;

        let dir = tempfile::tempdir().unwrap();
        let inbox = Inbox::open(&dir.path().join("db")).await.unwrap();
        let first: Event = serde_json::from_value(json!({
            "account":"account","conversation":"group","actor":"member","actor_name":"临雀",
            "external_event_id":"poke","kind":"interaction","hint":"wake","conversation_kind":"group",
            "conversation_title":"晚风群","content":{"type":"poke","label":"拍一拍"}
        })).unwrap();
        let group = inbox.publish("remote", &first).await.unwrap().seq;
        let mut unread = first.clone();
        unread.external_event_id = "unread".into();
        unread.conversation = "other group".into();
        unread.hint = crate::event::Hint::Background;
        inbox.publish("remote", &unread).await.unwrap();
        assert_eq!(
            run_configured(
                &inbox,
                &Silent,
                &Budget::default(),
                (
                    &Turn::default(),
                    &Attention {
                        group_quiet_ms: 0,
                        ..Attention::default()
                    }
                ),
                "test",
                false,
                |_| std::future::ready(ActionStatus::Succeeded),
            )
            .await
            .unwrap(),
            TurnOutcome::Silent
        );

        let direct: Event = serde_json::from_value(json!({
            "account":"different account","conversation":"direct","actor":"viewer",
            "external_event_id":"question","kind":"message","conversation_kind":"direct",
            "content":{"text":"你今天都做了些什么？"}
        }))
        .unwrap();
        let turn = inbox.publish("local", &direct).await.unwrap().seq;
        sqlx::query("INSERT INTO turns(event_seq,outcome) VALUES (?,'action_recorded')")
            .bind(turn)
            .execute(&inbox.0)
            .await
            .unwrap();
        let insert_action = |event, ordinal, payload: Value| {
            sqlx::query_scalar::<_, i64>(
                "INSERT INTO actions(event_seq,step_no,ordinal,payload,status)
                 VALUES (?,0,?,?,'in_flight') RETURNING action_id",
            )
            .bind(event)
            .bind(ordinal)
            .bind(payload.to_string())
            .fetch_one(&inbox.0)
        };
        let lookup = insert_action(
            turn,
            0i64,
            json!({"client_id":GLOBAL_MEMORY_TARGET,"tool":GLOBAL_MEMORY_TOOL}),
        )
        .await
        .unwrap();
        let send = insert_action(
            group,
            0,
            json!({
                "client_id":"remote","account":"account","conversation":"group",
                "reply_to":"poke","text":"this stays out of the activity log"
            }),
        )
        .await
        .unwrap();
        let filters = GlobalMemoryQuery {
            kind: Some(MemoryLookupKind::SelfActivity),
            ..Default::default()
        };
        let data = inbox.global_memory_search(lookup, &filters).await.unwrap();
        assert_eq!(data["summary"]["groups_viewed"], 1);
        assert_eq!(data["summary"]["messages_sent"], 0);
        assert_eq!(data["entries"].as_array().unwrap().len(), 1);
        assert_eq!(data["entries"][0]["delivery"], "unconfirmed");
        assert_eq!(data["entries"][0]["event_count"], 1);
        assert_eq!(data["entries"][0]["conversation_title"], "晚风群");

        inbox
            .record_action(send, &ActionStatus::Succeeded)
            .await
            .unwrap();
        inbox
            .record_action(send, &ActionStatus::Succeeded)
            .await
            .unwrap();
        let failed = insert_action(
            group,
            1,
            json!({
                "client_id":"remote","account":"account","conversation":"group","text":"failed"
            }),
        )
        .await
        .unwrap();
        inbox
            .record_action(failed, &ActionStatus::Unknown)
            .await
            .unwrap();
        let post = insert_action(group, 2, json!({
            "client_id":"remote","account":"account","conversation":"feed",
            "tool":"feed.create","effect":"write","activity_kind":"published","arguments":{"text":"private"}
        })).await.unwrap();
        inbox
            .record_action(post, &ActionStatus::Succeeded)
            .await
            .unwrap();
        let mut filters = GlobalMemoryQuery {
            limit: Some(1),
            ..filters
        };
        let data = inbox.global_memory_search(lookup, &filters).await.unwrap();
        assert_eq!(data["summary"]["messages_sent"], 1);
        assert_eq!(data["summary"]["published"], 1);
        assert_eq!(data["entries"][0]["kind"], "published");
        filters.before_id = data["next_before_id"].as_str().map(str::to_owned);
        let data = inbox.global_memory_search(lookup, &filters).await.unwrap();
        assert_eq!(data["entries"][0]["kind"], "responded_to_interaction");
        assert_eq!(data["entries"][0]["recipient"], "临雀");
        assert_eq!(data["entries"][0]["interaction"], "拍一拍");
        assert!(!data.to_string().contains("stays out"));
        assert!(inbox.action_uses_global_memory(lookup).await.unwrap());

        let cancel: Event = serde_json::from_value(json!({
            "account":"account","conversation":"group","actor":"member",
            "external_event_id":"cancel","kind":"interaction.cancel",
            "relates_to":"poke","content":{}
        }))
        .unwrap();
        inbox.publish("remote", &cancel).await.unwrap();
        assert!(inbox.turn_memory_invalidated(turn).await.unwrap());
        filters.before_id = None;
        let data = inbox.global_memory_search(lookup, &filters).await.unwrap();
        assert_eq!(data["summary"]["messages_sent"], 0);
        assert_eq!(data["summary"]["groups_viewed"], 0);
        inbox
            .prune_self_activity(Timestamp::now().as_millisecond() + RETENTION_MS + 1000)
            .await
            .unwrap();
        let data = inbox.global_memory_search(lookup, &filters).await.unwrap();
        assert_eq!(data["entries"], json!([]));
    }
}
