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
