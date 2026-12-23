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
fn authenticated_websocket_preserves_receipts_across_session_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[server]\nlisten = '127.0.0.1:0'\n[workspace]\ndirectory = 'workspace'\n[storage]\npath = 'state.sqlite3'\n[logging]\ndirectory = 'logs'\n").unwrap();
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
    let connect = |actor_scope: Option<&str>| {
        let mut request = url.as_str().into_client_request().unwrap();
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
        let mut frame = serde_json::json!({"type":"hello","version":1,"accounts":["a"]});
        if let Some(scope) = actor_scope {
            frame["actor_scope"] = serde_json::json!(scope);
        }
        socket
            .send(Message::Text(frame.to_string().into()))
            .unwrap();
        let hello = socket.read().unwrap().into_text().unwrap();
        let hello: serde_json::Value = serde_json::from_str(&hello).unwrap();
        assert_eq!(hello["type"], "hello_ack");
        assert_eq!(hello["actor_scope"], actor_scope.unwrap_or("conversation"));
        socket
    };
    let mut socket = connect(Some("account"));
    let event = r#"{"type":"event","account":"a","conversation":"room","external_event_id":"1","kind":"message","actor":"test","content":{}}"#;
    let bad = r#"{"type":"event","account":"a","conversation":"room","external_event_id":"bad","kind":"message","content":{}}"#;
    socket.send(Message::Text(bad.into())).unwrap();
    let failure = socket.read().unwrap().into_text().unwrap();
    assert!(failure.contains("invalid_event") && failure.contains("bad"));
    socket
        .send(Message::Text(
            r#"{"type":"hello","version":1,"accounts":["a"]}"#.into(),
        ))
        .unwrap();
    let dup_hello = socket.read().unwrap().into_text().unwrap();
    assert!(dup_hello.contains("unsupported_frame"), "{dup_hello}");
    socket
        .send(Message::Text(
            r#"{"type":"authz.changed","account":"a","revision":"r2"}"#.into(),
        ))
        .unwrap();
    let disabled_auth = socket.read().unwrap().into_text().unwrap();
    assert!(disabled_auth.contains("capability_disabled"), "{disabled_auth}");
    socket.send(Message::Text(event.into())).unwrap();
    let first = socket.read().unwrap();
    assert!(first.to_text().unwrap().contains("receipt"));
    socket.send(Message::Text(event.into())).unwrap();
    assert_eq!(first, socket.read().unwrap());
    let mut replacement = connect(None);
    match socket.read() {
        Ok(Message::Close(_))
        | Err(
            tungstenite::Error::ConnectionClosed
            | tungstenite::Error::Protocol(
                tungstenite::error::ProtocolError::ResetWithoutClosingHandshake,
            ),
        ) => {}
        Err(tungstenite::Error::Io(error)) => assert!(matches!(
            error.kind(),
            std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::UnexpectedEof
        )),
        other => panic!("expected the replaced session to close, got {other:?}"),
    }
    replacement.send(Message::Text(event.into())).unwrap();
    assert_eq!(first, replacement.read().unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_completion_dispatches_three_sends() {
    exercise_three_sends(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn role_adapter_rechecks_permissions_before_each_send() {
    exercise_three_sends(true).await;
}

async fn exercise_three_sends(managed: bool) {
    use axum::{Json, Router, routing::post};
    use serde_json::{Value, json};
    use tungstenite::{Message, client::IntoClientRequest};

    async fn complete(Json(request): Json<Value>) -> Json<Value> {
        assert!(
            request["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["function"]["name"] == "message_send")
        );
        let messages = request["messages"].to_string();
        assert!(messages.contains("专用测试人格"));
        assert!(messages.contains("platform_guidance"));
        assert!(messages.contains("adapter direct marker"));
        assert!(!messages.contains("adapter group marker"));
        for message in request["messages"].as_array().unwrap() {
            if message["role"] == "system" || message["role"] == "developer" {
                assert!(!message.to_string().contains("adapter direct marker"));
            }
        }
        if messages.contains("which was second") {
            for part in 1..=3 {
                assert!(messages.contains(&format!("part-{part}")));
            }
            return Json(json!({
                "id":"follow-up", "object":"chat.completion","created":1,"model":"mock-model",
                "choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant",
                    "tool_calls":[{"id":"follow-up","type":"function","function":{"name":"message_send","arguments":json!({"text":"part-2 was second"}).to_string()}}]}}]
            }));
        }
        Json(json!({
            "id":"turn-1", "object":"chat.completion", "created":1, "model":"mock-model",
            "choices":[{"index":0,"finish_reason":"tool_calls","message":{
                "role":"assistant",
                "tool_calls": (1..=3).map(|part| json!({"id":format!("call-{part}"),"type":"function","function":{
                    "name":"message_send","arguments":json!({"text":format!("part-{part}")}).to_string()
                }})).collect::<Vec<_>>()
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
        "[server]\nlisten='127.0.0.1:0'\n[workspace]\ndirectory = 'workspace'\n[storage]\npath='state.sqlite3'\n[logging]\ndirectory='logs'\n[model]\nname='mock-model'\nbase_url='http://{provider_addr}/v1'\n[persona]\nsystem_prompt='专用测试人格'\n"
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
    let mut hello = json!({"type":"hello","version":1,"accounts":["a"],"tools":["message.send"],
        "conversation_guidance":{"direct":"adapter direct marker","group":"adapter group marker"}});
    if managed {
        hello["processing"] = json!(true);
        hello["turn_status"] = json!(true);
        hello["authorization"] =
            json!({"version":1,"revision":"r1","standard":{"message.send":"user"}});
    }
    socket
        .send(Message::Text(hello.to_string().into()))
        .unwrap();
    assert!(
        socket
            .read()
            .unwrap()
            .to_text()
            .unwrap()
            .contains("hello_ack")
    );
    let mut event = json!({"type":"event","account":"a","conversation":"room","external_event_id":"1",
        "kind":"message","actor":"test","hint":"wake","delivery":"conversational","conversation_kind":"direct","content":{}});
    if managed {
        event["authz"] = json!({"role":"user","revision":"r1"});
    }
    socket
        .send(Message::Text(event.to_string().into()))
        .unwrap();
    assert!(
        socket
            .read()
            .unwrap()
            .to_text()
            .unwrap()
            .contains("receipt")
    );
    let mut ids = std::collections::HashSet::new();
    if managed {
        for active in [true, false] {
            let signal: Value =
                serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(signal["type"], "processing");
            assert_eq!(signal["active"], active);
            assert_eq!(signal["external_event_id"], "1");
        }
    }
    if managed {
        // Natural delivery paces the first action; the turn has already ended.
        let status: Value =
            serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(status["type"], "turn.status");
        assert_eq!(status["read_reason"], "wake");
        assert_eq!(status["delivery"], "conversational");
        assert_eq!(status["event_seqs"], json!([1]));
        assert_eq!(status["reply_count"], 3);
    }
    let mut last_ack = None;
    for part in 1..=3 {
        if managed {
            let check: Value =
                serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(check["type"], "authz.check");
            assert_eq!(check["check"]["operation"], "message.send");
            assert_eq!(check["check"]["actors"], json!(["test"]));
            let declined = part == 2;
            if declined {
                socket
                    .send(Message::Text(
                        json!({"type":"authz.changed","account":"a","revision":"r2"})
                            .to_string()
                            .into(),
                    ))
                    .unwrap();
            }
            socket.send(Message::Text(json!({
                "type":"authz.result","request_id":check["request_id"],"allowed":true,
                "role":if declined {"guest"} else {"user"},"revision":if declined {"r2"} else {"r1"}
            }).to_string().into())).unwrap();
            if declined {
                let tungstenite::stream::MaybeTlsStream::Plain(stream) = socket.get_mut() else {
                    panic!("local socket")
                };
                stream
                    .set_read_timeout(Some(std::time::Duration::from_millis(1500)))
                    .unwrap();
                assert!(matches!(socket.read(), Err(tungstenite::Error::Io(_))));
                provider_server.abort();
                return;
            }
        }
        let action: Value =
            serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
        if let Some(sent) = last_ack {
            assert!(
                std::time::Instant::now().duration_since(sent)
                    >= std::time::Duration::from_millis(800)
            );
        }
        assert_eq!(action["type"], "action");
        assert_eq!(action["tool"], "message.send");
        assert_eq!(action["conversation"], "room");
        assert_eq!(action["arguments"]["text"], format!("part-{part}"));
        assert!(ids.insert(action["action_id"].as_i64().unwrap()));
        last_ack = Some(std::time::Instant::now());
        socket
            .send(Message::Text(
                json!({"type":"result","action_id": action["action_id"], "ok":true})
                    .to_string()
                    .into(),
            ))
            .unwrap();
    }
    socket.send(Message::Text(r#"{"type":"event","account":"a","conversation":"room","external_event_id":"2","kind":"message","actor":"test","hint":"wake","delivery":"conversational","conversation_kind":"direct","content":{"text":"which was second"}}"#.into())).unwrap();
    assert!(
        socket
            .read()
            .unwrap()
            .to_text()
            .unwrap()
            .contains("receipt")
    );
    let answer: Value = serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(answer["arguments"]["text"], "part-2 was second");
    provider_server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discovers_platform_plugin_history_and_memory_tools_and_calls_them() {
    use axum::{Json, Router, extract::State, routing::post};
    use serde_json::{Value, json};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tungstenite::{Message, client::IntoClientRequest};

    async fn complete(
        State(step): State<Arc<AtomicUsize>>,
        Json(request): Json<Value>,
    ) -> Json<Value> {
        let call = |id: &str, name: &str, args: Value| json!({"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}});
        let messages = request["messages"].as_array().unwrap();
        let tools = request["tools"].as_array().unwrap();
        assert!(tools.len() <= 16);
        let calls = match step.fetch_add(1, Ordering::SeqCst) {
            0 => {
                assert!(
                    messages
                        .iter()
                        .any(|message| message.to_string().contains("target-platform"))
                );
                let prompt: Value = serde_json::from_str(
                    messages
                        .iter()
                        .find(|message| message["role"] == "user")
                        .unwrap()["content"]
                        .as_str()
                        .unwrap(),
                )
                .unwrap();
                assert_eq!(prompt["platform_activity"][0]["unread"], 1);
                assert!(!prompt.to_string().contains("private platform fixture"));
                assert!(
                    !tools
                        .iter()
                        .any(|tool| tool.to_string().contains("Read the poll"))
                );
                vec![
                    call(
                        "find-poll",
                        "platform_docs",
                        json!({"platform":"target-platform","category":"poll"}),
                    ),
                    call("find-local", "tools_find", json!({"category":"text"})),
                    call(
                        "find-recall",
                        "tools_find",
                        json!({"category":"历史","query":"查询本会话和跨平台聊天记录"}),
                    ),
                ]
            }
            1 => {
                let name = |description: &str| {
                    tools
                        .iter()
                        .find(|tool| {
                            tool["function"]["description"]
                                .as_str()
                                .unwrap()
                                .contains(description)
                        })
                        .unwrap()["function"]["name"]
                        .as_str()
                        .unwrap()
                };
                let docs = messages
                    .iter()
                    .find(|message| message["tool_call_id"] == "find-poll")
                    .unwrap();
                let docs: Value = serde_json::from_str(docs["content"].as_str().unwrap()).unwrap();
                assert_eq!(docs["data"]["id"], "poll.get");
                assert_eq!(docs["data"]["input_schema"]["required"], json!(["id"]));
                let recall = messages
                    .iter()
                    .find(|message| message["tool_call_id"] == "find-recall")
                    .unwrap();
                let recall: Value =
                    serde_json::from_str(recall["content"].as_str().unwrap()).unwrap();
                let discovered = recall["data"].as_array().unwrap();
                assert_eq!(
                    discovered
                        .iter()
                        .map(|tool| tool["tool"].as_str().unwrap())
                        .collect::<Vec<_>>(),
                    ["memory_search", "history_search"]
                );
                for tool in discovered {
                    let definition = tools
                        .iter()
                        .find(|item| item["function"]["name"] == tool["tool"])
                        .unwrap();
                    assert_eq!(tool["input_schema"], definition["function"]["parameters"]);
                }
                assert_eq!(
                    discovered[0]["input_schema"]["properties"]["kind"]["enum"],
                    json!(["history", "memory", "self_activity", "experience"])
                );
                assert_eq!(
                    discovered[1]["input_schema"]["properties"]["attachments_only"]["type"],
                    "boolean"
                );
                assert!(
                    !tools
                        .iter()
                        .any(|tool| tool.to_string().contains("Read the poll"))
                );
                vec![
                    call(
                        "lookup",
                        "platform_call",
                        json!({"operation":docs["data"]["operation"],"arguments":{"id":"p1"}}),
                    ),
                    call("size", name("Unicode"), json!({"text":"会话"})),
                    call(
                        "local-recall",
                        "history_search",
                        json!({"query":"other poll","limit":2}),
                    ),
                    call(
                        "global-recall",
                        "memory_search",
                        json!({"platform":"target-platform","kind":"history","query":"private platform fixture"}),
                    ),
                ]
            }
            2 => {
                let result = |id: &str| {
                    let message = messages
                        .iter()
                        .find(|message| message["tool_call_id"] == id)
                        .unwrap();
                    serde_json::from_str::<Value>(message["content"].as_str().unwrap()).unwrap()
                };
                assert_eq!(
                    result("lookup"),
                    json!({"status":"succeeded","data":{"winner":"Friday"}})
                );
                assert_eq!(
                    result("size"),
                    json!({"status":"succeeded","data":{"length":2}})
                );
                let local = result("local-recall");
                assert_eq!(local["status"], "succeeded");
                assert_eq!(
                    local["data"]["entries"][0]["text"],
                    "Check the other poll and the text length"
                );
                let global = result("global-recall");
                assert_eq!(global["status"], "succeeded");
                assert_eq!(
                    global["data"]["entries"][0]["text"],
                    "private platform fixture"
                );
                vec![call("say", "message_send", json!({"text":"Friday (2)"}))]
            }
            _ => panic!("unexpected extra model request"),
        };
        Json(json!({
            "id":"completion", "object":"chat.completion","created":1,"model":"mock-model",
            "choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","tool_calls":calls}}]
        }))
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route("/v1/chat/completions", post(complete))
        .with_state(count.clone());
    let provider = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, format!(
        "[server]\nlisten='127.0.0.1:0'\n[workspace]\ndirectory = 'workspace'\n[storage]\npath='state.sqlite3'\n[logging]\ndirectory='logs'\n[model]\nname='mock-model'\nbase_url='http://{address}/v1'\n[plugins.text]\nenabled=true\n[memory]\ncross_conversation_search=true\n"
    )).unwrap();
    let chatd = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_chatd"));
        command
            .arg("--config")
            .arg(&path)
            .env("OPENAI_API_KEY", "fake-key");
        command
    };
    let issue = |name: &str| {
        let output = chatd().args(["clients", "issue", name]).output().unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    };
    let origin = issue("origin");
    let target = issue("target-platform");
    let grant = chatd()
        .args([
            "clients",
            "grant",
            "origin",
            "a",
            "room",
            "target-platform",
            "b",
            "poll-room",
            "poll.get",
        ])
        .output()
        .unwrap();
    assert!(grant.status.success(), "{:?}", grant);
    let mut server = Server(chatd().arg("serve").stdout(Stdio::piped()).spawn().unwrap());
    let mut stdout = BufReader::new(server.0.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let url = format!(
        "ws://{}/v1/connect",
        line.trim().strip_prefix("listening=").unwrap()
    );
    let connect = |token: &str, hello: Value| {
        let mut request = url.clone().into_client_request().unwrap();
        request.headers_mut().insert(
            "authorization",
            format!("Bearer {}", token.trim()).parse().unwrap(),
        );
        let (mut socket, _) = tungstenite::connect(request).unwrap();
        if let tungstenite::stream::MaybeTlsStream::Plain(stream) = socket.get_mut() {
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(8)))
                .unwrap();
        }
        socket
            .send(Message::Text(hello.to_string().into()))
            .unwrap();
        assert!(
            socket
                .read()
                .unwrap()
                .to_text()
                .unwrap()
                .contains("hello_ack")
        );
        socket
    };
    let mut a = connect(
        &origin,
        json!({"type":"hello","version":1,"accounts":["a"],"tools":["message.send"]}),
    );
    let mut b = connect(
        &target,
        json!({"type":"hello","version":1,"accounts":["b"],
        "capabilities":[{
            "id":"poll.get","category":"poll","description":"Read the poll result","effect":"read",
            "input_schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]},
            "output_schema":{"type":"object","properties":{"winner":{"type":"string"}},"required":["winner"]}
        }]}),
    );
    b.send(Message::Text(json!({"type":"event","account":"b","conversation":"poll-room","external_event_id":"1",
        "kind":"message","actor":"participant","hint":"background","content":{"text":"private platform fixture"}}).to_string().into())).unwrap();
    assert!(b.read().unwrap().to_text().unwrap().contains("receipt"));
    a.send(Message::Text(json!({"type":"event","account":"a","conversation":"room","external_event_id":"1",
        "kind":"message","actor":"test","hint":"wake","content":{"text":"Check the other poll and the text length"}}).to_string().into())).unwrap();
    assert!(a.read().unwrap().to_text().unwrap().contains("receipt"));
    let lookup: Value = serde_json::from_str(b.read().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(lookup["tool"], "poll.get");
    assert_eq!(lookup["conversation"], "poll-room");
    assert_eq!(lookup["arguments"]["id"], "p1");
    a.send(Message::Text(
        json!({"type":"result","action_id":lookup["action_id"],"ok":true,
        "data":{"winner":"wrong client"}})
        .to_string()
        .into(),
    ))
    .unwrap();
    b.send(Message::Text(
        json!({"type":"result","action_id":lookup["action_id"],"ok":true,
        "data":{"winner":"Friday"}})
        .to_string()
        .into(),
    ))
    .unwrap();
    let send: Value = serde_json::from_str(a.read().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(send["tool"], "message.send");
    assert_eq!(send["arguments"]["text"], "Friday (2)");
    a.send(Message::Text(
        json!({"type":"result","action_id":send["action_id"],"ok":true})
            .to_string()
            .into(),
    ))
    .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 3);
    provider.abort();
}

#[cfg(unix)]
#[test]
fn google_acp_selects_a_model_and_dispatches_a_chat_reply() {
    use serde_json::{Value, json};
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;
    use tungstenite::{Message, client::IntoClientRequest};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let agy = dir.path().join("agy");
    std::fs::write(
        &path,
        "[server]\nlisten='127.0.0.1:0'\n[storage]\npath='state.db'\n[workspace]\ndirectory='workspace'\n\
         [logging]\ndirectory='logs'\n[model]\nprovider='google_acp'\nname='gemini-fixture'\nacp_thinking_level='vendor-high'\n",
    ).unwrap();
    std::fs::write(&agy, r#"#!/bin/sh
set -eu
[ "$*" = 'acp --agent kira-chat --sandbox --disable-telemetry' ]
grep -q 'put the actual reply in a message_send call' .agents/agents/kira-chat.md
expect() {
  IFS= read -r line
  for token in "$@"; do
    case "$line" in *"$token"*) ;; *) exit 1 ;; esac
  done
}
expect '"method":"initialize"'
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}'
expect '"method":"session/new"'
printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"chat","configOptions":[{"type":"select","category":"model","id":"model","currentValue":"default"}]}}'
expect '"method":"session/set_config_option"' '"value":"gemini-fixture"'
printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"configOptions":[{"type":"select","category":"model","id":"model","currentValue":"gemini-fixture"},{"type":"select","category":"thought_level","id":"vendor:depth","currentValue":"low","options":[{"group":"tiers","name":"Tiers","options":[{"value":"vendor-high","name":"High"}]}]}]}}'
expect '"method":"session/set_config_option"' '"sessionId":"chat"' '"configId":"vendor:depth"' '"value":"vendor-high"'
printf '%s\n' '{"jsonrpc":"2.0","id":4,"result":{"configOptions":[{"type":"select","id":"vendor:depth","currentValue":"vendor-high"}]}}'
expect '"method":"session/prompt"' 'available_kira_tools' 'message_send'
printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"chat","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"{\"text\":\"\",\"calls\":[{\"name\":\"message_send\",\"arguments\":{\"text\":\"ACP reply\"}}]}"}}}}'
printf '%s\n' '{"jsonrpc":"2.0","id":5,"result":{"stopReason":"end_turn"}}'
"#).unwrap();
    std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o700)).unwrap();
    let command = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_chatd"));
        command
            .arg("--config")
            .arg(&path)
            .env("KIRA_GOOGLE_ACP_BIN", &agy)
            .env("GEMINI_API_KEY", "test-key")
            .env_remove("KIRA_GOOGLE_ACP_HOME");
        command
    };
    let issued = command()
        .args(["clients", "issue", "test"])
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
    let tungstenite::stream::MaybeTlsStream::Plain(stream) = socket.get_mut() else {
        panic!("local plaintext websocket");
    };
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let send = |value: Value| Message::Text(value.to_string().into());
    socket
        .send(send(
            json!({"type":"hello","version":1,"accounts":["a"],"tools":["message.send"]}),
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
    socket.send(send(json!({
        "type":"event","account":"a","conversation":"room","external_event_id":"1","kind":"message",
        "actor":"test","hint":"wake","delivery":"conversational","conversation_kind":"group","content":{"text":"hello"}
    }))).unwrap();
    assert!(
        socket
            .read()
            .unwrap()
            .to_text()
            .unwrap()
            .contains("receipt")
    );
    let action: Value = serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(action["tool"], "message.send");
    assert_eq!(action["conversation"], "room");
    assert_eq!(action["arguments"]["text"], "ACP reply");
}
