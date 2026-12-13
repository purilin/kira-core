use reqwest::{Client, StatusCode, header};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    time::Duration,
};

struct Service(Child);

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn loopback_admin_uses_separate_credentials_and_revision_checks() {
    const READ: &str = "read_token_for_admin_testing_123456789";
    const WRITE: &str = "write_token_for_admin_testing_123456789";
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("chatd.toml");
    std::fs::write(&config,
        "[server]\nlisten='127.0.0.1:0'\n[admin]\nlisten='127.0.0.1:0'\n[storage]\npath='state.db'\n\
         [logging]\ndirectory='logs'\n[workspace]\ndirectory='workspace'\n\
         [persona]\nsystem_prompt='hidden-test-prompt'\n",
    ).unwrap();
    let mut service = Service(
        Command::new(env!("CARGO_BIN_EXE_chatd"))
            .args(["--config", config.to_str().unwrap(), "serve"])
            .env_remove("BRAVE_SEARCH_API_KEY")
            .env_remove("OPENAI_BASE_URL")
            .env("OPENAI_API_KEY", "env-chat-fixture")
            .env("CHATD_ADMIN_READ_TOKEN", READ)
            .env("CHATD_ADMIN_WRITE_TOKEN", WRITE)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let output = BufReader::new(service.0.stdout.take().unwrap());
    let mut lines = output.lines();
    let adapter = lines.next().unwrap().unwrap();
    let adapter = format!(
        "http://{}/admin/v1",
        adapter.strip_prefix("listening=").unwrap()
    );
    let admin = lines.next().unwrap().unwrap();
    let admin = format!(
        "http://{}/admin/v1",
        admin.strip_prefix("admin_listening=").unwrap()
    );
    let client = Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    assert_eq!(
        client
            .get(format!("{adapter}/status"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client
            .get(format!("{admin}/status"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    check_adapter_enrollment(&client, &admin, &adapter, READ, WRITE).await;
    check_service_credentials(&client, &admin, READ, WRITE).await;
    let admin_ui = admin.strip_suffix("/v1").unwrap();
    let page = client.get(format!("{admin_ui}/")).send().await.unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    assert!(
        page.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("connect-src 'self'")
    );
    let markup = page.text().await.unwrap();
    assert!(markup.contains("Kira Core 管理台"));
    assert!(!markup.contains(READ) && !markup.contains(WRITE));
    assert!(
        client
            .get(format!("{admin_ui}/console.js"))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    let url = format!("{admin}/config");
    let response = client.get(&url).bearer_auth(READ).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let revision = response.headers()[header::ETAG].clone();
    let data = response.text().await.unwrap();
    assert!(!data.contains("hidden-test-prompt"));
    assert!(!data.contains(READ) && !data.contains(WRITE));
    let initial: Value = serde_json::from_str(&data).unwrap();
    assert_eq!(initial["can_write"], false);
    assert_eq!(initial["effective"]["turn.parallel_conversations"], 2);
    assert_eq!(initial["effective"]["tools.web_fetch_enabled"], false);
    assert_eq!(initial["effective"]["tools.workspace_commands"], false);
    assert_eq!(initial["effective"]["tools.command_min_role"], "admin");
    assert!(initial["tool_status"]["search_key_configured"].is_boolean());
    assert!(
        initial["tool_status"]["commands"]
            .as_array()
            .unwrap()
            .contains(&json!("grep"))
    );
    assert_eq!(
        initial["tool_status"]["organize_commands"],
        json!(["mkdir", "touch", "cp", "mv"])
    );
    assert_eq!(initial["effective"]["tools.workspace_organize"], false);
    assert_eq!(initial["effective"]["tools.workspace_overwrite"], false);
    assert_eq!(initial["effective"]["image_generation.enabled"], false);
    assert_eq!(initial["image_generation_usage"]["used"], 0);
    assert!(initial["prompt_layers"]["conversation"]["group"].is_string());
    assert!(initial["prompt_layers"]["conversation"]["own_activity"].is_string());
    assert!(initial["prompt_layers"]["step"]["continuation"].is_string());
    assert!(initial["adapter_guidance"].is_null());
    assert_eq!(initial["effective"]["attention.group_sleep_minutes"], 15);
    assert!(initial["effective"].get("persona.system_prompt").is_none());
    let catalog: Value = client
        .get(format!("{admin}/memory/catalog"))
        .bearer_auth(READ)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        catalog["items"]
            .as_array()
            .unwrap()
            .contains(&json!({"kind":"profile","count":0}))
    );
    assert!(
        initial["configured_paths"]
            .as_array()
            .unwrap()
            .contains(&json!("persona.system_prompt"))
    );
    let patch = || {
        client
            .patch(&url)
            .header(header::IF_MATCH, revision.clone())
            .json(&json!({
                "tools.workspace_commands":true,"tools.command_min_role":"user","tools.workspace_organize":true,
                "turn.parallel_conversations":3,"tools.web_fetch_enabled":true,"tools.workspace_min_role":"user",
                "attention.pace_replies":false, "attention.group_sleep_minutes":5, "model.temperature":0.7,
                "model.input_modalities":["text","image"], "server.write_action_timeout_secs":15,
                "image_generation.enabled": true, "image_generation.provider":"openai",
                "image_generation.daily_limit":7, "image_generation.min_role":"user"
            }))
    };
    assert_eq!(
        patch().bearer_auth(READ).send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        patch()
            .bearer_auth(WRITE)
            .header(header::ORIGIN, "http://outside.example")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let response = patch().bearer_auth(WRITE).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let next = response.headers()[header::ETAG].clone();
    assert_ne!(next, revision);
    let config_after: Value = client
        .get(&url)
        .bearer_auth(WRITE)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(config_after["can_write"], true);
    assert_eq!(config_after["configured"]["turn.parallel_conversations"], 3);
    assert_eq!(config_after["configured"]["tools.web_fetch_enabled"], true);
    assert_eq!(
        config_after["configured"]["tools.workspace_min_role"],
        "user"
    );
    assert_eq!(config_after["adapter_guidance"], json!([]));
    assert_eq!(
        config_after["configured"]["persona.system_prompt"],
        "hidden-test-prompt"
    );
    assert_eq!(
        config_after["effective"]["persona.system_prompt"],
        "hidden-test-prompt"
    );
    assert_eq!(config_after["configured"]["model.temperature"], 0.7);
    assert_eq!(
        config_after["configured"]["attention.group_sleep_minutes"],
        5
    );
    assert_eq!(
        config_after["configured"]["model.input_modalities"],
        json!(["text", "image"])
    );
    assert_eq!(
        config_after["configured"]["server.write_action_timeout_secs"],
        15
    );
    let image_auth = format!("{admin}/images/credentials");
    let key = json!({"api_key":"fixture-image-key"});
    assert_eq!(
        client
            .put(&image_auth)
            .bearer_auth(READ)
            .json(&key)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let stale = client
        .put(format!(
            "{image_auth}?base_url=https%3A%2F%2Fwrong.example%2Fv1"
        ))
        .bearer_auth(WRITE)
        .json(&key)
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let saved: Value = client
        .put(&image_auth)
        .bearer_auth(WRITE)
        .json(&key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(saved, json!({"source":"stored_key"}));
    let source: Value = client
        .get(&image_auth)
        .bearer_auth(READ)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(source, saved);
    let removed: Value = client
        .delete(&image_auth)
        .bearer_auth(WRITE)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(removed["source"], "stored_key");
    assert_eq!(
        patch().bearer_auth(WRITE).send().await.unwrap().status(),
        StatusCode::PRECONDITION_FAILED
    );
    let response = client
        .patch(&url)
        .header(header::IF_MATCH, next.clone())
        .bearer_auth(WRITE)
        .json(
            &json!({"budget.total_cloud_calls_per_day":0,"budget.proactive_cloud_calls_per_day":1}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let error: Value = response.json().await.unwrap();
    assert_eq!(
        error["error"]["field"],
        "budget.proactive_cloud_calls_per_day"
    );
    let mut events = client
        .get(format!("{admin}/events"))
        .bearer_auth(READ)
        .send()
        .await
        .unwrap();
    assert_eq!(events.headers()[header::CONTENT_TYPE], "text/event-stream");
    let update = events.chunk().await.unwrap().unwrap();
    let update = std::str::from_utf8(&update).unwrap();
    assert!(update.contains("event: patch_config") && update.contains(r#""state":"changed""#));
    drop(events);
    let mut reset = client
        .get(format!("{admin}/events?after=999999"))
        .bearer_auth(READ)
        .send()
        .await
        .unwrap();
    let gap = reset.chunk().await.unwrap().unwrap();
    assert!(std::str::from_utf8(&gap).unwrap().contains("event: reset"));
    drop(reset);

    for _ in 0..30 {
        let result: Value = client
            .get(&url)
            .bearer_auth(READ)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if result["pending_reload"] == false {
            assert_eq!(result["effective"]["attention.pace_replies"], false);
            assert_eq!(result["effective"]["attention.group_sleep_minutes"], 5);
            assert_eq!(result["effective"]["image_generation.enabled"], true);
            assert_eq!(result["effective"]["image_generation.provider"], "openai");
            assert_eq!(result["effective"]["image_generation.daily_limit"], 7);
            assert_eq!(result["effective"]["image_generation.min_role"], "user");
            assert_eq!(result["effective"]["tools.workspace_organize"], true);
            assert_eq!(result["effective"]["tools.command_min_role"], "user");
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("patched configuration did not become active");
}

#[tokio::test]
async fn web_adapter_requires_write_ticket_and_shares_normal_event_history() {
    use tungstenite::{Message, client::IntoClientRequest};
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("chatd.toml");
    std::fs::write(
        &config,
        "[server]\nlisten='127.0.0.1:0'\n[admin]\nlisten='127.0.0.1:0'\n[storage]\npath='state.db'\n\
         [logging]\ndirectory='logs'\n[workspace]\ndirectory='workspace'\n",
    ).unwrap();
    let read = "read_token_for_admin_testing_123456789";
    let write = "write_token_for_admin_testing_123456789";
    let mut service = Service(
        Command::new(env!("CARGO_BIN_EXE_chatd"))
            .args(["--config", config.to_str().unwrap(), "serve"])
            .env_remove("CHATD_ADMIN_TOKEN")
            .env("CHATD_ADMIN_READ_TOKEN", read)
            .env("CHATD_ADMIN_WRITE_TOKEN", write)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let host = BufReader::new(service.0.stdout.take().unwrap())
        .lines()
        .nth(1)
        .unwrap()
        .unwrap()
        .strip_prefix("admin_listening=")
        .unwrap()
        .to_string();
    let origin = format!("http://{host}");
    let client = Client::new();
    let ticket = || {
        client
            .post(format!("{origin}/admin/v1/chat/ticket"))
            .header(header::ORIGIN, &origin)
    };
    let history = || client.get(format!("{origin}/admin/v1/chat/history?room=direct"));
    assert_eq!(
        ticket().bearer_auth(read).send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        history().bearer_auth(read).send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let id = ticket()
        .bearer_auth(write)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_string();
    let connect = |source: &str| {
        let mut req = format!("ws://{host}/admin/chat/socket")
            .into_client_request()
            .unwrap();
        req.headers_mut().insert("origin", source.parse().unwrap());
        req.headers_mut().insert(
            "sec-websocket-protocol",
            format!("kira.chat.v1, ticket-{id}").parse().unwrap(),
        );
        tungstenite::connect(req)
    };
    assert!(connect("http://example.org").is_err());
    let (mut ws, _) = connect(&origin).unwrap();
    assert!(connect(&origin).is_err());
    if let tungstenite::stream::MaybeTlsStream::Plain(t) = ws.get_mut() {
        t.set_read_timeout(Some(Duration::from_secs(3))).unwrap()
    }
    let mut exchange = |data: Value| {
        ws.send(Message::text(data.to_string())).unwrap();
        serde_json::from_str::<Value>(ws.read().unwrap().to_text().unwrap()).unwrap()
    };
    let hello = exchange(
        json!({"type":"hello","version":1,"accounts":["kira"],"tools":["message.send"],"authorization":{"version":1,"revision":"r1","standard":{"message.send":"guest"}}}),
    );
    assert_eq!(hello["client_id"], "kira-web");
    let event = json!({"type":"event","kind":"message","account":"kira","conversation":"direct","conversation_kind":"direct","actor":"owner","external_event_id":"web-1","content":{"text":"你好！"}});
    let receipt = exchange(event.clone());
    assert_eq!(receipt["type"], "receipt");
    assert_eq!(receipt, exchange(event.clone()));
    let mut other = event.clone();
    other["conversation"] = json!("other");
    other["external_event_id"] = json!("out-of-scope");
    assert_eq!(exchange(other)["code"], "forbidden");
    let page = history()
        .bearer_auth(write)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(page["entries"][0]["text"], "你好！");
    assert_eq!(page["entries"].as_array().unwrap().len(), 1);
    let mut edited = event.clone();
    edited["external_event_id"] = json!("edit-1");
    edited["kind"] = json!("message.edit");
    edited["relates_to"] = json!("web-1");
    edited["content"] = json!({"text":"改过的内容"});
    assert_eq!(exchange(edited)["type"], "receipt");
    let mut reply = event.clone();
    reply["external_event_id"] = json!("reply-2");
    reply["content"] = json!({"text":"收到","reply_to":"edit-1"});
    assert_eq!(exchange(reply)["type"], "receipt");

    let page = history()
        .bearer_auth(write)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let entries = page["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["reply_to"], "edit-1");
    assert_eq!(entries[1]["edited_from"], "web-1");
    assert_eq!(entries[1]["text"], "改过的内容");

    let mut retract = event;
    retract["kind"] = json!("message.retract");
    retract["external_event_id"] = json!("remove-1");
    retract["relates_to"] = json!("web-1");
    retract["content"] = json!({});
    assert_eq!(exchange(retract)["type"], "receipt");
    let page = history()
        .bearer_auth(write)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(page["entries"].as_array().unwrap().len(), 1);
    assert_eq!(page["entries"][0]["text"], "收到");

    for (params, expected) in [
        ("room=group", StatusCode::OK),
        ("room=other", StatusCode::BAD_REQUEST),
        ("room=direct&before=oops", StatusCode::BAD_REQUEST),
    ] {
        let response = client
            .get(format!("{origin}/admin/v1/chat/history?{params}"))
            .bearer_auth(write)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
        if expected == StatusCode::OK {
            assert_eq!(
                response.json::<Value>().await.unwrap()["entries"],
                json!([])
            );
        }
    }
}

async fn check_adapter_enrollment(
    http: &Client,
    admin: &str,
    adapter: &str,
    read: &str,
    write: &str,
) {
    use tungstenite::{Message, client::IntoClientRequest};
    let url = format!("{admin}/clients");
    let issue = |label: &str| http.post(&url).json(&json!({"label":label}));
    assert_eq!(
        issue("bridge")
            .bearer_auth(read)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        issue("bridge")
            .bearer_auth(write)
            .header(header::ORIGIN, "https://other.invalid")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    for bad in ["  ", "Kira Web", "line\nbreak"] {
        assert_eq!(
            issue(bad).bearer_auth(write).send().await.unwrap().status(),
            422
        );
    }
    let issued = issue("bridge").bearer_auth(write).send().await.unwrap();
    assert_eq!(issued.headers()[header::CACHE_CONTROL], "no-store");
    let data: Value = issued.json().await.unwrap();
    let token = data["token"].as_str().unwrap();
    let id = data["id"].as_str().unwrap();
    assert_eq!(token.len(), 64);
    assert_eq!(
        issue(" bridge ")
            .bearer_auth(write)
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    let list = || async {
        http.get(&url)
            .bearer_auth(read)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    let first = list().await;
    let endpoint = adapter
        .replace("http://", "ws://")
        .replace("/admin/v1", "/v1/connect");
    assert_eq!(first["url"], endpoint);
    assert_eq!(first["items"][0]["online"], false);
    assert!(!first.to_string().contains(token));
    let connect = |key: &str| {
        let mut req = endpoint.as_str().into_client_request().unwrap();
        req.headers_mut()
            .insert("authorization", format!("Bearer {key}").parse().unwrap());
        tungstenite::connect(req).map(|(mut ws, _)| {
            if let tungstenite::stream::MaybeTlsStream::Plain(t) = ws.get_mut() {
                t.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            }
            ws
        })
    };
    let hello = || {
        Message::text(
            json!({"type":"hello","version":1,"accounts":["bot"],"tools":["message.send"]})
                .to_string(),
        )
    };
    let mut current = connect(token).unwrap();
    current.send(hello()).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(current.read().unwrap().to_text().unwrap()).unwrap()["client_id"],
        id
    );
    assert_eq!(list().await["items"][0]["online"], true);
    let mut delayed = connect(token).unwrap();
    let rotate = |key: &str| http.post(format!("{url}/{key}/rotate"));
    assert_eq!(
        rotate("kira-web")
            .bearer_auth(write)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        rotate(id).bearer_auth(read).send().await.unwrap().status(),
        403
    );
    let replacement = rotate(id)
        .bearer_auth(write)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let new_token = replacement["token"].as_str().unwrap();
    assert_ne!(token, new_token);
    assert_eq!(replacement["id"], id);
    assert!(connect(token).is_err());
    assert!(matches!(current.read(), Err(_) | Ok(Message::Close(_))));
    delayed.send(hello()).unwrap();
    assert!(matches!(delayed.read(), Err(_) | Ok(Message::Close(_))));
    assert_eq!(list().await["items"][0]["online"], false);
    let mut latest = connect(new_token).unwrap();
    latest.send(hello()).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(latest.read().unwrap().to_text().unwrap()).unwrap()["client_id"],
        id
    );
    let remove = |key: &str| http.delete(format!("{url}/{key}"));
    assert_eq!(
        remove(id).bearer_auth(read).send().await.unwrap().status(),
        403
    );
    assert_eq!(
        remove("kira-web")
            .bearer_auth(write)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        remove(id).bearer_auth(write).send().await.unwrap().status(),
        200
    );
    assert!(connect(new_token).is_err());
    assert_eq!(list().await["items"], json!([]));
}

async fn check_service_credentials(client: &Client, admin: &str, read: &str, write: &str) {
    for (kind, baseline) in [("web-search", "missing"), ("openai", "environment_key")] {
        let url = format!("{admin}/services/{kind}");
        let fetch = || client.get(&url).bearer_auth(write).send();
        let save = |token: &str, binding: &Value, key: &str| {
            client
                .put(&url)
                .bearer_auth(token)
                .json(&json!({"binding":binding,"api_key":key}))
                .send()
        };
        let before: Value = fetch()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(before["source"], baseline);
        let binding = &before["binding"];
        assert_eq!(
            client
                .get(&url)
                .bearer_auth(read)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            save(read, binding, "test").await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            save(write, &json!("old"), "test").await.unwrap().status(),
            StatusCode::CONFLICT
        );
        for key in ["fixture-one", "fixture-two", ""] {
            let after: Value = save(write, binding, key)
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(
                after["source"],
                if key.is_empty() {
                    baseline
                } else {
                    "stored_key"
                }
            );
            assert!(!after.to_string().contains("fixture"));
            assert_eq!(
                save(write, binding, "  ").await.unwrap().status(),
                StatusCode::BAD_REQUEST
            );
            let current: Value = fetch().await.unwrap().json().await.unwrap();
            assert_eq!(current, after);
            let config: Value = client
                .get(format!("{admin}/config"))
                .bearer_auth(write)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert!(!config.to_string().contains("fixture-"));
            if kind == "web-search" {
                assert_eq!(
                    config["tool_status"]["search_key_configured"],
                    !key.is_empty()
                );
            }
        }
    }
}
