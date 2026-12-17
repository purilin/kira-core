use axum::{Json, Router, extract::State, routing::post};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, ErrorKind},
    net::TcpStream,
    process::{Child, Command, Stdio},
    time::Duration,
};
use tokio::{sync::mpsc, task::JoinHandle};
use tungstenite::{Message, WebSocket, client::IntoClientRequest, stream::MaybeTlsStream};
use uuid::Uuid;

const RED_PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0,
    0, 0, 144, 119, 83, 222, 0, 0, 0, 12, 73, 68, 65, 84, 120, 156, 99, 248, 203, 161, 10, 0, 3,
    48, 1, 43, 72, 251, 142, 197, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];
const RED_DATA_URL: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4y6EKAAMwAStI+47FAAAAAElFTkSuQmCC";
const BLUE_PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0,
    0, 0, 144, 119, 83, 222, 0, 0, 0, 12, 73, 68, 65, 84, 120, 156, 99, 16, 180, 253, 13, 0, 1,
    172, 1, 74, 33, 160, 69, 160, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];
const BLUE_DATA_URL: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGMQtP0NAAGsAUohoEWgAAAAAElFTkSuQmCC";
const QUESTION: &str = "Which of these screenshots is different?";

type Adapter = WebSocket<MaybeTlsStream<TcpStream>>;

struct Chatd {
    socket: Adapter,
    requests: mpsc::UnboundedReceiver<Value>,
    child: Child,
    provider: JoinHandle<()>,
    _dir: tempfile::TempDir,
}

impl Drop for Chatd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.provider.abort();
    }
}

impl Chatd {
    async fn start(allow_images: bool, offer_fetch: bool) -> (Self, Value) {
        Self::start_with_mode(allow_images, offer_fetch, "inline").await
    }

    async fn start_with_mode(allow_images: bool, offer_fetch: bool, mode: &str) -> (Self, Value) {
        Self::start_with_media(allow_images, offer_fetch, false, mode, false).await
    }

    async fn start_with_media(
        allow_images: bool,
        offer_fetch: bool,
        attachments: bool,
        mode: &str,
        managed: bool,
    ) -> (Self, Value) {
        async fn completion(
            State(requests): State<mpsc::UnboundedSender<Value>>,
            Json(body): Json<Value>,
        ) -> Json<Value> {
            let messages = body["messages"].to_string();
            let should_open = messages.contains("what is in the earlier photo")
                && !messages.contains("opened_image");
            let wait = messages.contains("photo-without-reply")
                && !messages.contains("what is in the earlier photo");
            requests.send(body).unwrap();
            if messages.contains("test-save-photo") || messages.contains("test-save-document") {
                let (id, path) = if messages.contains("test-save-photo") {
                    ("img_1_0", "saved.png")
                } else {
                    ("att_1_0", "docs/original.bin")
                };
                let saved = messages.contains("size_bytes")
                    && messages.contains(path)
                    && messages.contains("succeeded");
                let (name, args) = if messages.contains("attachment_unavailable") {
                    ("message_send", json!({"text":"附件已失效。"}))
                } else if saved {
                    (
                        "message_send",
                        json!({"text":"已保存，也读到了后面的补充。"}),
                    )
                } else {
                    ("attachment_save", json!({"id":id,"path":path}))
                };
                if messages.contains("coissued") {
                    if saved {
                        return Json(
                            json!({"id":"finish-save","object":"chat.completion","created":1,"model":"mock-model",
                            "choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"原件已存好。"}}]}),
                        );
                    }
                    return Json(
                        json!({"id":"coissued","object":"chat.completion","created":1,"model":"mock-model",
                        "choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","tool_calls":[
                            {"id":"premature","type":"function","function":{"name":"message_send","arguments":"{\"text\":\"premature\"}"}},
                            {"id":"save","type":"function","function":{"name":name,"arguments":args.to_string()}}
                        ]}}]}),
                    );
                }
                return Json(
                    json!({"id":"save","object":"chat.completion","created":1,"model":"mock-model",
                    "choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant",
                    "tool_calls":[{"id":"call-save","type":"function","function":{"name":name,"arguments":args.to_string()}}]}}]}),
                );
            }
            if messages.contains("我到家了") {
                return Json(json!({
                    "id":"text-answer","object":"chat.completion","created":1,"model":"mock-model",
                    "choices":[{"index":0,"finish_reason":"stop","message":{
                        "role":"assistant","content":"到家就好。"
                    }}]
                }));
            }
            if should_open || wait {
                let mut message = json!({"role":"assistant","content":""});
                if should_open {
                    message["tool_calls"] = json!([{"id":"open-image","type":"function",
                        "function":{"name":"image_open","arguments":json!({"id":"img_1_0"}).to_string()}}]);
                }
                return Json(
                    json!({"id":"on-demand","object":"chat.completion","created":1,"model":"mock-model",
                    "choices":[{"index":0,"finish_reason":if should_open {"tool_calls"} else {"stop"},"message":message}]}),
                );
            }
            if messages.contains("history-plain") && !messages.contains("role\":\"tool") {
                return Json(json!({
                    "id":"search-history","object":"chat.completion","created":1,"model":"mock-model",
                    "choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant",
                        "tool_calls":[{"id":"history","type":"function","function":{"name":"history_search",
                            "arguments":"{}"}}]}}]
                }));
            }
            if messages.contains("follow-up-plain") || messages.contains("history-plain") {
                return Json(json!({
                    "id":"plain-answer","object":"chat.completion","created":1,"model":"mock-model",
                    "choices":[{"index":0,"finish_reason":"stop","message":{
                        "role":"assistant","content":"The photo is red."
                    }}]
                }));
            }
            Json(json!({
                "id":"first-completion","object":"chat.completion","created":1,"model":"mock-model",
                "choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant",
                    "tool_calls":[{"id":"send","type":"function","function":{"name":"message_send",
                        "arguments":"{\"text\":\"Received the request\"}"}}]}}]
            }))
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider_addr = listener.local_addr().unwrap();
        let (capture, requests) = mpsc::unbounded_channel();
        let app = Router::new()
            .route("/v1/chat/completions", post(completion))
            .with_state(capture);
        let provider = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chatd.toml");
        let modalities = if allow_images {
            "input_modalities = [\"text\", \"image\"]"
        } else {
            ""
        };
        std::fs::write(&path, format!(
            "[server]\nlisten='127.0.0.1:0'\n[workspace]\ndirectory = 'workspace'\n[storage]\npath='media.sqlite3'\n[logging]\ndirectory='logs'\n[attention]\nbackground_check_interval_secs=1\n[model]\nname='mock-model'\nbase_url='http://{provider_addr}/v1'\nimage_read_mode='{mode}'\n{modalities}\n"
        ))
        .unwrap();
        let command = || {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_chatd"));
            cmd.arg("--config")
                .arg(&path)
                .env("OPENAI_API_KEY", "fake-key");
            cmd
        };
        let issued = command()
            .args(["clients", "issue", "image-adapter"])
            .output()
            .unwrap();
        assert!(
            issued.status.success(),
            "{}",
            String::from_utf8_lossy(&issued.stderr)
        );
        let token = String::from_utf8(issued.stdout).unwrap();
        let mut child = command()
            .arg("serve")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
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
        set_read_timeout(&mut socket, Duration::from_secs(6));
        let mut hello =
            json!({"type":"hello","version":1,"accounts":["bot"],"tools":["message.send"]});
        if offer_fetch {
            hello["media"] = json!({"fetch":true});
        }
        if attachments {
            hello["media"] = json!({"fetch":offer_fetch, "attachments":true});
        }
        if managed {
            hello["authorization"] = json!({"version":1,"revision":"r1","standard":{"message.send":"user","media.fetch":"user"}});
        }
        send_json(&mut socket, hello);
        let hello_ack = read_json(&mut socket);
        assert_eq!(hello_ack["type"], "hello_ack");
        (
            Self {
                socket,
                requests,
                child,
                provider,
                _dir: dir,
            },
            hello_ack,
        )
    }

    fn publish(&mut self, event: Value) {
        send_json(&mut self.socket, event);
        let ack = read_json(&mut self.socket);
        assert_eq!(ack["type"], "receipt", "unexpected event response: {ack}");
    }

    fn media_requests(&mut self, count: usize) -> Vec<Value> {
        (0..count)
            .map(|_| {
                let request = read_json(&mut self.socket);
                assert_eq!(request["type"], "media.request");
                assert_eq!(request["account"], "bot");
                assert_eq!(request["max_bytes"], 8 * 1024 * 1024);
                request
            })
            .collect()
    }

    fn finish_action(&mut self) -> Value {
        let action = read_json(&mut self.socket);
        assert_eq!(action["type"], "action");
        assert_eq!(action["tool"], "message.send");
        assert_eq!(action["arguments"]["text"], "Received the request");
        send_json(
            &mut self.socket,
            json!({"type":"result","action_id": action["action_id"],"ok":true}),
        );
        self.requests
            .try_recv()
            .expect("provider should have received the completion")
    }
}

fn send_json(socket: &mut Adapter, frame: Value) {
    socket
        .send(Message::Text(frame.to_string().into()))
        .unwrap();
}

fn read_json(socket: &mut Adapter) -> Value {
    let frame = socket.read().unwrap();
    serde_json::from_str(frame.to_text().unwrap()).unwrap()
}

fn set_read_timeout(socket: &mut Adapter, timeout: Duration) {
    let MaybeTlsStream::Plain(stream) = socket.get_mut() else {
        panic!("test requires a local plain WebSocket");
    };
    stream.set_read_timeout(Some(timeout)).unwrap();
}

fn image_part(reference: &str) -> Value {
    json!({"type":"image","mime":"image/png","media_ref":reference})
}

fn message(id: &str, conversation: &str, hint: &str, parts: Vec<Value>) -> Value {
    json!({"type":"event","account":"bot","conversation":conversation,"external_event_id":id,
        "kind":"message","actor":"alice","hint":hint,"delivery":"immediate",
        "content":{"text":QUESTION,"parts":parts}
    })
}

fn send_image(socket: &mut Adapter, request: &Value, image: &[u8]) {
    send_media(socket, request, "image/png", image)
}

fn send_media(socket: &mut Adapter, request: &Value, mime: &str, image: &[u8]) {
    let request_id = request["request_id"].as_str().unwrap();
    let id = Uuid::parse_str(request_id).unwrap();
    send_json(
        socket,
        json!({"type":"media.begin","request_id":request_id,
        "mime":mime,"size_bytes":image.len()}),
    );
    for (index, bytes) in image.chunks(30).enumerate() {
        let mut frame = id.as_bytes().to_vec();
        frame.extend_from_slice(&(index as u32).to_be_bytes());
        frame.extend_from_slice(bytes);
        socket.send(Message::Binary(frame.into())).unwrap();
    }
    send_json(socket, json!({"type":"media.end","request_id":request_id}));
}

fn user_parts(request: &Value) -> &[Value] {
    let input = request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "user")
        .unwrap();
    input["content"]
        .as_array()
        .expect("model should receive ordered native content parts")
}

fn image_urls(parts: &[Value]) -> Vec<&str> {
    parts
        .iter()
        .filter(|part| part["type"] == "image_url")
        .map(|part| part["image_url"]["url"].as_str().unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interaction_batches_with_chat_and_projects_descriptions_and_native_webp() {
    use base64::{Engine, engine::general_purpose::STANDARD};

    let (mut host, _) = Chatd::start(true, true).await;
    host.publish(json!({
        "type":"event","account":"bot","conversation":"room","external_event_id":"gesture",
        "kind":"interaction","actor":"alice","hint":"interactive",
        "delivery":"conversational","conversation_kind":"direct",
        "content":{"type":"button","label":"展示图片","summary":"按下了按钮","private_data":"unexpected-raw-field",
            "parts":[
                {"type":"sticker","label":"挥手","summary":"小猫挥爪","native_payload":"unexpected-raw-part"},
                {"type":"image","mime":"image/webp","media_ref":"adapter-webp"}
            ]
        }
    }));
    let mut chat = message("chat", "room", "background", vec![]);
    chat["conversation_kind"] = json!("direct");
    chat["delivery"] = json!("conversational");
    chat["content"]["text"] = json!("我到家了");
    host.publish(chat);
    let mut encoded = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 2)
        .write_to(&mut encoded, image::ImageFormat::WebP)
        .unwrap();
    let webp = encoded.into_inner();
    let request = host.media_requests(1).remove(0);
    assert_eq!(request["mime"], "image/webp");
    send_media(&mut host.socket, &request, "image/webp", &webp);

    let action = read_json(&mut host.socket);
    assert_eq!(action["type"], "action");
    assert_eq!(action["arguments"]["text"], "到家就好。");
    let request = host.requests.try_recv().unwrap();
    let parts = user_parts(&request);
    assert_eq!(
        image_urls(parts),
        [format!("data:image/webp;base64,{}", STANDARD.encode(&webp))]
    );
    let prompt = parts
        .iter()
        .map(|part| part["text"].as_str().unwrap_or_default())
        .collect::<String>();
    for expected in [
        "我到家了",
        "interaction",
        "button",
        "按下了按钮",
        "sticker",
        "小猫挥爪",
    ] {
        assert!(prompt.contains(expected), "missing {expected}");
    }
    assert!(!prompt.contains("unexpected-raw-"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sampling_and_write_timeout_reload_for_subsequent_requests() {
    let (mut host, _) = Chatd::start(false, false).await;
    host.publish(message("before", "room", "wake", vec![]));
    let initial = host.finish_action();
    let path = host._dir.path().join("chatd.toml");
    let updated = std::fs::read_to_string(&path)
        .unwrap()
        .replace("[server]", "[server]\nwrite_action_timeout_secs = 1");
    std::fs::write(&path, format!(
        "{updated}\ntemperature = 0.8\ntop_p = 0.9\npresence_penalty = 0.4\nfrequency_penalty = -0.1\n"
    )).unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let reloaded = std::fs::read_dir(host._dir.path().join("logs"))
                .unwrap()
                .flatten()
                .any(|file| {
                    std::fs::read_to_string(file.path())
                        .is_ok_and(|log| log.contains("config.reloaded"))
                });
            if reloaded {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    host.publish(message("after", "room", "wake", vec![]));
    let action = read_json(&mut host.socket);
    assert_eq!(action["type"], "action");
    let updated = host.requests.try_recv().unwrap();
    for (name, expected) in [
        ("temperature", 0.8),
        ("top_p", 0.9),
        ("presence_penalty", 0.4),
        ("frequency_penalty", -0.1),
    ] {
        assert!(
            initial.get(name).is_none(),
            "{name} should be omitted by default"
        );
        assert_eq!(updated[name], json!(expected), "{name}");
    }

    // Deliberately omit the platform receipt and observe the new deadline in durable state.
    let db = chat_core::inbox::Inbox::open(&host._dir.path().join("media.sqlite3"))
        .await
        .unwrap();
    let id = action["action_id"].as_i64().unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if db
                .admin_action(id)
                .await
                .unwrap()
                .is_some_and(|action| action["status"] == "unknown")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the next write should use the reloaded one-second timeout");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gateway_negotiates_media_with_opted_in_adapters() {
    let (_host, ack) = Chatd::start(false, true).await;
    assert_eq!(
        ack["media"],
        json!({"version":1,"max_chunk_bytes":262144,"max_image_bytes":8388608})
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_legacy_adapter_can_use_an_image_enabled_host() {
    let (mut host, ack) = Chatd::start(true, false).await;
    assert!(ack.get("media").is_none());
    let mut text_only = message("legacy", "direct", "wake", Vec::new());
    text_only["content"] = json!({"text": QUESTION});
    host.publish(text_only);
    let request = host.finish_action();
    assert!(request.to_string().contains(QUESTION));
    assert!(!request.to_string().contains("image_url"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sends_native_images_in_part_order_even_when_downloads_finish_in_reverse() {
    let (mut host, ack) = Chatd::start(true, true).await;
    assert_eq!(ack["media"]["version"], 1);
    host.publish(message(
        "active",
        "direct",
        "wake",
        vec![
            image_part("fixture-one"),
            json!({"type":"text","text":QUESTION}),
            image_part("fixture-two"),
        ],
    ));
    let mut requests = host.media_requests(2);
    requests.sort_by_key(|request| request["part_index"].as_u64().unwrap());
    assert_eq!(requests[0]["media_ref"], "fixture-one");
    assert_eq!(requests[1]["media_ref"], "fixture-two");
    assert_eq!(requests[0]["external_event_id"], "active");
    send_image(&mut host.socket, &requests[1], BLUE_PNG);
    send_image(&mut host.socket, &requests[0], RED_PNG);

    let provider_request = host.finish_action();
    let parts = user_parts(&provider_request);
    assert_eq!(image_urls(parts), [RED_DATA_URL, BLUE_DATA_URL]);
    let question_index = parts
        .iter()
        .position(|part| {
            part["text"]
                .as_str()
                .is_some_and(|text| text.contains(QUESTION))
        })
        .unwrap();
    assert!(
        parts[..question_index]
            .iter()
            .any(|part| part["image_url"]["url"] == RED_DATA_URL)
    );
    assert!(
        parts[question_index + 1..]
            .iter()
            .any(|part| part["image_url"]["url"] == BLUE_DATA_URL)
    );
    let payload = provider_request.to_string();
    assert_eq!(payload.matches(QUESTION).count(), 1);
    assert!(payload.contains("alice"));
    assert!(payload.contains("active"));
    assert!(!payload.contains("fixture-one"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_image_does_not_block_another_image_or_the_reply() {
    let (mut host, _) = Chatd::start(true, true).await;
    host.publish(message(
        "partial",
        "direct",
        "wake",
        vec![
            image_part("expired"),
            json!({"type":"text","text":QUESTION}),
            image_part("available"),
        ],
    ));
    for request in host.media_requests(2) {
        if request["media_ref"] == "expired" {
            send_json(
                &mut host.socket,
                json!({"type":"media.error","request_id":request["request_id"],"code":"expired"}),
            );
        } else {
            send_image(&mut host.socket, &request, BLUE_PNG);
        }
    }
    let provider_request = host.finish_action();
    let parts = user_parts(&provider_request);
    assert_eq!(image_urls(parts), [BLUE_DATA_URL]);
    assert!(parts.iter().any(|part| {
        part["text"]
            .as_str()
            .is_some_and(|text| text.contains("expired"))
    }));
    assert_eq!(provider_request.to_string().matches(QUESTION).count(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn explicit_references_fetch_images_only_within_the_origin_conversation() {
    let (mut host, _) = Chatd::start(true, true).await;
    let mut original = message(
        "photo",
        "original-room",
        "background",
        vec![image_part("photo-ref")],
    );
    original["content"].as_object_mut().unwrap().remove("text");
    host.publish(original);

    let reference = |id, room| {
        let mut event = message(
            id,
            room,
            "wake",
            vec![json!({"type":"text","text":QUESTION})],
        );
        event["relates_to"] = json!("photo");
        event
    };
    host.publish(reference("other-room-reference", "other-room"));
    let outside_room = host.finish_action().to_string();
    assert!(outside_room.contains(QUESTION));
    assert!(!outside_room.contains("original-room"));
    assert!(!outside_room.contains("image_url"));

    host.publish(reference("same-room-reference", "original-room"));
    let requests = host.media_requests(1);
    assert_eq!(requests[0]["external_event_id"], "photo");
    assert_eq!(requests[0]["conversation"], "original-room");
    send_image(&mut host.socket, &requests[0], RED_PNG);
    assert_eq!(
        image_urls(user_parts(&host.finish_action())),
        [RED_DATA_URL]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retracted_reference_is_removed_before_calling_the_model() {
    let (mut host, _) = Chatd::start(true, true).await;
    let mut original = message(
        "original",
        "room",
        "background",
        vec![image_part("to-retract")],
    );
    original["content"].as_object_mut().unwrap().remove("text");
    host.publish(original);

    let mut reply = message(
        "reply",
        "room",
        "wake",
        vec![json!({"type":"text","text":QUESTION})],
    );
    reply["relates_to"] = json!("original");
    host.publish(reply);
    let requests = host.media_requests(1);
    assert_eq!(requests[0]["external_event_id"], "original");

    host.publish(json!({"type":"event","account":"bot","conversation":"room",
        "external_event_id":"retract","kind":"message.retract","actor":"alice",
        "hint":"background","delivery":"immediate","relates_to":"original","content":{}}));
    send_image(&mut host.socket, &requests[0], RED_PNG);

    let request = host.finish_action().to_string();
    assert!(!request.contains("image_url"));
    assert!(request.contains(QUESTION));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_images_do_not_fetch_or_invoke_the_model() {
    let (mut host, _) = Chatd::start(true, true).await;
    for n in 0..100 {
        host.publish(message(
            &n.to_string(),
            "background",
            "background",
            vec![image_part("unused")],
        ));
    }
    set_read_timeout(&mut host.socket, Duration::from_millis(1350));
    assert!(matches!(
        host.socket.read(), Err(tungstenite::Error::Io(error))
        if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)
    ));
    assert!(matches!(
        host.requests.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn logs_active_image_configuration_and_reloads_it_in_place() {
    let (mut host, ack) = Chatd::start(false, true).await;
    assert_eq!(ack["media"]["version"], 1);
    let path = host._dir.path().join("chatd.toml");
    host.publish(message(
        "disabled",
        "direct",
        "wake",
        vec![image_part("first")],
    ));
    let text_request = host.finish_action().to_string();
    assert!(text_request.contains("[image: unsupported]"));
    assert!(!text_request.contains("image_url"));

    let logs = host._dir.path().join("logs");
    let find_log = |event: &'static str| {
        let logs = logs.clone();
        async move {
            tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    for file in std::fs::read_dir(&logs).unwrap() {
                        let contents = std::fs::read_to_string(file.unwrap().path()).unwrap();
                        for row in contents
                            .lines()
                            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                        {
                            if row["fields"]["event"] == event {
                                return row["fields"].clone();
                            }
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("missing log event {event}"))
        }
    };
    let started = find_log("host.started").await;
    assert_eq!(started["config_path"], path.to_str().unwrap());
    assert_eq!(started["model_images"], false);
    let skipped = find_log("media.skipped").await;
    assert_eq!(skipped["reason"], "model_images_disabled");
    assert!(!skipped.to_string().contains("first"));

    let source = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        format!("{source}\ninput_modalities = ['text', 'image']\n"),
    )
    .unwrap();
    let reloaded = find_log("config.reloaded").await;
    assert_eq!(reloaded["config_path"], path.to_str().unwrap());
    assert_eq!(reloaded["model_images"], true);
    host.publish(message(
        "enabled",
        "direct",
        "wake",
        vec![image_part("second")],
    ));
    let fetch = host.media_requests(1);
    send_image(&mut host.socket, &fetch[0], RED_PNG);
    assert_eq!(
        image_urls(user_parts(&host.finish_action())),
        [RED_DATA_URL]
    );
    let requested = find_log("media.requested").await;
    assert_eq!(requested["request_id"], fetch[0]["request_id"]);
    assert!(!requested.to_string().contains("second"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_image_is_only_sent_after_the_model_opens_it() {
    let (mut host, _) = Chatd::start_with_mode(true, true, "on_demand").await;
    host.publish(message(
        "photo-without-reply",
        "room",
        "wake",
        vec![image_part("original")],
    ));
    let first = tokio::time::timeout(Duration::from_secs(4), host.requests.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(!first.to_string().contains("image_url"));
    host.publish(message(
        "follow-up",
        "room",
        "wake",
        vec![json!({"type":"text","text":"what is in the earlier photo"})],
    ));
    let fetch = host.media_requests(1);
    assert_eq!(fetch[0]["external_event_id"], "photo-without-reply");
    let second = host.requests.try_recv().unwrap();
    assert!(!second.to_string().contains("image_url"));
    assert!(second.to_string().contains("img_1_0"));
    send_image(&mut host.socket, &fetch[0], RED_PNG);
    let next = host.finish_action();
    assert_eq!(image_urls(user_parts(&next)), [RED_DATA_URL]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attachment_fixture_reaches_model_as_text_without_a_media_request() {
    let (mut host, _) = Chatd::start(true, true).await;
    let fixture = include_str!("../../../examples/adapter/fixtures/attachment-text-v1.jsonl");
    let mut event: Value = serde_json::from_str(fixture.lines().next().unwrap()).unwrap();
    event["hint"] = json!("wake");
    host.publish(event);

    // The next WS frame must be an action. A media.request would fail finish_action.
    let request = host.finish_action();
    let text = request.to_string();
    assert!(!text.contains("image_url"));
    assert!(text.contains("[语音转写 adapter_asr] 会议延到十点"));
    assert!(text.contains("[附件摘录 adapter · agenda.txt] 讨论投票结果"));
    assert!(!text.contains("opaque-audio"));
    assert!(!text.contains("opaque-file"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn explicit_private_image_question_delivers_plain_final_answer() {
    let (mut host, _) = Chatd::start_with_mode(true, true, "on_demand").await;
    host.publish(message(
        "photo-without-reply",
        "room",
        "wake",
        vec![image_part("original")],
    ));
    host.requests.recv().await.unwrap();
    let mut question = message(
        "follow-up-plain",
        "room",
        "wake",
        vec![json!({"type":"text","text":"what is in the earlier photo?"})],
    );
    question["conversation_kind"] = json!("direct");
    host.publish(question);
    let fetch = host.media_requests(1);
    assert_eq!(fetch[0]["external_event_id"], "photo-without-reply");
    host.requests.recv().await.unwrap();
    send_image(&mut host.socket, &fetch[0], RED_PNG);
    let next = tokio::time::timeout(Duration::from_secs(4), host.requests.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(image_urls(user_parts(&next)), [RED_DATA_URL]);
    let sent = read_json(&mut host.socket);
    assert_eq!(sent["tool"], "message.send");
    assert_eq!(sent["conversation"], "room");
    assert_eq!(sent["arguments"]["text"], "The photo is red.");
    send_json(
        &mut host.socket,
        json!({"type":"result","action_id":sent["action_id"],"ok":true}),
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn explicit_private_history_question_delivers_plain_final_answer() {
    let (mut host, _) = Chatd::start(false, false).await;
    let mut question = message(
        "history-plain",
        "room",
        "wake",
        vec![json!({"type":"text","text":"Please search our history?"})],
    );
    question["conversation_kind"] = json!("direct");
    host.publish(question);
    let sent = read_json(&mut host.socket);
    assert_eq!(sent["tool"], "message.send");
    assert_eq!(sent["arguments"]["text"], "The photo is red.");
    send_json(
        &mut host.socket,
        json!({"type":"result","action_id":sent["action_id"],"ok":true}),
    );
    let first = host.requests.try_recv().unwrap();
    assert!(first["tools"].to_string().contains("history_search"));
    let second = host.requests.try_recv().unwrap();
    assert!(second["messages"].to_string().contains("succeeded"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ordinary_private_chat_delivers_first_step_text_without_another_model_call() {
    let (mut host, _) = Chatd::start(false, false).await;
    host.publish(
        json!({"type":"event","account":"bot","conversation":"alice-dm",
        "external_event_id":"home","kind":"message","conversation_kind":"direct",
        "actor":"alice","delivery":"immediate","content":{"text":"我到家了"}}),
    );
    let sent = read_json(&mut host.socket);
    assert_eq!(sent["tool"], "message.send");
    assert_eq!(sent["account"], "bot");
    assert_eq!(sent["conversation"], "alice-dm");
    assert_eq!(sent["arguments"]["text"], "到家就好。");
    send_json(
        &mut host.socket,
        json!({"type":"result","action_id":sent["action_id"],"ok":true}),
    );
    assert!(host.requests.try_recv().is_ok());
    assert!(host.requests.try_recv().is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saving_an_image_reads_followups_before_sending_one_reply() {
    let (mut host, _) = Chatd::start(false, true).await;
    let mut original = message(
        "test-save-photo",
        "room",
        "wake",
        vec![image_part("original")],
    );
    original["conversation_kind"] = json!("direct");
    original["content"]["text"] = json!("帮我把图存到工作文件夹");
    host.publish(original);
    let first = tokio::time::timeout(Duration::from_secs(5), host.requests.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        first["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["function"]["name"] == "attachment_save"),
        "saving a visible attachment should require no tool search"
    );
    let request = host.media_requests(1).remove(0);
    for (id, text) in [
        ("follow-1", "文件名就用 saved.png"),
        ("follow-2", "存好告诉我一声"),
    ] {
        let mut later = message(id, "room", "interactive", vec![]);
        later["conversation_kind"] = json!("direct");
        later["delivery"] = json!("conversational");
        later["content"] = json!({"text":text});
        host.publish(later);
    }
    send_image(&mut host.socket, &request, RED_PNG);
    let next = tokio::time::timeout(Duration::from_secs(5), host.requests.recv())
        .await
        .unwrap()
        .unwrap();
    let prompt = next["messages"].to_string();
    for text in ["文件名就用 saved.png", "存好告诉我一声", "size_bytes"] {
        assert!(prompt.contains(text), "{prompt}");
    }
    let reply = read_json(&mut host.socket);
    assert_eq!(reply["tool"], "message.send");
    assert_eq!(reply["arguments"]["text"], "已保存，也读到了后面的补充。");
    send_json(
        &mut host.socket,
        json!({"type":"result","action_id":reply["action_id"],"ok":true}),
    );
    assert_eq!(
        std::fs::read(host._dir.path().join("workspace/saved.png")).unwrap(),
        RED_PNG
    );
    let db = chat_core::inbox::Inbox::open(&host._dir.path().join("media.sqlite3"))
        .await
        .unwrap();
    assert!(db.pending(1).await.unwrap().is_empty());
    let turn = db.admin_turn(1).await.unwrap().unwrap();
    assert_eq!(
        turn["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|tool| tool["name"] == "message_send" && tool["status"] != "superseded")
            .count(),
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saves_original_document_with_a_text_only_model() {
    let (mut host, ack) = Chatd::start_with_media(false, false, true, "on_demand", false).await;
    assert_eq!(ack["media"]["attachments"], true);
    let bytes = b"%PDF-1.7\x00\xfd\xff";
    let mut msg = message(
        "test-save-document",
        "room",
        "wake",
        vec![
            json!({"type":"file","name":"example.pdf","mime":"application/pdf","media_ref":"private-reference"}),
        ],
    );
    msg["conversation_kind"] = json!("direct");
    msg["content"]["text"] = json!("save this attachment");
    host.publish(msg);
    let first = host.requests.recv().await.unwrap();
    let context = first["messages"].to_string();
    assert!(context.contains("att_1_0"));
    assert!(!context.contains("private-reference"));
    let transfer = read_json(&mut host.socket);
    assert_eq!(transfer["type"], "media.request");
    assert_eq!(transfer["kind"], "attachment");
    assert_eq!(transfer["media_ref"], "private-reference");
    send_media(&mut host.socket, &transfer, "application/pdf", bytes);
    let reply = read_json(&mut host.socket);
    assert_eq!(reply["tool"], "message.send");
    assert_eq!(
        std::fs::read(host._dir.path().join("workspace/docs/original.bin")).unwrap(),
        bytes
    );
    let next = host.requests.recv().await.unwrap();
    assert!(!next["messages"].to_string().contains("%PDF"));
    assert!(next["messages"].to_string().contains("docs/original.bin"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn withdrawn_document_is_not_published_after_transfer() {
    let (mut host, _) = Chatd::start_with_media(false, false, true, "inline", false).await;
    let mut msg = message(
        "test-save-document",
        "room",
        "wake",
        vec![json!({"type":"file","media_ref":"document-ref","mime":"application/octet-stream"})],
    );
    msg["conversation_kind"] = json!("direct");
    host.publish(msg);
    let transfer = read_json(&mut host.socket);
    assert_eq!(transfer["kind"], "attachment");
    host.publish(json!({"type":"event","account":"bot","conversation":"room","external_event_id":"withdraw",
        "actor":"alice","kind":"message.retract","relates_to":"test-save-document","conversation_kind":"direct","content":{}}));
    send_media(
        &mut host.socket,
        &transfer,
        "application/octet-stream",
        b"document bytes",
    );
    // The withdrawal may also suppress the final response. Observe the durable action result.
    let db = chat_core::inbox::Inbox::open(&host._dir.path().join("media.sqlite3"))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(action) = db.admin_action(1).await.unwrap()
                && action["status"] == "rejected"
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        !host
            ._dir
            .path()
            .join("workspace/docs/original.bin")
            .exists()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_revoked_adapter_role_blocks_an_attachment_in_transit() {
    let (mut host, _) = Chatd::start_with_media(false, false, true, "inline", true).await;
    let mut msg = message(
        "test-save-document",
        "room",
        "wake",
        vec![json!({"type":"file","media_ref":"document-ref","mime":"application/octet-stream"})],
    );
    msg["conversation_kind"] = json!("direct");
    msg["authz"] = json!({"role":"user","revision":"r1"});
    host.publish(msg);
    let transfer = loop {
        let frame = read_json(&mut host.socket);
        if frame["type"] == "media.request" {
            break frame;
        }
        assert_eq!(frame["type"], "authz.check");
        assert_eq!(frame["check"]["actors"], json!(["alice"]));
        send_json(
            &mut host.socket,
            json!({"type":"authz.result","request_id":frame["request_id"],"allowed":true,"role":"user","revision":"r1"}),
        );
    };
    assert_eq!(transfer["authorization"]["revision"], "r1");
    send_json(
        &mut host.socket,
        json!({"type":"authz.changed","account":"bot","revision":"r2"}),
    );
    send_media(
        &mut host.socket,
        &transfer,
        "application/octet-stream",
        b"revoked bytes",
    );
    let db = chat_core::inbox::Inbox::open(&host._dir.path().join("media.sqlite3"))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(action) = db.admin_action(1).await.unwrap()
                && action["status"] == "rejected"
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        !host
            ._dir
            .path()
            .join("workspace/docs/original.bin")
            .exists()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn save_result_precedes_confirmation_even_when_model_requests_both_together() {
    let (mut host, _) = Chatd::start(false, true).await;
    let mut msg = message(
        "test-save-photo-coissued",
        "room",
        "wake",
        vec![image_part("original")],
    );
    msg["conversation_kind"] = json!("direct");
    host.publish(msg);
    let transfer = host.media_requests(1).remove(0);
    send_image(&mut host.socket, &transfer, RED_PNG);
    let reply = read_json(&mut host.socket);
    assert_eq!(reply["tool"], "message.send");
    assert_eq!(reply["arguments"]["text"], "原件已存好。");
}
