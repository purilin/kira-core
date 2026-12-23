//! Run Antigravity as a completion backend. ACP sessions belong to one model
//! step; Kira owns the conversation, the tool catalog, and all tool execution.

mod drawing;
mod rpc;
pub use drawing::GoogleImageGenerator;

use std::{env, ffi::OsString, path::PathBuf, process::Stdio, time::Duration};

use base64::{Engine, engine::general_purpose::STANDARD};
use chat_core::model::{ModelStep, RequestedCall};
use rig_core::{
    completion::CompletionRequest,
    message::{DocumentSourceKind, ImageMediaType, Message, UserContent},
    serde_json::{self, Map, Value, json},
};
use serde::Deserialize;
use tokio::process::Command;

const TOOL_INSTRUCTION: &str = r#"Return a single JSON object of the form {"text":"","calls":[]}. If you decide to send a chat reply and message_send is available, put the actual reply in a message_send call, for example {"text":"","calls":[{"name":"message_send","arguments":{"text":"your reply"}}]}. Use one call per message, even for a single ordinary reply. For silence, leave text and calls empty. Use other offered tools with their exact names and declared arguments. Wait for their real results when they are needed to answer. Leave text empty when requesting tools. Never invoke native Antigravity/ACP function or tool calls (including tools_find or generate_image); express every Kira tool call strictly inside the JSON "calls" array as plain text. Use no Markdown around the object."#;
const NATIVE_TOOL_RETRY_NOTE: &str = r#"Your previous attempt invoked a native Antigravity/ACP tool, which is disabled and rejected. Do NOT invoke any native tool calls (including tools_find or generate_image). Output ONLY a single plain-text JSON object of the form {"text":"","calls":[...]} with any Kira tool calls inside the "calls" array."#;
const NATIVE_TOOL_RETRY_NOTE_PLAIN: &str = "Your previous attempt invoked a native Antigravity/ACP tool, which is disabled and rejected. Do NOT invoke any native tool calls. Respond directly in plain text following the original instructions.";
const TIMEOUT: Duration = Duration::from_secs(90);

struct Process {
    child: tokio::process::Child,
    client: rpc::Client,
    workspace: tempfile::TempDir,
    instructions: String,
    last: tokio::time::Instant,
    uses: u8,
}
#[derive(Default)]
struct IdleSlot {
    process: Option<Process>,
    reaper: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for IdleSlot {
    fn drop(&mut self) {
        if let Some(reaper) = self.reaper.take() {
            reaper.abort();
        }
    }
}

pub(super) struct GoogleAcp {
    idle: Option<std::sync::Arc<std::sync::Mutex<IdleSlot>>>,
    binary: OsString,
    home: Option<PathBuf>,
    model: String,
    thinking_level: Option<String>,
    api_key: Option<OsString>,
}

impl GoogleAcp {
    pub(super) fn new(
        name: &str,
        thinking_level: Option<&str>,
        auth: Option<super::GoogleAuthentication>,
    ) -> Result<Self, String> {
        if !chat_core::config::valid_google_model_id(name) {
            return Err("model.name: invalid Google ACP model identifier".into());
        }
        let (home, api_key) = match auth {
            Some(super::GoogleAuthentication::ApiKey(key)) => (None, Some(OsString::from(&*key))),
            Some(super::GoogleAuthentication::AccountHome(path)) => (Some(path), None),
            None => (
                env::var_os("KIRA_GOOGLE_ACP_HOME").map(PathBuf::from),
                env::var_os("GEMINI_API_KEY").filter(|key| !key.is_empty()),
            ),
        };
        if home
            .as_ref()
            .is_some_and(|home| !home.is_absolute() || !home.is_dir())
        {
            return Err("KIRA_GOOGLE_ACP_HOME must be an existing absolute directory".into());
        }
        if home.is_none() && api_key.is_none() {
            return Err(
                "Google ACP authentication is not configured. Save a Gemini API key in the admin console or sign in to Antigravity.".into(),
            );
        }
        let binary = env::var_os("KIRA_GOOGLE_ACP_BIN").unwrap_or_else(|| "agy".into());
        if binary != "agy" && !std::path::Path::new(&binary).is_absolute() {
            return Err("KIRA_GOOGLE_ACP_BIN must be an absolute path".into());
        }
        Ok(Self {
            idle: None,
            binary,
            home,
            model: name.into(),
            thinking_level: thinking_level.map(str::to_owned),
            api_key,
        })
    }

    pub(super) fn reuse(mut self, enabled: bool) -> Self {
        self.idle = enabled.then(Default::default);
        self
    }
    pub(super) async fn complete(
        &self,
        request: CompletionRequest,
        plain_reply: bool,
    ) -> Result<ModelStep, String> {
        tokio::time::timeout(TIMEOUT, self.run(request, plain_reply))
            .await
            .map_err(|_| "Google ACP processing timed out".to_owned())?
    }

    pub(super) fn command(&self, workspace: &std::path::Path) -> Command {
        let home = self.home.as_deref().unwrap_or(workspace);
        let mut command = Command::new(&self.binary);
        command
            .current_dir(workspace)
            .env_clear()
            .env("HOME", home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for name in [
            "PATH",
            "LANG",
            "HTTPS_PROXY",
            "HTTP_PROXY",
            "NO_PROXY",
            "https_proxy",
            "http_proxy",
            "no_proxy",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
            "NODE_EXTRA_CA_CERTS",
            "TMPDIR",
        ] {
            if let Some(value) = env::var_os(name) {
                command.env(name, value);
            }
        }
        if let Some(key) = &self.api_key {
            command.env("GEMINI_API_KEY", key);
        }
        command
    }

    async fn spawn_agent(
        &self,
        workspace: &std::path::Path,
        instructions: &str,
    ) -> Result<tokio::process::Child, &'static str> {
        let agents = workspace.join(".agents/agents");
        let contents = format!(
            "---\nname: kira-chat\ndescription: Chat with Kira's conversation host\nmainAgent: true\nsubagent: false\ntools: []\nmcpServers: []\ncommandExecutionPolicy: 'off'\nmodel: {}\n---\n{}",
            match self.model.as_str() {
                "flash" => "flash",
                "pro" => "pro",
                _ => "inherit",
            },
            instructions
        );
        tokio::fs::create_dir_all(&agents)
            .await
            .map_err(|_| "Google ACP agent directory unavailable")?;
        tokio::fs::write(agents.join("kira-chat.md"), contents)
            .await
            .map_err(|_| "Google ACP agent profile unavailable")?;

        // An API-key-only launch uses a temporary home. A signed-in profile is
        // explicitly supplied by the operator and can persist Google sessions.
        let mut command = self.command(workspace);
        command.args([
            "acp",
            "--agent",
            "kira-chat",
            "--sandbox",
            "--disable-telemetry",
        ]);
        command.spawn().map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => {
                "Google ACP could not find agy; install Antigravity CLI or set KIRA_GOOGLE_ACP_BIN"
            }
            _ => "Google ACP could not start agy",
        })
    }

    async fn start(&self, instructions: String) -> Result<Process, String> {
        let workspace = tempfile::tempdir().map_err(|_| "Google ACP workspace unavailable")?;
        let mut child = self.spawn_agent(workspace.path(), &instructions).await?;
        let client = rpc::Client::new(&mut child)?;
        Ok(Process {
            child,
            client,
            workspace,
            instructions,
            last: tokio::time::Instant::now(),
            uses: 0,
        })
    }

    async fn prompt_once(
        &self,
        instructions: String,
        prompt: Vec<Value>,
    ) -> Result<ModelStep, String> {
        let cached = self.idle.as_ref().and_then(|slot| {
            let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(reaper) = guard.reaper.take() {
                reaper.abort();
            }
            guard.process.take()
        });
        let mut process = match cached {
            Some(mut p) if p.instructions == instructions && p.child.id().is_some() => {
                if matches!(p.child.try_wait(), Ok(None)) {
                    p
                } else {
                    self.start(instructions).await?
                }
            }
            _ => self.start(instructions).await?,
        };
        let cwd = process
            .workspace
            .path()
            .to_str()
            .ok_or("Google ACP workspace path must be UTF-8")?;
        let outcome = process
            .client
            .prompt(
                cwd,
                prompt,
                self.api_key.is_some(),
                &self.model,
                self.thinking_level.as_deref(),
            )
            .await;
        let reply = match outcome {
            Ok(reply) => reply,
            Err(err) => {
                let _ = process.child.kill().await;
                return Err(err);
            }
        };
        process.uses += 1;
        if let Some(slot) = &self.idle
            && process.uses < 12
            && !reply.incomplete
        {
            process.last = tokio::time::Instant::now();
            let deadline = process.last + Duration::from_secs(60);
            let evicted = {
                let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(reaper) = guard.reaper.take() {
                    reaper.abort();
                }
                let evicted = guard.process.replace(process);
                let weak = std::sync::Arc::downgrade(slot);
                guard.reaper = Some(tokio::spawn(async move {
                    tokio::time::sleep_until(deadline).await;
                    let expired = weak.upgrade().and_then(|slot| {
                        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
                        if guard
                            .process
                            .as_ref()
                            .is_some_and(|p| p.last + Duration::from_secs(60) <= deadline)
                        {
                            guard.reaper = None;
                            guard.process.take()
                        } else {
                            None
                        }
                    });
                    drop(expired);
                }));
                evicted
            };
            drop(evicted);
        } else {
            let _ = process.child.kill().await;
        }
        Ok(reply)
    }

    async fn run(
        &self,
        request: CompletionRequest,
        plain_reply: bool,
    ) -> Result<ModelStep, String> {
        let EncodedRequest {
            instructions,
            prompt,
            previous_calls,
        } = encode(&request, plain_reply)?;
        let reply = match self.prompt_once(instructions.clone(), prompt.clone()).await {
            Ok(reply) => reply,
            Err(err) if err == rpc::ANTIGRAVITY_TOOL_ERROR => {
                // Native ACP tool attempts are aborted before execution (no side effects).
                // Retry once in a clean session with an explicit plain-text JSON reminder.
                tracing::warn!(
                    event = "model.acp_native_tool_retry",
                    model = %self.model
                );
                let mut retry_prompt = prompt;
                retry_prompt.push(text_part(if request.tools.is_empty() {
                    NATIVE_TOOL_RETRY_NOTE_PLAIN
                } else {
                    NATIVE_TOOL_RETRY_NOTE
                }));
                self.prompt_once(instructions, retry_prompt).await?
            }
            Err(err) => return Err(err),
        };
        if reply.incomplete || request.tools.is_empty() {
            return Ok(reply);
        }
        decode_tools(reply, previous_calls)
    }
}

struct EncodedRequest {
    instructions: String,
    prompt: Vec<Value>,
    previous_calls: usize,
}

fn encode(request: &CompletionRequest, plain_reply: bool) -> Result<EncodedRequest, String> {
    let mut instructions = String::new();
    let mut prompt = Vec::new();
    let mut previous_calls = 0;
    for message in &request.chat_history {
        match message.as_ref() {
            Message::System { content } => {
                instructions.push_str(content);
                instructions.push_str("\n\n");
            }
            Message::User { content } => {
                for part in content {
                    match part {
                        UserContent::Text(text) => prompt.push(text_part(&text.text)),
                        UserContent::Image(image) => {
                            let media_type = match image.media_type {
                                Some(ImageMediaType::PNG) => "image/png",
                                Some(ImageMediaType::JPEG) => "image/jpeg",
                                Some(ImageMediaType::WEBP) => "image/webp",
                                _ => {
                                    return Err(
                                        "Google ACP received an unsupported image type".into()
                                    );
                                }
                            };
                            let data = match &image.data {
                                DocumentSourceKind::Raw(bytes) => STANDARD.encode(bytes),
                                DocumentSourceKind::Base64(data) => data.clone(),
                                _ => return Err("Google ACP requires inline image bytes".into()),
                            };
                            prompt
                                .push(json!({"type":"image", "mimeType":media_type, "data":data}));
                        }
                        UserContent::ToolResult(result) => {
                            previous_calls += 1;
                            let payload = json!({"previous_kira_tool_result": result});
                            prompt.push(text_part(&payload.to_string()));
                        }
                        _ => return Err("Google ACP received an unsupported input type".into()),
                    }
                }
            }
            Message::Assistant(exchange) => {
                let payload = json!({"previous_kira_assistant_step": exchange.content});
                prompt.push(text_part(&payload.to_string()));
            }
        }
    }
    if !request.tools.is_empty() {
        instructions.push_str(if plain_reply {
            r#"只输出一个 JSON 对象。普通私聊单条纯文字回复用 {"text":"回复内容","calls":[]}。调用工具时用 {"text":"","calls":[{"name":"工具名","arguments":{}}]}，多条消息逐条调用 message_send。需要结果时等待真实结果。绝对不要调用任何 Antigravity/ACP 原生函数或工具（包括 tools_find、generate_image），所有工具调用必须作为纯文本写进 JSON 的 calls 数组里。沉默用 {"text":"","calls":[]}。"#
        } else { TOOL_INSTRUCTION });
        let tools: Vec<_> = request.tools.iter().map(|tool| tool.as_ref()).collect();
        let catalog = json!({"available_kira_tools": tools});
        prompt.insert(0, text_part(&catalog.to_string()));
    }
    Ok(EncodedRequest {
        instructions,
        prompt,
        previous_calls,
    })
}

fn text_part(text: &str) -> Value {
    json!({"type":"text","text":text})
}

#[derive(Deserialize)]
struct Step {
    text: Option<String>,
    calls: Option<Vec<ToolCall>>,
}

#[derive(Deserialize)]
struct ToolCall {
    name: String,
    arguments: Map<String, Value>,
}

fn decode_tools(mut reply: ModelStep, previous_calls: usize) -> Result<ModelStep, String> {
    let step: Step = serde_json::from_str(super::json_body(&reply.text))
        .map_err(|_| "Google ACP returned an invalid Kira tool response")?;
    if step.text.is_none() && step.calls.is_none() {
        return Err("Google ACP returned neither text nor calls".into());
    }
    reply.text = step.text.unwrap_or_default();
    reply.calls = step
        .calls
        .unwrap_or_default()
        .into_iter()
        .enumerate()
        .map(|(index, call)| RequestedCall {
            id: Some(format!("acp-{}", previous_calls + index + 1)),
            name: call.name,
            arguments: Some(Value::Object(call.arguments)),
        })
        .collect();
    Ok(reply)
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use rig_core::{
        completion::request::ToolDefinition,
        message::{CallId, ToolName},
    };

    use super::*;

    #[tokio::test]
    async fn acp_prompt_transports_images_and_results_and_collects_tool_proposals() {
        let fixture = tempfile::tempdir().unwrap();
        let binary = fixture.path().join("agy");
        std::fs::write(&binary, include_str!("google_acp/mock-agy.sh")).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut backend = GoogleAcp {
            idle: None,
            binary: binary.into_os_string(),
            home: None,
            model: "flash".into(),
            thinking_level: None,
            api_key: None,
        };
        let tool = ToolName::new("message_send").unwrap();
        let request = CompletionRequest::new(Message::User {
            content: vec![UserContent::image_raw(
                vec![1, 2, 3],
                Some(ImageMediaType::WEBP),
                None,
            )],
        })
        .preamble("Kira test persona")
        .tool(ToolDefinition::new(
            tool.clone(),
            "send a message",
            json!({"type":"object"}),
        ))
        .message(Message::tool_result(
            CallId::from_wire("prior"),
            tool,
            r#"{"outcome":"succeeded"}"#,
        ));
        let direct = encode(&request, true).unwrap();
        assert!(direct.instructions.contains("普通私聊单条纯文字回复"));
        assert!(!direct.instructions.contains(TOOL_INSTRUCTION));
        let reply = backend.complete(request.clone(), false).await.unwrap();
        assert!(!reply.incomplete);
        assert_eq!(reply.input_tokens, Some(25));
        assert_eq!(reply.output_tokens, Some(9));
        assert_eq!(reply.calls.len(), 2);
        assert_eq!(reply.calls[0].id.as_deref(), Some("acp-2"));
        assert_eq!(reply.calls[1].id.as_deref(), Some("acp-3"));
        assert_eq!(reply.calls[1].name, "message_send");
        assert_eq!(reply.calls[1].arguments.as_ref().unwrap()["text"], "two");
        // Old agy has no thinking selector for this alias. Explicit preferences must not stop a reply.
        backend.thinking_level = Some("high".into());
        assert_eq!(
            backend
                .complete(request.clone(), false)
                .await
                .unwrap()
                .calls
                .len(),
            2
        );
        backend.model = "gemini-fixture-low".into();
        // The selected model only offers its current low level; skip stale and already-active settings.
        let selected = backend.complete(request.clone(), false).await.unwrap();
        backend.thinking_level = Some("low".into());
        assert_eq!(
            backend.complete(request, false).await.unwrap().calls.len(),
            2
        );
        assert!(!selected.incomplete);
        assert_eq!(selected.calls.len(), 2);
    }

    #[tokio::test]
    async fn reuse_only_process_not_session() {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("agy");
        std::fs::write(&binary,r#"#!/bin/sh
read init
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}'
for i in 2 4; do
read session
echo "{\"jsonrpc\":\"2.0\",\"id\":$i,\"result\":{\"sessionId\":\"session$i\"}}"
read prompt
echo "{\"jsonrpc\":\"2.0\",\"id\":$((i+1)),\"result\":{\"stopReason\":\"end_turn\",\"usage\":{\"inputTokens\":$i}}}"
done
"#).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        let backend = GoogleAcp {
            idle: Some(Default::default()),
            binary: binary.into_os_string(),
            home: None,
            model: "flash".into(),
            thinking_level: None,
            api_key: None,
        };
        for count in [2, 4] {
            let request = CompletionRequest::new(Message::user("hello")).preamble("same");
            assert_eq!(
                backend.complete(request, false).await.unwrap().input_tokens,
                Some(count)
            );
        }
    }

    #[test]
    fn optional_envelope_metadata_is_not_reply_text() {
        let parse = |text: &str| {
            decode_tools(
                ModelStep {
                    text: text.into(),
                    ..ModelStep::default()
                },
                0,
            )
        };
        assert_eq!(
            parse(r#"{"text":"ok","thought":"private"}"#).unwrap().text,
            "ok"
        );
        assert_eq!(
            parse(r#"{"calls":[{"name":"read","arguments":{},"id":17}]}"#)
                .unwrap()
                .calls
                .len(),
            1
        );
        assert!(parse(r#"{"thought":"private"}"#).is_err());
        assert!(parse(r#"{"calls":[{"name":"read"}]}"#).is_err());
    }

    #[test]
    fn malformed_tool_response_is_rejected() {
        let reply = ModelStep {
            text: r#"{"text":"ok","calls":[{"name":"message_send","arguments":[]}]}"#.into(),
            ..ModelStep::default()
        };
        assert!(decode_tools(reply, 0).is_err());
    }

    #[tokio::test]
    async fn retries_once_when_acp_attempts_native_tool_call() {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("agy");
        let counter = dir.path().join("attempts");
        let script = format!(
            r#"#!/bin/sh
set -eu
count=0
if [ -f "{counter}" ]; then count=$(cat "{counter}"); fi
count=$((count + 1))
echo "$count" > "{counter}"
read init
echo '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":1}}}}'
read session
echo '{{"jsonrpc":"2.0","id":2,"result":{{"sessionId":"s1"}}}}'
read prompt
if [ "$count" -eq 1 ]; then
    echo '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"s1","update":{{"sessionUpdate":"tool_call","toolCallId":"tc1","title":"tools_find"}}}}}}'
    exit 0
fi
case "$prompt" in
    *"native Antigravity/ACP tool"*) ;;
    *) exit 2 ;;
esac
printf '%s\n' '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"s1","update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"{{\"text\":\"\",\"calls\":[{{\"name\":\"tools_find\",\"arguments\":{{\"query\":\"image\"}}}}]}}"}}}}}}}}'
printf '%s\n' '{{"jsonrpc":"2.0","id":3,"result":{{"stopReason":"end_turn","usage":{{"inputTokens":10,"outputTokens":5}}}}}}'
"#,
            counter = counter.display()
        );
        std::fs::write(&binary, script).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        let backend = GoogleAcp {
            idle: Some(Default::default()),
            binary: binary.into_os_string(),
            home: None,
            model: "flash".into(),
            thinking_level: None,
            api_key: None,
        };
        let tool = ToolName::new("tools_find").unwrap();
        let request = CompletionRequest::new(Message::user("帮我画张图"))
            .preamble("Kira")
            .tool(ToolDefinition::new(
                tool,
                "find tools",
                json!({"type":"object"}),
            ));
        let reply = backend.complete(request, true).await.unwrap();
        assert_eq!(std::fs::read_to_string(&counter).unwrap().trim(), "2");
        assert_eq!(reply.calls.len(), 1);
        assert_eq!(reply.calls[0].name, "tools_find");
    }
}

fn option_items(option: &Value, valid_id: fn(&str) -> bool) -> Vec<Value> {
    rpc::select_entries(option)
        .filter_map(|item| {
            let id = item["value"].as_str()?;
            if id.is_empty() || !valid_id(id) {
                return None;
            }
            let label: String = item["name"]
                .as_str()
                .unwrap_or(id)
                .chars()
                .filter(|c| !c.is_control())
                .take(140)
                .collect();
            Some(json!({"id":id, "label":label}))
        })
        .take(200)
        .collect()
}

pub async fn google_acp_thinking_levels(
    model: &str,
    auth: Option<super::GoogleAuthentication>,
) -> Result<Value, &'static str> {
    let agent = GoogleAcp::new(model, None, auth).map_err(|_| "agy_setup_required")?;
    tokio::time::timeout(Duration::from_secs(8), async {
        let workspace = tempfile::tempdir().map_err(|_| "agy_unavailable")?;
        let cwd = workspace.path().to_str().ok_or("agy_unavailable")?;
        let mut child = agent
            .spawn_agent(workspace.path(), "")
            .await
            .map_err(|_| "agy_unavailable")?;
        let mut rpc = rpc::Client::new(&mut child).map_err(|_| "agy_unavailable")?;
        let result = rpc
            .model_session(cwd, agent.api_key.is_some(), false, model)
            .await;
        let _ = child.kill().await;
        let (_, session) = result.map_err(|_| "agy_level_probe_failed")?;
        let option = rpc::thinking_option(&session);
        let current = option.and_then(|option| option["currentValue"].as_str());
        let items = option
            .map(|option| option_items(option, chat_core::config::valid_acp_thinking_level))
            .unwrap_or_default();
        Ok(json!({"current": current, "items": items}))
    })
    .await
    .map_err(|_| "agy_timeout")?
}

pub(super) async fn discover_models(
    auth: Option<super::GoogleAuthentication>,
) -> Result<Vec<Value>, &'static str> {
    use tokio::io::AsyncReadExt;
    let client = GoogleAcp::new("auto", None, auth).map_err(|_| "agy_setup_required")?;
    let inventory = tokio::time::timeout(Duration::from_secs(4), async {
        let workspace = tempfile::tempdir().ok()?;
        let cwd = workspace.path().to_str()?;
        let mut child = client
            .command(workspace.path())
            .args(["acp", "--sandbox", "--disable-telemetry"])
            .spawn()
            .ok()?;
        let mut rpc = rpc::Client::new(&mut child).ok()?;
        let has_key = client.api_key.is_some();
        let session = rpc.session(cwd, has_key, false).await;
        let _ = child.kill().await;
        let session = session.ok()?;
        let models = option_items(
            rpc::model_option(&session)?,
            chat_core::config::valid_google_model_id,
        );
        (!models.is_empty()).then_some(models)
    })
    .await;
    if let Ok(Some(models)) = inventory {
        return Ok(models);
    }
    tokio::time::timeout(Duration::from_secs(8), async {
        let workspace = tempfile::tempdir().map_err(|_| "agy_unavailable")?;
        let mut child = client
            .command(workspace.path())
            .arg("models")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    "agy_missing"
                } else {
                    "agy_unavailable"
                }
            })?;
        let mut bytes = Vec::new();
        child
            .stdout
            .take()
            .ok_or("agy_unavailable")?
            .take(128 * 1024 + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| "agy_unavailable")?;
        if bytes.len() > 128 * 1024 {
            let _ = child.kill().await;
            return Err("agy_models_failed");
        }
        if !child.wait().await.map_err(|_| "agy_unavailable")?.success() {
            return Err("agy_models_failed");
        }
        let output = String::from_utf8(bytes).map_err(|_| "agy_models_failed")?;
        let mut seen = std::collections::HashSet::new();
        let items: Vec<_> = output
            .lines()
            .filter_map(|line| {
                let line = line.trim().trim_start_matches(['-', '*', '•']).trim_start();
                let (id, label) = line.split_once(char::is_whitespace).unwrap_or((line, line));
                if !id.contains('-')
                    || !chat_core::config::valid_google_model_id(id)
                    || !seen.insert(id)
                {
                    return None;
                }
                let label: String = label
                    .trim()
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(140)
                    .collect();
                Some(json!({"id": id, "label": if label.is_empty() { id } else { &label }}))
            })
            .take(200)
            .collect();
        if items.is_empty() {
            return Err("agy_models_empty");
        }
        Ok(items)
    })
    .await
    .map_err(|_| "agy_timeout")?
}
