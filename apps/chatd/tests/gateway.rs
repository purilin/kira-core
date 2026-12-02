use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
};

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn authenticated_websocket_acknowledges_persisted_events() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[server]\nlisten = '127.0.0.1:0'\n[storage]\npath = 'state.sqlite3'\n[logging]\ndirectory = 'logs'\n").unwrap();
    let command = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_chatd"));
        cmd.arg("--config").arg(&path);
        cmd
    };
    let issued = command()
        .args(["clients", "issue", "test"])
        .output()
        .unwrap();
    assert!(issued.status.success(), "{:?}", issued);
    let token = String::from_utf8(issued.stdout).unwrap();
    assert!(!token.trim().is_empty());
    let mut server = Server(
        command()
            .arg("serve")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let addr = line.trim().strip_prefix("listening=").unwrap();
    use tungstenite::{Message, client::IntoClientRequest};
    let url = format!("ws://{addr}/v1/connect");
    assert!(tungstenite::connect(&url).is_err());
    let mut request = url.into_client_request().unwrap();
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {}", token.trim()).parse().unwrap(),
    );
    let (mut socket, _) = tungstenite::connect(request).unwrap();
    socket
        .send(Message::Text(
            r#"{"type":"hello","version":1,"accounts":["a"]}"#.into(),
        ))
        .unwrap();
    let hello = socket.read().unwrap().into_text().unwrap();
    assert!(hello.contains("hello_ack"), "{hello}");
    let event = r#"{"type":"event","account":"a","conversation":"room","external_event_id":"1","kind":"message","actor":"test","content":{}}"#;
    socket.send(Message::Text(event.into())).unwrap();
    let first = socket.read().unwrap();
    assert!(first.to_text().unwrap().contains("receipt"));
    socket.send(Message::Text(event.into())).unwrap();
    assert_eq!(first, socket.read().unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn explicit_model_tool_call_sends_action_to_origin() {
    use axum::{Json, Router, routing::post};
    use serde_json::{Value, json};
    use tungstenite::{Message, client::IntoClientRequest};

    async fn complete(Json(request): Json<Value>) -> Json<Value> {
        assert_eq!(request["tools"][0]["function"]["name"], "message_send");
        Json(json!({
            "id":"turn-1", "object":"chat.completion", "created":1, "model":"mock-model",
            "choices":[{"index":0,"finish_reason":"tool_calls","message":{
                "role":"assistant",
                "tool_calls":[{"id":"call-1","type":"function","function":{
                    "name":"message_send","arguments":"{\"text\":\"confirmed\"}"
                }}]
            }}],
            "usage":{"prompt_tokens":12,"completion_tokens":5,"total_tokens":17}
        }))
    }

    let provider = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider_addr = provider.local_addr().unwrap();
    let provider_server = tokio::spawn(async move {
        axum::serve(
            provider,
            Router::new().route("/v1/chat/completions", post(complete)),
        )
        .await
        .unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, format!(
        "[server]\nlisten='127.0.0.1:0'\n[storage]\npath='state.sqlite3'\n[logging]\ndirectory='logs'\n[model]\nname='mock-model'\nbase_url='http://{provider_addr}/v1'\n"
    )).unwrap();
    let command = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_chatd"));
        command
            .arg("--config")
            .arg(&path)
            .env("OPENAI_API_KEY", "fake-key");
        command
    };
    let issued = command()
        .args(["clients", "issue", "origin"])
        .output()
        .unwrap();
    assert!(issued.status.success());
    let token = String::from_utf8(issued.stdout).unwrap();
    let mut server = Server(
        command()
            .arg("serve")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let addr = line.trim().strip_prefix("listening=").unwrap();
    let mut request = format!("ws://{addr}/v1/connect")
        .into_client_request()
        .unwrap();
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {}", token.trim()).parse().unwrap(),
    );
    let (mut socket, _) = tungstenite::connect(request).unwrap();
    if let tungstenite::stream::MaybeTlsStream::Plain(stream) = socket.get_mut() {
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
    }
    socket
        .send(Message::Text(
            r#"{"type":"hello","version":1,"accounts":["a"],"tools":["message.send"]}"#.into(),
        ))
        .unwrap();
    assert!(
        socket
            .read()
            .unwrap()
            .to_text()
            .unwrap()
            .contains("hello_ack")
    );
    socket.send(Message::Text(r#"{"type":"event","account":"a","conversation":"room","external_event_id":"1","kind":"message","actor":"test","hint":"wake","content":{}}"#.into())).unwrap();
    assert!(
        socket
            .read()
            .unwrap()
            .to_text()
            .unwrap()
            .contains("receipt")
    );
    let action: Value = serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(action["type"], "action");
    assert_eq!(action["tool"], "message.send");
    assert_eq!(action["conversation"], "room");
    assert_eq!(action["arguments"]["text"], "confirmed");
    socket
        .send(Message::Text(
            json!({"type":"result","action_id": action["action_id"], "ok":true})
                .to_string()
                .into(),
        ))
        .unwrap();
    provider_server.abort();
}
