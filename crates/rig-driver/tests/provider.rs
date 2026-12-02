use axum::{Json, Router, routing::post};
use chat_core::{inbox::Event, turn::ModelDriver};
use rig_driver::RigDriver;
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
    let driver = RigDriver::new(config.client().chat("mock-model").erase());
    let result = driver
        .step(&Event {
            account: "a".into(),
            conversation: "room".into(),
            external_event_id: "e".into(),
            kind: "message".into(),
            actor: "person".into(),
            hint: Default::default(),
            content: json!({"text":"hello"}),
        })
        .await
        .unwrap();
    assert_eq!(result.text, "read");
    assert_eq!(result.input_tokens, Some(12));
    assert_eq!(result.output_tokens, Some(2));
    server.abort();
}
