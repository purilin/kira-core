use chat_core::model::ModelStep;
use rig_core::serde_json::{self, Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout},
};

const MAX_FRAME_BYTES: usize = 1024 * 1024;
const MAX_TEXT_BYTES: usize = 256 * 1024;
const AUTH_REQUIRED: &str =
    "Google ACP authentication required; sign in or update the Gemini API key in the admin console";

pub(super) struct Client {
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    frame: Vec<u8>,
    next_id: u64,
    images: Option<bool>,
    sessions: std::collections::HashSet<String>,
    image_tool: Option<ImageTool>,
}

struct ImageTool {
    image_name: String,
    reference: Option<String>,
    reference_seen: bool,
    id: Option<String>,
    completed: bool,
}

impl ImageTool {
    fn observe(&mut self, update: &Value) -> Result<(), String> {
        let id = update["toolCallId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or("Antigravity image tool ID is missing")?;
        if self.id.as_deref().is_some_and(|current| id != current) {
            return Err("Antigravity attempted multiple tool calls for one image".into());
        }
        let name = update["name"].as_str().filter(|s| !s.is_empty());
        if name.is_some_and(|n| n != "generate_image") {
            return Err("Antigravity attempted a tool outside image generation".into());
        }

        // AGY 1.5.27 mirrors PascalCase fields into both objects. Check every
        // reported alias, so one valid field cannot mask a conflicting path.
        let mut named = false;
        let mut confirmed = false;
        for args in [&update["rawInput"], &update["args"]] {
            for key in ["ImageName", "image_name", "imageName"] {
                if args[key].is_null() {
                    continue;
                }
                if args[key].as_str() != Some(&self.image_name) {
                    return Err("Antigravity image tool requested unexpected arguments".into());
                }
                named = true;
            }
            for key in ["ImagePaths", "image_paths", "imagePaths"] {
                if args[key].is_null() {
                    continue;
                }
                if args[key] != json!(self.reference.as_slice()) {
                    return Err("Antigravity image tool requested unexpected arguments".into());
                }
                confirmed = true;
            }
        }
        if self.id.is_none() {
            let title = update["title"]
                .as_str()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if name.is_none() && !named && !title.contains("image") {
                return Err("Antigravity attempted a tool outside image generation".into());
            }
            self.id = Some(id.to_owned());
        }
        // A completion-only update need not repeat arguments from tool_call.
        self.reference_seen |= confirmed;
        if update["status"] == "completed" {
            self.completed = true;
        }
        Ok(())
    }
}

impl Client {
    pub(super) fn new(child: &mut Child) -> Result<Self, String> {
        Ok(Self {
            input: child.stdin.take().ok_or("Google ACP stdin unavailable")?,
            output: BufReader::new(child.stdout.take().ok_or("Google ACP stdout unavailable")?),
            frame: Vec::new(),
            next_id: 0,
            images: None,
            sessions: Default::default(),
            image_tool: None,
        })
    }

    pub(super) async fn draw(
        &mut self,
        cwd: &str,
        prompt: Value,
        has_api_key: bool,
        model: &str,
        image_name: &str,
        reference: Option<String>,
    ) -> Result<String, String> {
        let (id, _) = self.model_session(cwd, has_api_key, false, model).await?;
        self.image_tool = Some(ImageTool {
            image_name: image_name.into(),
            reference,
            reference_seen: false,
            id: None,
            completed: false,
        });
        self.request(
            "session/prompt",
            json!({"sessionId":id,"prompt":[prompt]}),
            Some(&id),
            &mut ModelStep::default(),
        )
        .await?;
        if !self.image_tool.as_ref().is_some_and(|tool| tool.completed) {
            return Err("Antigravity did not complete its image tool".into());
        }
        if self
            .image_tool
            .as_ref()
            .is_some_and(|tool| tool.reference.is_some() && !tool.reference_seen)
        {
            return Err("Antigravity did not confirm the reference image".into());
        }
        Ok(id)
    }

    pub(super) async fn session(
        &mut self,
        cwd: &str,
        has_api_key: bool,
        wants_image: bool,
    ) -> Result<Value, String> {
        let mut step = ModelStep::default();
        if self.images.is_none() {
            let initialized = self
                .request(
                    "initialize",
                    json!({"protocolVersion":1,"clientCapabilities":{}}),
                    None,
                    &mut step,
                )
                .await?;
            if initialized["protocolVersion"] != 1 {
                return Err("Google ACP requires protocol version 1".into());
            }
            self.images =
                Some(initialized["agentCapabilities"]["promptCapabilities"]["image"] == true);
        }
        if wants_image && self.images != Some(true) {
            return Err("Google ACP agent did not advertise image support".into());
        }
        let params = json!({"cwd":cwd,"mcpServers":[]});
        let mut session = self
            .request("session/new", params.clone(), None, &mut step)
            .await;
        if has_api_key
            && session
                .as_ref()
                .err()
                .is_some_and(|error| error == AUTH_REQUIRED)
        {
            self.request(
                "authenticate",
                json!({"methodId":"gemini-api-key"}),
                None,
                &mut step,
            )
            .await?;
            session = self.request("session/new", params, None, &mut step).await;
        }
        session
    }

    pub(super) async fn model_session(
        &mut self,
        cwd: &str,
        has_api_key: bool,
        wants_image: bool,
        model: &str,
    ) -> Result<(String, Value), String> {
        let mut session = self.session(cwd, has_api_key, wants_image).await?;
        let id = session["sessionId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or("Google ACP session ID missing")?
            .to_owned();
        if !self.sessions.insert(id.clone()) {
            return Err("Google ACP reused a session ID".into());
        }
        if !matches!(model, "" | "auto" | "flash" | "pro") {
            let option = model_option(&session).ok_or(
                "Google ACP did not expose a session model option. Choose auto or update agy.",
            )?;
            if option["currentValue"].as_str() != Some(model) {
                session = self.set_option(&id, option, model).await?;
            }
        }
        Ok((id, session))
    }

    async fn set_option(&mut self, id: &str, option: &Value, value: &str) -> Result<Value, String> {
        let config_id = option["id"]
            .as_str()
            .ok_or("Google ACP option ID missing")?;
        let updated = self
            .request(
                "session/set_config_option",
                json!({"sessionId":id,"configId":config_id,"value":value}),
                Some(id),
                &mut ModelStep::default(),
            )
            .await?;
        let confirmed = updated["configOptions"].as_array().is_some_and(|options| {
            options
                .iter()
                .any(|item| item["id"] == config_id && item["currentValue"] == value)
        });
        if !confirmed {
            return Err(format!(
                "Google ACP did not confirm the selected value for {config_id}"
            ));
        }
        Ok(updated)
    }

    pub(super) async fn prompt(
        &mut self,
        cwd: &str,
        prompt: Vec<Value>,
        has_api_key: bool,
        model: &str,
        thinking_level: Option<&str>,
    ) -> Result<ModelStep, String> {
        let (id, session) = self
            .model_session(
                cwd,
                has_api_key,
                prompt.iter().any(|part| part["type"] == "image"),
                model,
            )
            .await?;
        if let Some(level) = thinking_level {
            match thinking_option(&session) {
                Some(option) if option["currentValue"] == level => {}
                Some(option) if select_entries(option).any(|item| item["value"] == level) => {
                    self.set_option(&id, option, level).await?;
                }
                _ => tracing::warn!(
                    event = "model.acp_thinking_level_unavailable",
                    model,
                    requested = level,
                    "using the current ACP thinking level"
                ),
            }
        }
        let mut step = ModelStep::default();
        let result = self
            .request(
                "session/prompt",
                json!({"sessionId":id,"prompt":prompt}),
                Some(&id),
                &mut step,
            )
            .await?;
        step.incomplete = match result["stopReason"].as_str() {
            Some("end_turn") => false,
            Some("max_tokens" | "max_turn_requests" | "refusal" | "cancelled") => true,
            _ => return Err("Google ACP returned an unknown stop reason".into()),
        };
        step.input_tokens = result["usage"]["inputTokens"].as_u64();
        step.output_tokens = result["usage"]["outputTokens"].as_u64();
        Ok(step)
    }

    async fn request(
        &mut self,
        method: &str,
        params: Value,
        session: Option<&str>,
        step: &mut ModelStep,
    ) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        self.write(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await?;
        loop {
            let message = self.read().await?;
            if let Some(incoming) = message["method"].as_str() {
                self.handle_incoming(&message, incoming, session, step)
                    .await?;
            } else if message["id"] == id {
                if let Some(error) = message.get("error") {
                    let code = error["code"].as_i64().unwrap_or_default();
                    if code == -32000 {
                        return Err(AUTH_REQUIRED.into());
                    }
                    return Err(format!("Google ACP {method} failed (RPC {code})"));
                }
                return message
                    .get("result")
                    .cloned()
                    .ok_or_else(|| format!("Google ACP {method} response had no result"));
            }
        }
    }

    async fn handle_incoming(
        &mut self,
        message: &Value,
        method: &str,
        session: Option<&str>,
        step: &mut ModelStep,
    ) -> Result<(), String> {
        if let Some(id) = message.get("id") {
            let reply = if method == "session/request_permission" {
                json!({"jsonrpc":"2.0","id":id,"result":{"outcome":{"outcome":"cancelled"}}})
            } else {
                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Client method unavailable"}})
            };
            return self.write(reply).await;
        }
        let params = &message["params"];
        if method != "session/update"
            || session.is_none()
            || params["sessionId"].as_str() != session
        {
            return Ok(());
        }
        let update = &params["update"];
        match update["sessionUpdate"].as_str() {
            Some("agent_message_chunk") if update["content"]["type"] == "text" => {
                if let Some(text) = update["content"]["text"].as_str() {
                    if step.text.len() + text.len() > MAX_TEXT_BYTES {
                        return Err("Google ACP response text exceeded limit".into());
                    }
                    step.text.push_str(text);
                }
            }
            Some("tool_call" | "tool_call_update") => {
                let Some(tool) = &mut self.image_tool else {
                    return Err("Google ACP attempted to use an Antigravity tool".into());
                };
                tool.observe(update)?;
            }
            _ => {}
        }
        Ok(())
    }

    async fn read(&mut self) -> Result<Value, String> {
        self.frame.clear();
        let size = (&mut self.output)
            .take(MAX_FRAME_BYTES as u64)
            .read_until(b'\n', &mut self.frame)
            .await
            .map_err(|_| "Google ACP stdout read failed")?;
        if size == 0 {
            return Err("Google ACP exited before completing its response".into());
        }
        if self.frame.last() != Some(&b'\n') {
            return Err("Google ACP returned an oversized or unterminated frame".into());
        }
        serde_json::from_slice(&self.frame)
            .map_err(|_| "Google ACP returned an invalid JSON frame".into())
    }

    async fn write(&mut self, message: Value) -> Result<(), String> {
        let mut frame =
            serde_json::to_vec(&message).map_err(|_| "Google ACP request encoding failed")?;
        frame.push(b'\n');
        self.input
            .write_all(&frame)
            .await
            .map_err(|_| "Google ACP stdin write failed".into())
    }
}

pub(super) fn model_option(session: &Value) -> Option<&Value> {
    session["configOptions"].as_array()?.iter().find(|option| {
        option["type"] == "select" && (option["category"] == "model" || option["id"] == "model")
    })
}

pub(super) fn thinking_option(session: &Value) -> Option<&Value> {
    let options = session["configOptions"].as_array()?;
    let mut selects = options.iter().filter(|option| option["type"] == "select");
    selects
        .clone()
        .find(|option| option["category"] == "thought_level")
        .or_else(|| {
            selects.find(|option| {
                matches!(
                    option["id"].as_str(),
                    Some("thought_level" | "thinking_level" | "reasoning_effort" | "effort")
                )
            })
        })
}

pub(super) fn select_entries(option: &Value) -> impl Iterator<Item = &Value> {
    option["options"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|entry| {
            entry["options"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_else(|| std::slice::from_ref(entry))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_reference_confirmation_checks_both_copies_and_partial_updates() {
        let tool = || ImageTool {
            image_name: "kira_test".into(),
            reference: Some("/input/reference.png".into()),
            reference_seen: false,
            id: None,
            completed: false,
        };
        // AGY 1.5.27 reports these arguments in both fields on session/update.
        let args = json!({"AspectRatio":"1:1","ImageName":"kira_test",
            "ImagePaths":["/input/reference.png"],"Prompt":"Change blue to green"});
        let update = json!({"toolCallId":"draw","name":"generate_image","status":"in_progress",
            "title":"Run generate_image","args":args,"rawInput":args});
        for field in ["rawInput", "args"] {
            let mut single = update.clone();
            single.as_object_mut().unwrap().remove(field);
            let mut observed = tool();
            observed.observe(&single).unwrap();
            observed
                .observe(&json!({"toolCallId":"draw","status":"completed"}))
                .unwrap();
            assert!(observed.reference_seen && observed.completed);

            for conflict in [
                json!({"ImagePaths":["/wrong.png"]}),
                json!({"ImageName":"wrong"}),
                json!({"imagePaths":[]}),
                json!({"image_paths":["/input/reference.png","/extra.png"]}),
            ] {
                let mut invalid = update.clone();
                invalid[field] = conflict;
                assert!(tool().observe(&invalid).is_err());
            }
        }
        let mut observed = tool();
        observed.observe(&update).unwrap();
        assert!(observed.reference_seen);
        assert!(
            observed
                .observe(&json!({"toolCallId":"other","status":"completed"}))
                .is_err()
        );
        let mut other = update;
        other["name"] = json!("different_tool");
        assert!(tool().observe(&other).is_err());
    }
}
