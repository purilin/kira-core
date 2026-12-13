use chat_core::inbox::{Event, Inbox};

fn event(account: &str) -> Event {
    Event {
        account: account.into(),
        conversation: "room".into(),
        external_event_id: "event-1".into(),
        kind: "message".into(),
        actor: "person".into(),
        hint: Default::default(),
        content: serde_json::json!({"text": "hello"}),
        conversation_options: Default::default(),
    }
}

#[tokio::test]
async fn repeated_delivery_survives_restart_without_creating_pending_work() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("state.sqlite3");
    let inbox = Inbox::open(&file).await.unwrap();
    let first = inbox
        .publish("client-a", &event("account-a"))
        .await
        .unwrap();
    inbox.close().await;
    let inbox = Inbox::open(&file).await.unwrap();
    let duplicate = inbox
        .publish("client-a", &event("account-a"))
        .await
        .unwrap();
    assert_eq!(first, duplicate);
    let other = inbox
        .publish("client-a", &event("account-b"))
        .await
        .unwrap();
    assert_ne!(first, other);
    assert_eq!(inbox.pending(10).await.unwrap().len(), 2);
}

#[tokio::test]
async fn upgrades_legacy_actions_and_never_retries_an_unconfirmed_send() {
    use chat_core::{
        config::Budget,
        inbox::Hint,
        turn::{ActionStatus, ModelDriver, ModelStep, RequestedCall, run_with_dispatch},
    };
    use std::sync::Mutex;

    struct Script;
    impl ModelDriver for Script {
        async fn step(&self, _: &Event) -> Result<ModelStep, String> {
            Ok(ModelStep {
                calls: vec![
                    (
                        "first",
                        "message_send",
                        serde_json::json!({"text":"identical"}),
                    ),
                    (
                        "watch",
                        "attention_watch",
                        serde_json::json!({"actor":"person","seconds":300}),
                    ),
                    (
                        "second",
                        "message_send",
                        serde_json::json!({"text":"identical"}),
                    ),
                    ("third", "message_send", serde_json::json!({"text":"third"})),
                ]
                .into_iter()
                .map(|(id, name, args)| RequestedCall {
                    id: Some(id.into()),
                    name: name.into(),
                    arguments: Some(args),
                })
                .collect(),
                ..Default::default()
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.sqlite3");
    let legacy = sqlx::SqlitePool::connect_with(
        sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true),
    )
    .await
    .unwrap();
    sqlx::raw_sql(include_str!("../migrations/0001_inbox.sql"))
        .execute(&legacy)
        .await
        .unwrap();
    let mut event = event("a");
    sqlx::query("INSERT INTO events VALUES (11, 'client', 'a', 'event-1', ?)")
        .bind(serde_json::to_string(&event).unwrap())
        .execute(&legacy)
        .await
        .unwrap();
    sqlx::query("INSERT INTO turns VALUES (11, 'action_recorded', NULL, NULL)")
        .execute(&legacy)
        .await
        .unwrap();
    let payload = serde_json::json!({"action_id":11,"client_id":"client","account":"a","conversation":"room","text":"legacy"});
    sqlx::query("INSERT INTO actions VALUES (11, ?, 'succeeded')")
        .bind(payload.to_string())
        .execute(&legacy)
        .await
        .unwrap();
    legacy.close().await;

    let inbox = Inbox::open(&path).await.unwrap();
    event.external_event_id = "event-2".into();
    event.hint = Hint::Wake;
    let receipt = inbox.publish("client", &event).await.unwrap();
    let actions = Mutex::new(Vec::new());
    let budget = Budget::default();
    run_with_dispatch(&inbox, &Script, &budget, "2026-12-02", false, |action| {
        let mut actions = actions.lock().unwrap();
        actions.push((action.action_id, action.text));
        let status = if actions.len() == 1 {
            ActionStatus::Succeeded
        } else {
            ActionStatus::Unknown
        };
        std::future::ready(status)
    })
    .await
    .unwrap();
    let sent = actions.into_inner().unwrap();
    assert_eq!(sent.len(), 2);
    assert!(
        sent.iter()
            .all(|(id, text)| *id > 11 && text == "identical")
    );
    assert_ne!(sent[0].0, sent[1].0);
    inbox.close().await;

    let reopened = Inbox::open(&path).await.unwrap();
    reopened.recover_actions().await.unwrap();
    assert_eq!(reopened.publish("client", &event).await.unwrap(), receipt);
    assert!(reopened.pending(10).await.unwrap().is_empty());
    let db = sqlx::SqlitePool::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let rows: Vec<(i64, String)> =
        sqlx::query_as("SELECT action_id, status FROM actions ORDER BY action_id")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(
        rows,
        [
            (11, "succeeded".into()),
            (sent[0].0, "succeeded".into()),
            (sent[1].0, "unknown".into()),
            (sent[1].0 + 1, "skipped_predecessor".into())
        ]
    );
    let watched: String =
        sqlx::query_scalar("SELECT status FROM tool_calls WHERE name='attention_watch'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(watched, "succeeded");
    let usage: i64 = sqlx::query_scalar("SELECT total FROM cloud_usage")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(usage, 1);
}

#[tokio::test]
async fn restores_a_continuation_and_never_dispatches_the_read_twice() {
    use chat_core::{
        catalog::{Catalog, CatalogTool, EffectKind, Scope, ToolSpec},
        config::{Attention, Budget, Turn},
        context::ModelRequest,
        inbox::Hint,
        turn::{
            ActionStatus, ModelDriver, ModelStep, RequestedCall, TurnOutcome, run_with_catalog,
        },
    };
    use serde_json::{Value, json};
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    struct Script<'a>(&'a AtomicUsize);
    impl ModelDriver for Script<'_> {
        async fn step(&self, _: &Event) -> Result<ModelStep, String> {
            unreachable!()
        }
        async fn complete(&self, request: &ModelRequest<'_>) -> Result<ModelStep, String> {
            let invocation = self.0.fetch_add(1, Ordering::SeqCst);
            let (id, tool, args): (&str, &str, Value) = match invocation {
                0 => (
                    "find",
                    "platform_docs",
                    json!({"category":"poll","platform":"beta"}),
                ),
                1 => {
                    assert!(
                        request
                            .tools
                            .iter()
                            .any(|tool| tool.name == "platform_call")
                    );
                    let reference = &request.exchanges[0].results[0]["data"]["operation"];
                    assert!(reference.is_string());
                    (
                        "read",
                        "platform_call",
                        json!({"operation": reference, "arguments":{}}),
                    )
                }
                2 => return Err("fixture provider disconnected".into()),
                3 => {
                    assert_eq!(
                        request
                            .context
                            .unread
                            .iter()
                            .map(|e| e.external_event_id.as_str())
                            .collect::<Vec<_>>(),
                        ["event-1", "second", "third"],
                    );
                    assert_eq!(request.exchanges.len(), 2);
                    assert_eq!(request.exchanges[1].calls[0].id.as_deref(), Some("read"));
                    assert_eq!(request.exchanges[1].results[0]["data"]["winner"], "Friday");
                    ("send", "message_send", json!({"text":"Friday"}))
                }
                _ => panic!("extra invocation"),
            };
            Ok(ModelStep {
                calls: vec![RequestedCall {
                    id: Some(id.into()),
                    name: tool.into(),
                    arguments: Some(args),
                }],
                ..Default::default()
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.sqlite3");
    let trace = Mutex::new(Vec::new());
    let calls = AtomicUsize::new(0);
    let script = Script(&calls);
    let read_action = Mutex::new(None);
    let make_dispatch = || {
        |action: chat_core::turn::Action| {
            let status = if let Some(name) = action.tool {
                trace.lock().unwrap().push(name);
                *read_action.lock().unwrap() = Some(action.action_id);
                ActionStatus::Deferred
            } else {
                trace.lock().unwrap().push(action.text);
                ActionStatus::Succeeded
            };
            std::future::ready(status)
        }
    };
    let catalog = Catalog {
        tools: vec![CatalogTool {
            model_name: "lookup".into(),
            platform: "beta".into(),
            target: Scope {
                client_id: "beta".into(),
                account: "b".into(),
                conversation: "target".into(),
            },
            spec: ToolSpec {
                activity_kind: None,
                id: "poll.get".into(),
                category: "poll".into(),
                description: "Poll results".into(),
                input_schema: json!({"type":"object"}),
                output_schema: json!({"type":"object"}),
                min_role: None,
                effect: EffectKind::Read,
                usage: String::new(),
            },
        }],
        ..Default::default()
    };
    let budget = Budget::default();
    let turn = Turn::default();
    let attention = Attention::default();
    let inbox = Inbox::open(&path).await.unwrap();
    inbox.issue("a", "source", "source-digest").await.unwrap();
    inbox
        .issue("beta", "target", "target-digest")
        .await
        .unwrap();
    let origin = Scope {
        client_id: "a".into(),
        account: "a".into(),
        conversation: "room".into(),
    };
    inbox
        .set_tool_grant(&origin, &catalog.tools[0].target, "poll.get", true)
        .await
        .unwrap();
    let mut event = event("a");
    event.hint = Hint::Wake;
    event.kind = "attachment".into();
    event.content = json!({"parts":[{"type":"file","name":"poll.txt"}]});
    inbox.publish("a", &event).await.unwrap();
    let result = run_with_catalog(
        &inbox,
        &script,
        &budget,
        (&turn, &attention),
        ("2026-12-02", false),
        &catalog,
        make_dispatch(),
    )
    .await;
    assert_eq!(result.unwrap(), TurnOutcome::ActionRecorded);
    event.kind = "message".into();
    for id in ["second", "third"] {
        event.external_event_id = id.into();
        inbox.publish("a", &event).await.unwrap();
    }
    // Do not widen the audience of an already committed tool result, or
    // leapfrog an incompatible speaker to claim later messages.
    let mut guest = event.clone();
    guest.actor = "other-person".into();
    guest.external_event_id = "guest".into();
    inbox.publish("a", &guest).await.unwrap();
    event.external_event_id = "after-guest".into();
    inbox.publish("a", &event).await.unwrap();

    struct Button;
    impl ModelDriver for Button {
        async fn step(&self, event: &Event) -> Result<ModelStep, String> {
            assert_eq!(event.kind, "interaction.button");
            Ok(ModelStep::default())
        }
    }
    let mut click = guest;
    click.kind = "interaction.button".into();
    click.external_event_id = "button".into();
    inbox.publish("a", &click).await.unwrap();
    assert_eq!(
        run_with_catalog(
            &inbox,
            &Button,
            &budget,
            (&turn, &attention),
            ("2026-12-02", false),
            &catalog,
            make_dispatch()
        )
        .await
        .unwrap(),
        TurnOutcome::Silent
    );
    let waiting = run_with_catalog(
        &inbox,
        &script,
        &budget,
        (&turn, &attention),
        ("2026-12-02", false),
        &catalog,
        make_dispatch(),
    )
    .await
    .unwrap();
    assert_eq!(waiting, TurnOutcome::Idle);
    let id = read_action.lock().unwrap().unwrap();
    inbox
        .record_action(id, &ActionStatus::SucceededWith(json!({"winner":"Friday"})))
        .await
        .unwrap();
    let result = run_with_catalog(
        &inbox,
        &script,
        &budget,
        (&turn, &attention),
        ("2026-12-02", false),
        &catalog,
        make_dispatch(),
    )
    .await;
    assert_eq!(result.unwrap_err(), "fixture provider disconnected");
    assert_eq!(inbox.pending(10).await.unwrap().len(), 4);
    inbox.close().await;

    let inbox = Inbox::open(&path).await.unwrap();
    inbox.recover_actions().await.unwrap();
    let result = run_with_catalog(
        &inbox,
        &script,
        &budget,
        (&turn, &attention),
        ("2026-12-02", false),
        &catalog,
        make_dispatch(),
    )
    .await
    .unwrap();
    assert_eq!(result, TurnOutcome::ActionRecorded);
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    assert_eq!(trace.into_inner().unwrap(), ["poll.get", "Friday"]);
    let pending = inbox.pending(10).await.unwrap();
    assert_eq!(
        pending
            .iter()
            .map(|e| e.event.external_event_id.as_str())
            .collect::<Vec<_>>(),
        ["guest", "after-guest"]
    );
    assert_eq!(inbox.action_actors(id).await.unwrap(), ["person"]);
}

#[tokio::test]
async fn a_failed_first_provider_request_does_not_repeat_on_each_tick() {
    use chat_core::{
        config::Budget,
        inbox::Hint,
        turn::{ModelDriver, ModelStep, TurnOutcome, run_once},
    };

    struct Broken;
    impl ModelDriver for Broken {
        async fn step(&self, _: &Event) -> Result<ModelStep, String> {
            Err("fixture provider failure".into())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.sqlite3");
    let inbox = Inbox::open(&path).await.unwrap();
    let mut event = event("a");
    event.hint = Hint::Wake;
    inbox.publish("client", &event).await.unwrap();
    let budget = Budget::default();
    assert!(
        run_once(&inbox, &Broken, &budget, "2026-12-02", false)
            .await
            .is_err()
    );
    assert_eq!(
        run_once(&inbox, &Broken, &budget, "2026-12-02", false)
            .await
            .unwrap(),
        TurnOutcome::Idle
    );
    let db = sqlx::SqlitePool::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let usage: i64 = sqlx::query_scalar("SELECT total FROM cloud_usage")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(usage, 1);
}

#[tokio::test]
async fn history_search_filters_and_paginates_within_one_conversation() {
    use chat_core::{catalog::Scope, inbox::HistoryQuery};
    let dir = tempfile::tempdir().unwrap();
    let inbox = Inbox::open(&dir.path().join("history.db")).await.unwrap();
    let publish = |room: &str, id: &str, kind: &str, related: Option<&str>, text: &str| {
        let event: Event = serde_json::from_value(serde_json::json!({
            "account":"bot", "conversation":room, "external_event_id":id, "kind":kind,
            "actor":"alice", "relates_to":related, "content":{"text":text}
        }))
        .unwrap();
        let inbox = inbox.clone();
        async move { inbox.publish("adapter", &event).await.unwrap() }
    };
    publish("one", "1", "message", None, "中文第一条").await;
    publish("one", "2", "message", None, "中文第二条").await;
    publish("one", "3", "message", None, "中文撤回").await;
    publish("one", "4", "message.retract", Some("3"), "").await;
    publish("other", "5", "message", None, "中文别的会话").await;
    publish("one", "6", "message", None, "中文原文").await;
    publish("one", "7", "message.retract", Some("6"), "").await;
    publish("one", "8", "message.edit", Some("6"), "中文撤回后编辑").await;

    let scope = Scope {
        client_id: "adapter".into(),
        account: "bot".into(),
        conversation: "one".into(),
    };
    let mut filters = HistoryQuery {
        query: Some("中文".into()),
        limit: Some(1),
        ..Default::default()
    };
    let first = inbox.search_history(&scope, &filters).await.unwrap();
    assert_eq!(first["entries"][0]["text"], "中文第二条");
    filters.before = Some(first["next_before"].as_str().unwrap().into());
    let second = inbox.search_history(&scope, &filters).await.unwrap();
    assert_eq!(second["entries"][0]["text"], "中文第一条");
    assert!(second["next_before"].is_null());
}

#[tokio::test]
async fn local_read_grants_never_cross_a_conversation_or_authorize_writes() {
    use chat_core::catalog::{EffectKind, Scope};
    let dir = tempfile::tempdir().unwrap();
    let db = Inbox::open(&dir.path().join("state.sqlite3"))
        .await
        .unwrap();
    db.issue("client", "test", "digest").await.unwrap();
    let origin = Scope {
        client_id: "client".into(),
        account: "bot".into(),
        conversation: "one".into(),
    };
    let next = Scope {
        conversation: "two".into(),
        ..origin.clone()
    };
    db.set_same_scope_read("client", "bot", "poll.get", true)
        .await
        .unwrap();
    assert!(
        db.can_call_tool(&origin, &origin, "poll.get", EffectKind::Read)
            .await
            .unwrap()
    );
    assert!(
        db.can_call_tool(&next, &next, "poll.get", EffectKind::Read)
            .await
            .unwrap()
    );
    assert!(
        !db.can_call_tool(&origin, &next, "poll.get", EffectKind::Read)
            .await
            .unwrap()
    );
    assert!(
        !db.can_call_tool(&origin, &origin, "poll.get", EffectKind::Write)
            .await
            .unwrap()
    );
    db.set_same_scope_read("client", "bot", "poll.get", false)
        .await
        .unwrap();
    assert!(
        !db.can_call_tool(&origin, &origin, "poll.get", EffectKind::Read)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn concurrent_first_use_of_search_index_keeps_all_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let db = Inbox::open(&dir.path().join("first-use.db")).await.unwrap();
    let mut jobs = tokio::task::JoinSet::new();
    for n in 0..6 {
        let db = db.clone();
        jobs.spawn(async move {
            let mut msg = event("bot");
            for i in 0..16 {
                msg.external_event_id = format!("m-{n}-{i}");
                db.publish("client", &msg).await?;
            }
            Ok::<_, sqlx::Error>(())
        });
    }
    while let Some(job) = jobs.join_next().await {
        job.unwrap().unwrap();
    }
    assert_eq!(db.pending(100).await.unwrap().len(), 96);
}

#[tokio::test]
async fn adapter_replay_and_new_events_require_current_client_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("state.sqlite3");
    let inbox = Inbox::open(&file).await.unwrap();
    let cli = Inbox::open(&file).await.unwrap();
    cli.issue("a", "adapter", "old").await.unwrap();
    let e = event("account");
    let send = |digest| inbox.publish_authenticated("a", digest, &e);
    let first = send("old").await.unwrap().unwrap();
    cli.change_client_token("a", Some("new")).await.unwrap();
    cli.issue("b", "other", "old").await.unwrap();
    assert_eq!(send("old").await.unwrap(), None);
    assert_eq!(send("new").await.unwrap(), Some(first));
    assert!(cli.revoke("adapter").await.unwrap());
    assert_eq!(send("new").await.unwrap(), None);
    assert_eq!(
        inbox
            .publish_authenticated("a", "new", &event("second"))
            .await
            .unwrap(),
        None
    );
    assert_eq!(inbox.pending(10).await.unwrap().len(), 1);
}

#[tokio::test]
async fn route_role_requirements_follow_each_adapter_and_revocation() {
    let dir = tempfile::tempdir().unwrap();
    let inbox = Inbox::open(&dir.path().join("roles.db")).await.unwrap();
    inbox.issue("a", "first", "one").await.unwrap();
    inbox.issue("b", "second", "two").await.unwrap();
    inbox.require_adapter_roles("a").await.unwrap();
    let roles = |from, to| inbox.route_roles_required(from, to);
    assert_eq!(roles("a", "a").await.unwrap(), (true, true));
    assert_eq!(roles("a", "b").await.unwrap(), (true, false));
    assert_eq!(roles("b", "a").await.unwrap(), (false, true));
    assert!(inbox.revoke("first").await.unwrap());
    assert_eq!(roles("a", "b").await.unwrap(), (false, false));
}
