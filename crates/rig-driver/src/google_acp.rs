//! Run Antigravity as a completion backend. ACP sessions belong to one model
//! step; Kira owns the conversation, the tool catalog, and all tool execution.

mod rpc;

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

const TOOL_INSTRUCTION: &str = "The host will give you the available Kira tools and any previous tool exchanges. Return a single JSON object of the form {\"text\":\"\",\"calls\":[{\"name\":\"tool_name\",\"arguments\":{}}]}. Write the final chat message in text and use an empty calls array for a plain reply. For silence, leave text and calls empty. To request tools, use their exact names and argument schemas. The host executes the requests and supplies their actual results in a subsequent model step. Keep text empty while requesting tools. Use no Markdown around the object.";
const TIMEOUT: Duration = Duration::from_secs(90);

pub(super) struct GoogleAcp {
    binary: OsString,
    home: Option<PathBuf>,
    tier: &'static str,
}

impl GoogleAcp {
    pub(super) fn new(name: &str) -> Result<Self, String> {
        let tier = match name {
            "auto" => "inherit",
            "flash" => "flash",
            "pro" => "pro",
            _ => return Err("model.name: google_acp expects auto, flash, or pro".into()),
        };
        let home = env::var_os("KIRA_GOOGLE_ACP_HOME").map(PathBuf::from);
        if home
            .as_ref()
            .is_some_and(|home| !home.is_absolute() || !home.is_dir())
        {
            return Err("KIRA_GOOGLE_ACP_HOME must be an existing absolute directory".into());
        }
        if home.is_none() && env::var_os("GEMINI_API_KEY").is_none_or(|key| key.is_empty()) {
            return Err(
                "Google ACP needs GEMINI_API_KEY or a signed-in KIRA_GOOGLE_ACP_HOME".into(),
            );
        }
        let binary = env::var_os("KIRA_GOOGLE_ACP_BIN").unwrap_or_else(|| "agy".into());
        if binary != "agy" && !std::path::Path::new(&binary).is_absolute() {
            return Err("KIRA_GOOGLE_ACP_BIN must be an absolute path".into());
        }
        Ok(Self { binary, home, tier })
    }

    pub(super) async fn complete(&self, request: CompletionRequest) -> Result<ModelStep, String> {
        tokio::time::timeout(TIMEOUT, self.run(request))
            .await
            .map_err(|_| "Google ACP processing timed out".to_owned())?
    }

    async fn run(&self, request: CompletionRequest) -> Result<ModelStep, String> {
        let workspace = tempfile::tempdir().map_err(|_| "Google ACP workspace unavailable")?;
        let EncodedRequest {
            instructions,
            prompt,
            previous_calls,
        } = encode(&request)?;
        let agents = workspace.path().join(".agents/agents");
        let contents = format!(
            "---\nname: kira-chat\ndescription: Chat with Kira's conversation host\nmainAgent: true\nsubagent: false\ntools: []\nmcpServers: []\ncommandExecutionPolicy: 'off'\nmodel: {}\n---\n{}",
            self.tier, instructions
        );
        tokio::fs::create_dir_all(&agents)
            .await
            .map_err(|_| "Google ACP agent directory unavailable")?;
        tokio::fs::write(agents.join("kira-chat.md"), contents)
            .await
            .map_err(|_| "Google ACP agent profile unavailable")?;

        // An API-key-only launch uses a temporary home. A signed-in profile is
        // explicitly supplied by the operator and can persist Google sessions.
        let home = self.home.as_deref().unwrap_or(workspace.path());
        let mut command = Command::new(&self.binary);
        command
            .args([
                "acp",
                "--agent",
                "kira-chat",
                "--sandbox",
                "--disable-telemetry",
            ])
            .current_dir(workspace.path())
            .env_clear()
            .env("HOME", home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        for name in [
            "PATH",
            "LANG",
            "GEMINI_API_KEY",
            "HTTPS_PROXY",
            "HTTP_PROXY",
            "NO_PROXY",
            "https_proxy",
            "http_proxy",
            "no_proxy",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
        ] {
            if let Some(value) = env::var_os(name) {
                command.env(name, value);
            }
        }
        let mut child = command.spawn().map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => {
                "Google ACP could not find agy; install Antigravity CLI or set KIRA_GOOGLE_ACP_BIN"
            }
            _ => "Google ACP could not start agy",
        })?;
        let cwd = workspace
            .path()
            .to_str()
            .ok_or("Google ACP workspace path must be UTF-8")?;
        let mut client = rpc::Client::new(&mut child)?;
        let has_api_key = env::var_os("GEMINI_API_KEY").is_some_and(|key| !key.is_empty());
        let reply = client.prompt(cwd, prompt, has_api_key).await;
        // Reap the subprocess before removing its temporary files.
        let _ = child.kill().await;
        let reply = reply?;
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

fn encode(request: &CompletionRequest) -> Result<EncodedRequest, String> {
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
        instructions.push_str(TOOL_INSTRUCTION);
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
#[serde(deny_unknown_fields)]
struct Step {
    text: String,
    calls: Vec<ToolCall>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolCall {
    name: String,
    arguments: Map<String, Value>,
}

fn decode_tools(mut reply: ModelStep, previous_calls: usize) -> Result<ModelStep, String> {
    let step: Step = serde_json::from_str(super::json_body(&reply.text))
        .map_err(|_| "Google ACP returned an invalid Kira tool response")?;
    reply.text = step.text;
    reply.calls = step
        .calls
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
        let backend = GoogleAcp {
            binary: binary.into_os_string(),
            home: None,
            tier: "flash",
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
        let reply = backend.complete(request).await.unwrap();
        assert!(!reply.incomplete);
        assert_eq!(reply.input_tokens, Some(25));
        assert_eq!(reply.output_tokens, Some(9));
        assert_eq!(reply.calls.len(), 2);
        assert_eq!(reply.calls[0].id.as_deref(), Some("acp-2"));
        assert_eq!(reply.calls[1].id.as_deref(), Some("acp-3"));
        assert_eq!(reply.calls[1].name, "message_send");
        assert_eq!(reply.calls[1].arguments.as_ref().unwrap()["text"], "two");
    }

    #[test]
    fn malformed_tool_response_is_rejected() {
        let reply = ModelStep {
            text: r#"{"text":"ok","calls":[{"name":"message_send","arguments":[]}]}"#.into(),
            ..ModelStep::default()
        };
        assert!(decode_tools(reply, 0).is_err());
    }
}
