use chat_core::{
    catalog::{Catalog, Scope},
    config::{Attention, Budget, Turn},
    event::Event,
    inbox::Inbox,
    media::{ImageRequest, ImageStatus, InputPart},
    model::{ModelDriver, ModelRequest, ModelStep, RequestedCall},
    turn::{ActionStatus, CatalogProvider, run_with_catalog},
};
use serde_json::json;
use std::sync::Mutex;

struct Scenario {
    fetched: Mutex<Vec<String>>,
    input: Mutex<Vec<String>>,
    metering: bool,
    late_event: Option<(Inbox, Event)>,
}

impl CatalogProvider for Scenario {
    async fn for_scope(&self, _: &Scope) -> Result<Catalog, String> {
        Ok(Catalog::default())
    }

    async fn fetch_image(&self, request: &ImageRequest) -> Result<Vec<u8>, ImageStatus> {
        self.fetched.lock().unwrap().push(request.media_ref.clone());
        Ok(vec![42])
    }
}

impl ModelDriver for Scenario {
    fn supports_images(&self) -> bool {
        self.metering
    }

    async fn step(&self, _: &Event) -> Result<ModelStep, String> {
        unreachable!()
    }

    async fn complete(&self, request: &ModelRequest<'_>) -> Result<ModelStep, String> {
        let mut parts = vec![];
        for part in request.media_input.unwrap_or_default() {
            match part {
                InputPart::Text(text) => parts.push(text.clone()),
                InputPart::Image { bytes, .. } => parts.push(format!("bytes:{bytes:?}")),
            }
        }
        *self.input.lock().unwrap() = parts;
        if let Some((inbox, event)) = &self.late_event {
            inbox.publish("adapter", event).await.unwrap();
        }
        Ok(ModelStep {
            calls: vec![RequestedCall {
                id: Some("send".into()),
                name: "message_send".into(),
                arguments: Some(json!({"text":"test response"})),
            }],
            ..Default::default()
        })
    }
}

fn retract(target: &str) -> Event {
    serde_json::from_value(json!({
        "account":"a","conversation":"room","external_event_id":"retract",
        "kind":"message.retract","actor":"reader","relates_to":target,"content":{}
    }))
    .unwrap()
}

async fn run_case(
    retract_before: bool,
    late: Option<(Event, bool)>,
    image_enabled: bool,
    budget: Budget,
) {
    let dir = tempfile::tempdir().unwrap();
    let inbox = Inbox::open(&dir.path().join("state.db")).await.unwrap();
    let publish = |value| {
        let event: Event = serde_json::from_value(value).unwrap();
        let inbox = inbox.clone();
        async move { inbox.publish("adapter", &event).await.unwrap() }
    };
    publish(json!({
        "account":"a","conversation":"room","external_event_id":"first","kind":"message",
        "actor":"reader","content":{"parts":[{"type":"image","mime":"image/png","media_ref":"test-image"}]}
    })).await;
    if retract_before {
        inbox.publish("adapter", &retract("first")).await.unwrap();
    }
    publish(json!({
        "account":"a","conversation":"room","external_event_id":"question","kind":"message",
        "actor":"reader","hint":"wake","relates_to":"first","content":{"text":"read this"}
    }))
    .await;
    let scenario = Scenario {
        fetched: Mutex::default(),
        input: Mutex::default(),
        metering: image_enabled,
        late_event: late
            .as_ref()
            .map(|(event, _)| (inbox.clone(), event.clone())),
    };
    let sent = Mutex::new(0);
    run_with_catalog(
        &inbox,
        &scenario,
        &budget,
        (&Turn::default(), &Attention::default()),
        ("2026-01-01", false),
        &scenario,
        |_| async {
            *sent.lock().unwrap() += 1;
            ActionStatus::Succeeded
        },
    )
    .await
    .unwrap();
    let allowed = budget.total_cloud_calls_per_day > 0;
    let should_fetch = !retract_before && image_enabled && allowed;
    assert_eq!(
        scenario.fetched.lock().unwrap().len(),
        usize::from(should_fetch)
    );
    let input = scenario.input.lock().unwrap().join("\n");
    assert_eq!(input.contains("bytes:[42]"), should_fetch);
    if allowed {
        assert!(input.contains("read this"));
        assert!(!input.contains("test-image"));
    }
    assert_eq!(
        *sent.lock().unwrap(),
        usize::from(allowed && !late.as_ref().is_some_and(|(_, cancels)| *cancels))
    );
}

#[tokio::test]
async fn preserves_images_and_applies_retraction_and_budget() {
    run_case(false, None, true, Budget::default()).await;
    run_case(true, None, true, Budget::default()).await;
    run_case(
        false,
        Some((retract("first"), true)),
        true,
        Budget::default(),
    )
    .await;
    run_case(false, None, false, Budget::default()).await;
    run_case(
        false,
        None,
        true,
        Budget {
            total_cloud_calls_per_day: 0,
            ..Default::default()
        },
    )
    .await;
}

#[tokio::test]
async fn ordered_text_takes_precedence_for_pending_action_cancellation() {
    let event = |parts, fallback| {
        serde_json::from_value(json!({
            "account":"a","conversation":"room","external_event_id":"late",
            "kind":"message","actor":"reader","hint":"wake",
            "content":{"text":fallback,"parts":[{"type":"text","text":parts}]}
        }))
        .unwrap()
    };
    run_case(
        false,
        Some((event("cancel", "other"), true)),
        true,
        Budget::default(),
    )
    .await;
    run_case(
        false,
        Some((event("other", "cancel"), false)),
        true,
        Budget::default(),
    )
    .await;
}

#[tokio::test]
async fn on_demand_image_can_be_opened_in_a_follow_up_message() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Model {
        step: AtomicUsize,
        fetched: AtomicUsize,
    }

    impl CatalogProvider for Model {
        async fn for_scope(&self, _: &Scope) -> Result<Catalog, String> {
            Ok(Catalog::default())
        }
        async fn fetch_image(&self, request: &ImageRequest) -> Result<Vec<u8>, ImageStatus> {
            assert_eq!(request.media_ref, "photo-data");
            self.fetched.fetch_add(1, Ordering::SeqCst);
            Ok(vec![42])
        }
    }

    impl ModelDriver for Model {
        fn supports_images(&self) -> bool {
            true
        }
        fn opens_images_on_demand(&self) -> bool {
            true
        }
        async fn step(&self, _: &Event) -> Result<ModelStep, String> {
            unreachable!()
        }
        async fn complete(&self, request: &ModelRequest<'_>) -> Result<ModelStep, String> {
            let parts = request.media_input.unwrap();
            let image_count = parts
                .iter()
                .filter(|part| matches!(part, InputPart::Image { .. }))
                .count();
            match self.step.fetch_add(1, Ordering::SeqCst) {
                0 => assert_eq!(image_count, 0),
                1 => {
                    assert_eq!(image_count, 0);
                    assert!(request.tools.iter().any(|tool| tool.name == "image_open"));
                    assert!(parts.iter().any(
                        |part| matches!(part, InputPart::Text(text) if text.contains("img_1_0"))
                    ));
                    return Ok(ModelStep {
                        calls: vec![RequestedCall {
                            id: Some("open".into()),
                            name: "image_open".into(),
                            arguments: Some(json!({"id":"img_1_0"})),
                        }],
                        ..Default::default()
                    });
                }
                2 => {
                    assert_eq!(image_count, 1);
                    assert_eq!(
                        request.exchanges[0].results[0]["data"]["image_status"],
                        "ready"
                    );
                }
                _ => panic!("unexpected model call"),
            }
            Ok(ModelStep::default())
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let inbox = Inbox::open(&dir.path().join("state.db")).await.unwrap();
    let model = Model::default();
    for (id, content) in [
        (
            "photo",
            json!({"parts":[{"type":"image","mime":"image/png","media_ref":"photo-data"}]}),
        ),
        ("question", json!({"text":"What is in the image?"})),
    ] {
        let event = serde_json::from_value(json!({
            "account":"bot","conversation":"direct","external_event_id":id,
            "kind":"message","actor":"alice","hint":"wake","content":content
        }))
        .unwrap();
        inbox.publish("adapter", &event).await.unwrap();
        run_with_catalog(
            &inbox,
            &model,
            &Budget::default(),
            (&Turn::default(), &Attention::default()),
            ("2026-01-01", false),
            &model,
            |_| async { panic!("unexpected dispatch") },
        )
        .await
        .unwrap();
    }
    assert_eq!(model.fetched.load(Ordering::SeqCst), 1);
    assert_eq!(model.step.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn attachment_ids_bind_the_origin_turn_to_durable_binary_parts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("attachments.db");
    let inbox = Inbox::open(&path).await.unwrap();
    let scope = Scope {
        client_id: "adapter".into(),
        account: "a".into(),
        conversation: "room".into(),
    };
    let original: Event = serde_json::from_value(json!({
        "account":"a","conversation":"room","external_event_id":"original","kind":"message",
        "actor":"reader","hint":"wake","content":{"parts":[
            {"type":"text","text":" "},
            {"type":"image","mime":"image/png","media_ref":"opaque-photo"},
            {"type":"attachment","filename":"agenda.pdf","mime":"application/pdf","size_bytes":13,
             "media_ref":"opaque-file","url":"https://private.example/agenda"},
            {"type":"video","name":"/private/recording","media_ref":"opaque-video"},
            {"type":"mention","actor":"reader","media_ref":"opaque-mention"},
            {"type":"file","name":"missing.txt"}
        ]}
    }))
    .unwrap();
    let seq = inbox.publish("adapter", &original).await.unwrap().seq;
    let model = Scenario {
        fetched: Mutex::default(),
        input: Mutex::default(),
        metering: false,
        late_event: None,
    };
    let action_id = Mutex::new(0);
    run_with_catalog(
        &inbox,
        &model,
        &Budget::default(),
        (&Turn::default(), &Attention::default()),
        ("2026-01-01", false),
        &model,
        |action| {
            *action_id.lock().unwrap() = action.action_id;
            async { ActionStatus::Succeeded }
        },
    )
    .await
    .unwrap();
    let action_id = *action_id.lock().unwrap();
    assert!(action_id > 0);
    assert!(model.fetched.lock().unwrap().is_empty());
    let prompt = model.input.lock().unwrap().join("\n");
    let photo = format!("img_{seq}_1");
    let file = format!("att_{seq}_2");
    let video = format!("att_{seq}_3");
    for expected in [&photo, &file, &video] {
        assert!(prompt.contains(expected));
    }
    assert!(!prompt.contains("opaque-") && !prompt.contains("private"));
    drop(inbox);
    let inbox = Inbox::open(&path).await.unwrap();
    let query = chat_core::inbox::HistoryQuery {
        attachments_only: true,
        ..Default::default()
    };
    let result = inbox.search_history(&scope, &query).await.unwrap();
    assert!(!result.to_string().contains("opaque-") && !result.to_string().contains("private"));
    let attachments = &result["entries"][0]["attachments"];
    assert_eq!(attachments[0]["image_id"], photo);
    assert_eq!(attachments[1]["attachment_id"], file);
    assert_eq!(attachments[1]["mime"], "application/pdf");
    assert_eq!(attachments[1]["name"], "agenda.pdf");
    assert_eq!(attachments[1]["size_bytes"], 13);
    assert_eq!(attachments[2]["attachment_id"], video);
    assert!(attachments[3]["attachment_id"].is_null());
    let source = inbox
        .action_attachment_source(&scope, &file, action_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(source.scope, scope);
    assert_eq!(source.external_event_id, "original");
    assert_eq!(source.part_index, 2);
    assert_eq!(source.media_ref, "opaque-file");
    for invalid in [
        format!("img_{seq}_2"),
        format!("att_{seq}_1"),
        format!("att_{seq}_4"),
        format!("att_{seq}_5"),
        "/path/to/file".into(),
        "https://private.example".into(),
    ] {
        assert!(
            inbox
                .attachment_source(&scope, &invalid, seq)
                .await
                .unwrap()
                .is_none()
        );
    }
    for wrong in [
        Scope {
            client_id: "another".into(),
            ..scope.clone()
        },
        Scope {
            account: "another".into(),
            ..scope.clone()
        },
        Scope {
            conversation: "another".into(),
            ..scope.clone()
        },
    ] {
        assert!(
            inbox
                .attachment_source(&wrong, &file, seq)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            inbox
                .action_attachment_source(&wrong, &file, action_id)
                .await
                .unwrap()
                .is_none()
        );
    }
    let edited = Event {
        external_event_id: "update".into(),
        kind: "message.edit".into(),
        conversation_options: chat_core::event::ConversationOptions {
            relates_to: Some("original".into()),
            ..Default::default()
        },
        ..original
    };
    let new_seq = inbox.publish("adapter", &edited).await.unwrap().seq;
    let new_file = format!("att_{new_seq}_2");
    assert!(
        inbox
            .attachment_source(&scope, &file, new_seq)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        inbox
            .action_attachment_source(&scope, &new_file, action_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        inbox
            .attachment_source(&scope, &new_file, new_seq)
            .await
            .unwrap()
            .is_some()
    );
    inbox
        .publish("adapter", &retract("original"))
        .await
        .unwrap();
    assert!(
        inbox
            .attachment_source(&scope, &new_file, new_seq)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        inbox.search_history(&scope, &query).await.unwrap()["entries"],
        json!([])
    );
}

#[tokio::test]
async fn adapter_audio_and_excerpts_are_local_until_read_and_revoked_with_source() {
    #[derive(Default)]
    struct Recorder(Mutex<Vec<String>>);

    impl CatalogProvider for Recorder {
        async fn for_scope(&self, _: &Scope) -> Result<Catalog, String> {
            Ok(Catalog::default())
        }

        async fn fetch_image(&self, _: &ImageRequest) -> Result<Vec<u8>, ImageStatus> {
            panic!("an audio or file fallback requested image bytes");
        }
    }

    impl ModelDriver for Recorder {
        fn opens_images_on_demand(&self) -> bool {
            true
        }

        async fn step(&self, _: &Event) -> Result<ModelStep, String> {
            unreachable!()
        }

        async fn complete(&self, request: &ModelRequest<'_>) -> Result<ModelStep, String> {
            let input = request
                .media_input
                .unwrap()
                .iter()
                .map(|part| match part {
                    InputPart::Text(text) => text.as_str(),
                    InputPart::Image { .. } => panic!("derived text is not a native image"),
                })
                .collect::<Vec<_>>()
                .join("\n");
            assert!(!input.contains("opaque-"));
            self.0.lock().unwrap().push(input);
            Ok(ModelStep::default())
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let inbox = Inbox::open(&dir.path().join("stage-e.db")).await.unwrap();
    let recorder = Recorder::default();
    let fixtures: Vec<Event> =
        include_str!("../../../examples/adapter/fixtures/attachment-text-v1.jsonl")
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
    let scope = Scope {
        client_id: "adapter".into(),
        account: "bot".into(),
        conversation: "room".into(),
    };
    let budget = Budget::default();
    let turn = Turn::default();
    let attention = Attention::default();
    let run = || {
        run_with_catalog(
            &inbox,
            &recorder,
            &budget,
            (&turn, &attention),
            ("2026-01-01", false),
            &recorder,
            |_| async { panic!("no action requested") },
        )
    };
    for index in 0..100 {
        let mut event = fixtures[0].clone();
        event.conversation = "unattended".into();
        event.external_event_id = format!("unattended-{index}");
        inbox.publish("adapter", &event).await.unwrap();
    }
    assert_eq!(run().await.unwrap(), chat_core::turn::TurnOutcome::Idle);
    assert!(recorder.0.lock().unwrap().is_empty());

    let mut original = fixtures[0].clone();
    original.hint = chat_core::event::Hint::Wake;
    inbox.publish("adapter", &original).await.unwrap();
    run().await.unwrap();
    assert!(recorder.0.lock().unwrap()[0].contains("[语音转写 adapter_asr]"));
    assert!(recorder.0.lock().unwrap()[0].contains("[附件摘录 adapter"));
    let query = chat_core::inbox::HistoryQuery {
        query: Some("会议延到十点".into()),
        attachments_only: true,
        ..Default::default()
    };
    let found = inbox.search_history(&scope, &query).await.unwrap();
    assert_eq!(found["entries"][0]["external_event_id"], "audio-1");
    assert!(!found.to_string().contains("opaque-"));
    let adjacent = Scope {
        conversation: "different-room".into(),
        ..scope.clone()
    };
    assert_eq!(
        inbox.search_history(&adjacent, &query).await.unwrap()["entries"],
        json!([])
    );

    inbox.publish("adapter", &fixtures[1]).await.unwrap();
    run().await.unwrap();
    assert!(!recorder.0.lock().unwrap()[1].contains("会议延到十点"));
    assert!(recorder.0.lock().unwrap()[1].contains("会议延到十一点"));

    inbox.publish("adapter", &fixtures[2]).await.unwrap();
    run().await.unwrap();
    inbox.publish("adapter", &fixtures[3]).await.unwrap();
    run().await.unwrap();
    {
        let input = recorder.0.lock().unwrap();
        assert!(!input[2].contains("会议延到十一点"));
        assert!(!input[3].contains("会议延到十一点"));
        assert!(input[3].contains("语音，暂无转写"));
    }
    let results = inbox
        .search_history(&scope, &chat_core::inbox::HistoryQuery::default())
        .await
        .unwrap();
    assert!(!results.to_string().contains("会议延到十一点"));
}

#[tokio::test]
async fn reply_using_a_recent_transcript_is_suppressed_if_the_recording_is_revoked() {
    let dir = tempfile::tempdir().unwrap();
    let inbox = Inbox::open(&dir.path().join("stage-e-revocation.db"))
        .await
        .unwrap();
    let original: Event = serde_json::from_value(json!({
        "account":"a","conversation":"room","actor":"reader","external_event_id":"audio",
        "kind":"message","hint":"wake",
        "content":{"parts":[{"type":"audio","transcript":{"source":"platform","text":"会议延到十点"}}]}
    }))
    .unwrap();
    let follow_up: Event = serde_json::from_value(json!({
        "account":"a","conversation":"room","actor":"reader","external_event_id":"question",
        "kind":"message","hint":"wake","content":{"text":"刚说几点？"}
    }))
    .unwrap();
    let sends = Mutex::new(0);
    for (event, late_event) in [
        (original, None),
        (follow_up, Some((inbox.clone(), retract("audio")))),
    ] {
        inbox.publish("adapter", &event).await.unwrap();
        let driver = Scenario {
            fetched: Mutex::default(),
            input: Mutex::default(),
            metering: false,
            late_event,
        };
        run_with_catalog(
            &inbox,
            &driver,
            &Budget::default(),
            (&Turn::default(), &Attention::default()),
            ("2026-01-01", false),
            &driver,
            |_| async {
                *sends.lock().unwrap() += 1;
                ActionStatus::Succeeded
            },
        )
        .await
        .unwrap();
    }
    assert_eq!(*sends.lock().unwrap(), 1);
}
