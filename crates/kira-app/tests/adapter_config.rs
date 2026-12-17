//! Real admin HTTP and authenticated WS, including contention with regular event receipts.
use reqwest::{Client, header};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    time::Duration,
};
use tungstenite::{Message, client::IntoClientRequest};

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn config_is_write_admin_only_and_bound_to_the_connection_and_account() {
    let read = "read-only-admin-adapter-config-test-key";
    let write = "write-admin-adapter-config-test-key";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("c.toml");
    let config = "[server]\nlisten='127.0.0.1:0'\n[admin]\nlisten='127.0.0.1:0'\n[storage]\npath='test.db'\n[logging]\ndirectory='logs'\n[workspace]\ndirectory='workspace'\n";
    std::fs::write(&path, config).unwrap();
    let mut server = Server(
        Command::new(env!("CARGO_BIN_EXE_chatd"))
            .arg("--config")
            .arg(&path)
            .arg("serve")
            .env_remove("CHATD_ADMIN_TOKEN")
            .env("CHATD_ADMIN_WRITE_TOKEN", write)
            .env("CHATD_ADMIN_READ_TOKEN", read)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut lines = BufReader::new(server.0.stdout.take().unwrap()).lines();
    let ws = format!(
        "ws://{}/v1/connect",
        lines
            .next()
            .unwrap()
            .unwrap()
            .strip_prefix("listening=")
            .unwrap()
    );
    let admin = format!(
        "http://{}/admin/v1",
        lines
            .next()
            .unwrap()
            .unwrap()
            .strip_prefix("admin_listening=")
            .unwrap()
    );
    let http = Client::builder()
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap();
    let client = http
        .post(format!("{admin}/clients"))
        .bearer_auth(write)
        .json(&json!({"label":"demo"}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let id = client["id"].as_str().unwrap();
    let url = format!("{admin}/adapters/{id}/config");
    let connect = |declare: bool| {
        let mut req = ws.as_str().into_client_request().unwrap();
        req.headers_mut().insert(
            "Authorization",
            format!("Bearer {}", client["token"].as_str().unwrap())
                .parse()
                .unwrap(),
        );
        let (mut socket, _) = tungstenite::connect(req).unwrap();
        if let tungstenite::stream::MaybeTlsStream::Plain(t) = socket.get_mut() {
            t.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        }
        let mut hello = json!({"type":"hello","version":1,"accounts":["a","b"]});
        if declare {
            hello["adapter_config"] = json!({"version":1,"scopes":["instance","account"]});
        }
        socket.send(Message::text(hello.to_string())).unwrap();
        let ack: Value = serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(ack["type"], "hello_ack");
        assert_eq!(ack["adapter_config"], hello["adapter_config"]);
        socket
    };
    let get = |suffix: &str| http.get(format!("{url}{suffix}")).bearer_auth(write);
    assert_eq!(get("").send().await.unwrap().status(), 503);
    let _legacy = connect(false);
    assert_eq!(get("").send().await.unwrap().status(), 409);
    let mut socket = connect(true);
    assert_eq!(
        http.get(&url)
            .bearer_auth(read)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(get("?account=foreign").send().await.unwrap().status(), 404);
    assert_eq!(
        get("?account=a&account=b").send().await.unwrap().status(),
        400
    );
    let endpoint = format!("{url}?account=a");
    let patch = |tag: &str| {
        http.patch(&endpoint)
            .bearer_auth(write)
            .header(header::IF_MATCH, tag)
            .json(&json!({"flag":true}))
    };
    let snapshot = json!({"revision":"r1","groups":[{"id":"main","title":"Main","fields":[
        {"path":"flag","title":"Flag","type":"boolean","value":false,"reload":"hot"}]}]});
    let copy = snapshot.clone();
    let adapter = std::thread::spawn(move || {
        for (i, kind) in [
            "config.get",
            "config.get",
            "config.get",
            "config.get",
            "config.patch",
        ]
        .iter()
        .enumerate()
        {
            let frame: Value =
                serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(frame["type"], *kind);
            assert_eq!(frame["account"], if i == 1 { "b" } else { "a" });
            if i == 0 {
                socket.send(Message::text(json!({"type":"event","account":"a","conversation":"c","actor":"u","external_event_id":"1","kind":"message","content":{"text":"hi"}}).to_string())).unwrap();
                let receipt: Value =
                    serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
                assert_eq!(receipt["type"], "receipt");
            }
            let mut result =
                json!({"type":"config.result","request_id":frame["request_id"],"ok":true});
            if *kind == "config.get" {
                result["snapshot"] = copy.clone();
            } else {
                assert_eq!(frame["changes"], json!({"flag":true}));
                assert_eq!(frame["revision"], "r1");
                result["revision"] = json!("r2");
            }
            socket.send(Message::text(result.to_string())).unwrap();
        }
        socket
    });
    let response = get("?account=a").send().await.unwrap();
    let tag = response.headers()[header::ETAG]
        .to_str()
        .unwrap()
        .to_string();
    assert_eq!(response.json::<Value>().await.unwrap(), snapshot);
    let other = get("?account=b").send().await.unwrap();
    let other_tag = other.headers()[header::ETAG].to_str().unwrap();
    assert_ne!(tag, other_tag);
    assert_eq!(patch(other_tag).send().await.unwrap().status(), 412);
    assert_eq!(
        patch(&tag)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()["revision"],
        "r2"
    );
    let _old = adapter.join().unwrap();
    let mut next = connect(true);
    let request = tokio::spawn(patch(&tag).send());
    let reply = tokio::task::spawn_blocking(move || {
        let frame: Value = serde_json::from_str(next.read().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(frame["type"], "config.get");
        next.send(Message::text(json!({"type":"config.result","request_id":frame["request_id"],"ok":true,"snapshot":snapshot}).to_string())).unwrap();
        next
    });
    assert_eq!(request.await.unwrap().unwrap().status(), 412);
    let _next = reply.await.unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), config);
}
