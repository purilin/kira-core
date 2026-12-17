use axum::{Json, Router, routing::post};
use chat_core::{inbox::Event, turn::ModelDriver};
use kira_ai::ChatDriver;
use serde_json::{Value, json};

#[tokio::test]
async fn rig_reads_event_and_reports_provider_usage() {
    async fn complete(Json(request): Json<Value>) -> Json<Value> {
        assert_eq!(request["model"], "mock-model");
        assert!(request["messages"].to_string().contains("hello"));
        Json(json!({
            "id": "chat-1", "object": "chat.completion", "created": 1, "model": "mock-model",
            "choices": [{"index":0, "finish_reason":"stop", "message":{"role":"assistant", "content":"read"}}],
            "usage": {"prompt_tokens":12,"completion_tokens":2,"total_tokens":14}
        }))
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route("/v1/chat/completions", post(complete)),
        )
        .await
        .unwrap();
    });
    let config = rig_core::providers::openai::OpenAIConfig::new("test-key")
        .with_base_url(format!("http://{address}/v1"));
    let driver = ChatDriver::new(config.client().chat("mock-model").erase());
    let result = driver
        .step(&Event {
            account: "a".into(),
            conversation: "room".into(),
            external_event_id: "e".into(),
            kind: "message".into(),
            actor: "person".into(),
            hint: Default::default(),
            content: json!({"text":"hello"}),
            conversation_options: Default::default(),
        })
        .await
        .unwrap();
    assert_eq!(result.text, "read");
    assert!(result.calls.is_empty());
    assert_eq!(result.input_tokens, Some(12));
    assert_eq!(result.output_tokens, Some(2));
    server.abort();
}

#[tokio::test]
async fn model_input_preserves_event_order_and_bounds_only_oversized_content() {
    use chat_core::context::{HistoryItem, TurnContext};

    async fn complete(Json(request): Json<Value>) -> Json<Value> {
        let input: Value =
            serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
        let unread = input["unread_events"].as_array().unwrap();
        assert_eq!(input["trigger_event_id"], "2");
        assert_eq!(
            input["history"][0],
            json!({"role":"assistant","content":"last reply"})
        );
        assert_eq!(unread.len(), 3);
        assert_eq!(unread[0]["external_event_id"], "1");
        assert_eq!(unread[0]["content"], json!({"text":"x".repeat(2037)}));
        assert_eq!(unread[1]["actor"], "person");
        assert_eq!(unread[1]["conversation_kind"], "group");
        assert_eq!(unread[1]["relates_to"], "1");
        assert_eq!(
            unread[1]["content"],
            json!({"text":"界".repeat(466),"truncated":true})
        );
        assert_eq!(unread[2]["content"], json!({"text":null,"truncated":true}));
        Json(
            json!({"id":"bounded","object":"chat.completion","created":1,"model":"mock-model",
            "choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"read"}}]}),
        )
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new().route("/v1/chat/completions", post(complete));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let provider = rig_core::providers::openai::OpenAIConfig::new("test-key")
        .with_base_url(format!("http://{address}/v1"));
    let driver = ChatDriver::new(provider.client().chat("mock-model").erase());

    let event = |id: &str, content: Value| -> Event {
        serde_json::from_value(
            json!({"account":"a","conversation":"room","external_event_id":id,
            "kind":"message","actor":"person","conversation_kind":"group","relates_to":"1",
            "content":content}),
        )
        .unwrap()
    };
    let unread = [
        event("1", json!({"text":"x".repeat(2037)})),
        event("2", json!({"text":"界".repeat(1000)})),
        event("3", json!({"legacy_data":"y".repeat(2049)})),
    ];
    let history = [HistoryItem {
        role: "assistant",
        content: json!("last reply"),
    }];
    driver
        .step_with_context(&TurnContext {
            trigger: &unread[1],
            unread: &unread,
            history: &history,
            timezone: "UTC",
        })
        .await
        .unwrap();
    assert_eq!(unread[1].content["text"], "界".repeat(1000));
    server.abort();
}

#[tokio::test]
async fn keeps_all_calls_in_provider_order_and_marks_truncation() {
    use axum::extract::State;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    async fn complete(State(requests): State<Arc<AtomicUsize>>) -> Json<Value> {
        let step = requests.fetch_add(1, Ordering::SeqCst);
        let calls = [
            ("a", "message_send", json!({"text":"a"})),
            ("b", "attention_watch", json!({"actor":"me","seconds":5})),
            ("c", "message_send", json!({"text":"c"})),
        ]
        .into_iter()
        .map(|(id, name, args)| {
            json!({
                "id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}
            })
        })
        .collect::<Vec<_>>();
        Json(
            json!({"id":"response","object":"chat.completion","created":1,"model":"mock-model",
            "choices":[{"index":0,"finish_reason": if step == 0 { "tool_calls" } else { "length" },
                "message":{"role":"assistant","tool_calls":calls}}]}),
        )
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route("/v1/chat/completions", post(complete))
        .with_state(requests.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let provider = rig_core::providers::openai::OpenAIConfig::new("test-key")
        .with_base_url(format!("http://{address}/v1"));
    let driver = ChatDriver::new(provider.client().chat("mock-model").erase());
    let event = Event {
        account: "account".into(),
        conversation: "room".into(),
        external_event_id: "1".into(),
        kind: "message".into(),
        actor: "me".into(),
        hint: Default::default(),
        content: json!({"text":"test"}),
        conversation_options: Default::default(),
    };
    let step = driver.step(&event).await.unwrap();
    assert!(!step.incomplete);
    assert_eq!(
        step.calls
            .iter()
            .map(|call| (call.id.as_deref(), call.name.as_str()))
            .collect::<Vec<_>>(),
        [
            (Some("a"), "message_send"),
            (Some("b"), "attention_watch"),
            (Some("c"), "message_send")
        ]
    );
    assert_eq!(
        step.calls[1].arguments,
        Some(json!({"actor":"me","seconds":5}))
    );
    assert!(driver.step(&event).await.unwrap().incomplete);
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    server.abort();
}

#[tokio::test]
async fn sends_ordered_native_images_before_replayed_tool_results() {
    use chat_core::{
        catalog::OfferedTool,
        context::TurnContext,
        media::{ImageMime, InputPart},
        model::{ModelRequest, RequestedCall, ToolExchange},
    };

    async fn complete(Json(request): Json<Value>) -> Json<Value> {
        let messages = request["messages"].as_array().unwrap();
        assert_eq!(messages[1]["role"], "user");
        assert_eq!(
            messages[1]["content"],
            json!([
                {"type":"image_url","image_url":{"url":"data:image/png;base64,AQID","detail":"auto"}},
                {"type":"text","text":"Compare these two"},
                {"type":"image_url","image_url":{"url":"data:image/jpeg;base64,BAUG","detail":"auto"}}
            ])
        );
        assert_eq!(messages[2]["role"], "assistant");
        assert_eq!(messages[2]["tool_calls"][0]["id"], "lookup-1");
        assert_eq!(messages[3]["role"], "tool");
        assert_eq!(messages[3]["tool_call_id"], "lookup-1");
        assert_eq!(messages[3]["content"], "\"found\"");
        assert_eq!(request["tools"][0]["function"]["name"], "message_send");
        Json(json!({
            "id":"response", "object":"chat.completion", "created":1, "model":"mock-model",
            "choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"read"}}]
        }))
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new().route("/v1/chat/completions", post(complete));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let provider = rig_core::providers::openai::OpenAIConfig::new("test-key")
        .with_base_url(format!("http://{address}/v1"));
    let driver = ChatDriver::new(provider.client().chat("mock-model").erase());
    let trigger = serde_json::from_value::<Event>(json!({
        "account":"a","conversation":"room","external_event_id":"1",
        "kind":"message","actor":"person","content":{"text":"Compare these two"}
    }))
    .unwrap();
    let result = driver
        .complete(&ModelRequest {
            context: &TurnContext {
                trigger: &trigger,
                unread: std::slice::from_ref(&trigger),
                history: &[],
                timezone: "UTC",
            },
            speech_markup: None,
            media_input: Some(&[
                InputPart::Image {
                    mime: ImageMime::Png,
                    bytes: vec![1, 2, 3],
                },
                InputPart::Text("Compare these two".into()),
                InputPart::Image {
                    mime: ImageMime::Jpeg,
                    bytes: vec![4, 5, 6],
                },
            ]),
            tools: &[OfferedTool {
                name: "message_send".into(),
                description: "Send a conversation message".into(),
                schema: json!({"type":"object"}),
            }],
            exchanges: &[ToolExchange {
                calls: vec![RequestedCall {
                    id: Some("lookup-1".into()),
                    name: "tools_find".into(),
                    arguments: Some(json!({})),
                }],
                results: vec![json!("found")],
            }],
            platforms: &[],
            activity: &[],
        })
        .await
        .unwrap();
    assert_eq!(result.text, "read");
    server.abort();
}
