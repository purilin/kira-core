//! Exercise real tool discovery, dispatch, media authorization and provider requests.
use super::*;
use chat_core::{config::Config, permissions::Role};
use tokio::task::JoinHandle;

async fn drawing_server() -> (std::net::SocketAddr, JoinHandle<()>, Vec<u8>) {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(3, 2, image::Rgb([0, 100, 200]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let original = png.into_inner();
    let input = original.clone();
    let data = STANDARD.encode(&original);
    let server = axum::Router::new().route("/v1/images/generations", axum::routing::post(
        move |headers: axum::http::HeaderMap, axum::Json(body): axum::Json<serde_json::Value>| {
            let encoded = data.clone();
            async move {
                assert_eq!(headers["authorization"], "Bearer image-fixture-key");
                assert_eq!(body, json!({"model":"gpt-image-1","prompt":"blue heron","size":"1536x1024","n":1}));
                axum::Json(json!({"data":[{"b64_json":encoded}]}))
            }
        }
    ));
    let server = server.route(
        "/v1/images/edits",
        axum::routing::post(
            move |headers: axum::http::HeaderMap, body: axum::body::Bytes| async move {
                assert_eq!(headers["authorization"], "Bearer image-fixture-key");
                assert!(
                    headers["content-type"]
                        .to_str()
                        .unwrap()
                        .starts_with("multipart/form-data;")
                );
                let form = String::from_utf8_lossy(&body);
                for field in [
                    "name=\"prompt\"\r\n\r\nwatercolor",
                    "name=\"model\"\r\n\r\ngpt-image-1",
                    "image/png",
                    "name=\"size\"\r\n\r\n1024x1024",
                ] {
                    assert!(form.contains(field), "{field}");
                }
                if form.contains("name=\"image[]\"") {
                    assert!(form.contains("name=\"image[]\"; filename=\"reference_0.png\""));
                    assert!(form.contains("name=\"image[]\"; filename=\"reference_1.png\""));
                } else {
                    assert!(form.contains("name=\"image\"; filename=\"reference.png\""));
                }
                assert!(body.windows(input.len()).any(|window| window == input));
                axum::Json(json!({"data":[{"b64_json":STANDARD.encode(&input)}]}))
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });

    (addr, server, original)
}

async fn mock_adapter(
    platforms: &PlatformSessions,
    inbox: &Inbox,
    original: Vec<u8>,
) -> (JoinHandle<()>, JoinHandle<()>) {
    use tokio::sync::{mpsc, oneshot};
    let (media_requests, mut media) = mpsc::channel(4);
    let (checks, mut queries) = mpsc::channel::<crate::platforms::authorization::Query>(8);
    inbox.issue("adapter", "adapter", "test").await.unwrap();
    inbox.require_adapter_roles("adapter").await.unwrap();
    let auth = serde_json::from_value(json!({
        "version":1,"revision":"r1","standard":{"media.fetch":"guest"}
    }))
    .unwrap();
    let responder = tokio::spawn(async move {
        while let Some(query) = queries.recv().await {
            assert_eq!(query.check.origin, query.check.target);
            assert!(matches!(
                query.check.operation.as_str(),
                "core.role" | "media.fetch"
            ));
            assert!(query.check.arguments.is_none());
            let _ = query.reply.send(crate::platforms::authorization::Decision {
                allowed: true,
                role: Role::Guest,
                revision: "r1".into(),
            });
        }
    });
    let mut session = crate::platforms::Session {
        id: uuid::Uuid::new_v4(),
        replaced: oneshot::channel().0,
        actions: mpsc::channel(1).0,
        media: Default::default(),
        media_requests,
        file_upload: false,
        message_send: false,
        reply_media: Default::default(),
        actor_scope: Default::default(),
        turn_status: None,
        processing: None,
        label: "adapter".into(),
        accounts: ["bot".into()].into(),
        capabilities: Default::default(),
        authorization: Some((auth, checks)),
        config: None,
        conversation_guidance: Default::default(),
    };
    session.media.fetch = true;
    platforms.register("adapter".into(), session).await;
    let fetch = tokio::spawn(async move {
        let mut count = 0usize;
        while let Some(request) = media.recv().await {
            let ext_id = serde_json::to_value(request.frame(uuid::Uuid::nil())).unwrap()
                ["external_event_id"]
                .as_str()
                .unwrap()
                .to_owned();
            assert!(matches!(ext_id.as_str(), "chat" | "mixed"), "{ext_id}");
            let authority = request.authority.as_ref().unwrap();
            assert_eq!(authority.revision, "r1");
            assert_eq!(authority.actors, ["guest"]);
            request.completion.send(Ok(original.clone())).unwrap();
            count += 1;
            if count == 2 {
                break;
            }
        }
    });
    (responder, fetch)
}

#[tokio::test]
async fn drawing_obeys_roles_and_quota_and_saves_provider_output() {
    use chat_core::{
        event::Event,
        model::{ModelDriver, ModelRequest, ModelStep, RequestedCall},
        turn::{run_outbox_once, run_with_catalog},
    };
    use std::sync::Mutex;

    #[derive(Default)]
    struct TestDriver(Mutex<Vec<String>>, Mutex<serde_json::Value>);
    impl ModelDriver for TestDriver {
        async fn step(&self, _: &Event) -> Result<ModelStep, String> {
            unreachable!()
        }
        async fn complete(&self, request: &ModelRequest<'_>) -> Result<ModelStep, String> {
            if let Some(exchange) = request.exchanges.last() {
                let result = &exchange.results[0];
                let value = result["data"]["path"]
                    .as_str()
                    .or_else(|| result["data"]["code"].as_str())
                    .or_else(|| result["status"].as_str())
                    .unwrap();
                self.0.lock().unwrap().push(value.into());
                return Ok(ModelStep::default());
            }
            let tool = request
                .tools
                .iter()
                .find(|t| t.name == crate::ai::image::TOOL)
                .expect("draw tool");
            let args = self.1.lock().unwrap().clone();
            if let Some(id) = args["image_id"].as_str() {
                assert!(tool.schema["properties"].get("image_id").is_some());
                if request.context.trigger.external_event_id == "chat" {
                    assert!(request.media_input.unwrap().iter().any(|part|
                        matches!(part,chat_core::media::InputPart::Text(text) if text.contains(id))));
                }
            }
            Ok(ModelStep {
                calls: vec![RequestedCall {
                    id: Some("draw".into()),
                    name: crate::ai::image::TOOL.into(),
                    arguments: Some(args),
                }],
                ..ModelStep::default()
            })
        }
    }

    let (addr, server, original) = drawing_server().await;
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("test.db");
    let inbox = Inbox::open(&database).await.unwrap();
    let credentials = Arc::new(crate::ai::credentials::ModelCredentials::load(&database));
    let workspace = Arc::new(Workspace::open(dir.path()).unwrap());
    let config = Config::parse(&format!("[image_generation]\nenabled=true\nprovider='openai'\ndaily_limit=4\nbase_url='http://{addr}/v1'")).unwrap();
    credentials
        .save_image_key(&config.image_generation, "image-fixture-key")
        .await
        .unwrap();
    let mut other = config.image_generation.clone();
    other.base_url = Some(format!("http://{addr}/other"));
    assert_ne!(credentials.image_credentials(&other).1, "stored_key");
    let (update, settings) = tokio::sync::watch::channel(config.clone());
    let runtime = ToolRuntime::new(
        inbox.clone(),
        PlatformSessions::default(),
        Arc::new(PluginRegistry::default()),
        Some(workspace),
        settings,
        credentials,
    );
    let origin = Scope {
        client_id: "adapter".into(),
        account: "bot".into(),
        conversation: "room".into(),
    };
    let event = |id| {
        serde_json::from_value::<Event>(json!({
        "account":"bot","conversation":"room","actor":"guest","conversation_kind":"direct",
        "external_event_id":id,"kind":"message","hint":"wake","delivery":"immediate","content":{"text":"画一张图"}
    })).unwrap()
    };
    let visible = |catalog: Catalog| {
        catalog
            .tools
            .iter()
            .any(|tool| tool.spec.id == crate::ai::image::TOOL)
    };
    assert!(!visible(
        runtime.for_turn(&origin, &[event("before")]).await.unwrap()
    ));
    update.send_modify(|c| c.image_generation.min_role = Role::Guest);
    runtime.workspace.as_ref().unwrap().write_scoped(&origin, "not-an-image.png", b"no").unwrap();
    let driver = TestDriver::default();
    let day = chat_core::clock::utc_today();
    let (responder, fetch) = mock_adapter(&runtime.platforms, &inbox, original).await;
    for id in [
        "first",
        "missing",
        "invalid",
        "empty_arr",
        "too_many",
        "sessions",
        "chat",
        "file",
        "mixed",
        "limit",
    ] {
        let mut next = event(id);
        if matches!(id, "chat" | "mixed") {
            next.content = json!({"text":"把这张图改成水彩风","parts":[{"type":"image","media_ref":"photo","mime":"image/png"}]});
        }
        let seq = inbox.publish(&origin.client_id, &next).await.unwrap().seq;
        *driver.1.lock().unwrap() = match id {
            "chat" => json!({"prompt":"watercolor","image_id":format!("img_{seq}_0")}),
            "file" => {
                json!({"prompt":"watercolor","reference_path":driver.0.lock().unwrap()[0]})
            }
            "mixed" => {
                json!({
                    "prompt":"watercolor",
                    "image_ids":[format!("img_{seq}_0"), format!("img_{seq}_0")],
                    "reference_paths":[driver.0.lock().unwrap()[0]]
                })
            }
            "missing" => json!({"prompt":"watercolor","image_id":format!("img_{}_0",seq+1)}),
            "invalid" => json!({"prompt":"watercolor","reference_path":"not-an-image.png"}),
            "empty_arr" => json!({"prompt":"watercolor","image_ids":[]}),
            "too_many" => json!({
                "prompt":"watercolor",
                "image_ids":["img_1_0","img_2_0","img_3_0"],
                "reference_paths":["a.png","b.png"]
            }),
            "sessions" => json!({"prompt":"watercolor","reference_paths":["sessions/other/x.png"]}),
            _ => json!({"prompt":"blue heron","aspect_ratio":"3:2"}),
        };
        let run = || {
            run_with_catalog(
                &inbox,
                &driver,
                &config.budget,
                (&config.turn, &config.attention),
                (&day, false),
                &runtime,
                |action| runtime.dispatch(action),
            )
        };
        run().await.unwrap();
        assert!(
            run_outbox_once(&inbox, &runtime, &config.attention, |action| runtime
                .dispatch(action))
            .await
            .unwrap()
        );
        run().await.unwrap();
    }
    let results = driver.0.into_inner().unwrap();
    assert!(results[0].starts_with("generated/"));
    assert_eq!(
        image::open(dir.path().join(runtime.workspace.as_ref().unwrap().resolve_physical(&origin, &results[0]).unwrap())).unwrap().width(),
        3
    );
    tokio::time::timeout(Duration::from_secs(2), fetch)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        results[1..6],
        [
            "reference_unavailable",
            "reference_invalid",
            "invalid_arguments",
            "too_many_references",
            "permission_denied"
        ]
    );
    for edited in &results[6..9] {
        assert!(edited.starts_with("generated/"), "{edited}");
        assert_ne!(*edited, results[0]);
    }
    assert_eq!(results[9], "image_daily_limit");
    assert_eq!(inbox.image_generation_used(&day).await.unwrap(), 4);
    // Permission to draw from text alone does not grant either source.
    update.send_modify(|c| c.permissions.internal.mode = chat_core::permissions::Mode::Roles);
    let restricted = runtime
        .for_turn(&origin, &[event("restricted")])
        .await
        .unwrap();
    let fields = &restricted
        .tools
        .iter()
        .find(|t| t.model_name == crate::ai::image::TOOL)
        .unwrap()
        .spec
        .input_schema["properties"];
    assert!(
        fields.get("image_id").is_none()
            && fields.get("image_ids").is_none()
            && fields.get("reference_path").is_none()
            && fields.get("reference_paths").is_none()
    );
    assert!(fields.get("prompt").is_some());
    update.send_modify(|c| c.image_generation.enabled = false);
    assert!(!visible(
        runtime.for_turn(&origin, &[event("after")]).await.unwrap()
    ));
    drop(runtime);
    responder.await.unwrap();
    server.abort();
}
