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
