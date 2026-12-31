use chat_core::model::ModelStep;
use rig_core::serde_json::{self, Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout},
};

pub(super) const ANTIGRAVITY_TOOL_ERROR: &str = "Google ACP attempted to use an Antigravity tool";
const MAX_FRAME_BYTES: usize = 1024 * 1024;
const MAX_TEXT_BYTES: usize = 256 * 1024;
const AUTH_REQUIRED: &str =
    "Google ACP authentication required; sign in or update the Gemini API key in the admin console";

pub(super) struct Client {
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    stderr_tail: std::sync::Arc<std::sync::Mutex<String>>,
    frame: Vec<u8>,
    next_id: u64,
    images: Option<bool>,
    sessions: std::collections::HashSet<String>,
    image_tool: Option<ImageTool>,
}

struct ImageCall<'a> {
    id: &'a str,
    matches_request: bool,
    confirmed: bool,
}

struct ImageTool {
    permission_granted: bool,
    observed_request: bool,
    image_name: String,
    references: Vec<String>,
    reference_seen: bool,
    id: Option<String>,
    completed: bool,
}

pub(super) fn image_extension(ext: &str) -> bool {
    ["png", "jpeg", "jpg", "webp", "gif"]
        .iter()
        .any(|e| ext.eq_ignore_ascii_case(e))
}

impl ImageTool {
    fn matches_name(&self, name: &str) -> bool {
        name == self.image_name
            || name
                .rsplit_once('.')
                .is_some_and(|(base, ext)| base == self.image_name && image_extension(ext))
    }

    fn is_staged_reference_relative(relative: &str) -> bool {
        let Some(file) = relative.strip_prefix("input/") else {
            return false;
        };
        if file.contains(['/', '\\']) {
            return false;
        }
        let Some((stem, ext)) = file.rsplit_once('.') else {
            return false;
        };
        if !image_extension(ext) {
            return false;
        }
        stem == "reference"
            || stem
                .strip_prefix("reference_")
                .is_some_and(|idx| !idx.is_empty() && idx.bytes().all(|b| b.is_ascii_digit()))
    }

    fn matches_paths(&self, paths: &Value) -> bool {
        if self.references.is_empty() {
            return paths == &json!([]);
        }
        let Some(items) = paths.as_array() else {
            return false;
        };
        if items.len() != self.references.len() {
            return false;
        }
        items.iter().zip(&self.references).all(|(item, expected)| {
            let Some(path) = item.as_str() else {
                return false;
            };
            let relative = path.strip_prefix("./").unwrap_or(path);
            path == expected
                || (Self::is_staged_reference_relative(relative)
                    && std::path::Path::new(expected).ends_with(relative))
        })
    }

    // Creative fields can change. Only authorize this drawing and its staged
    // input. A permission request alone never proves execution.
    fn allow_once(&mut self, params: &Value) -> Option<Value> {
        let call = &params["toolCall"];
        if self.permission_granted
            || self.completed
            || !matches!(
                call["status"].as_str(),
                None | Some("pending" | "in_progress")
            )
        {
            return None;
        }
        let checked = self.checked_call(call).ok()?;
        // ACP permission frames can be partial updates. A complete earlier
        // tool_call for this same ID is sufficient, but conflicts still fail.
        if !checked.matches_request && !self.observed_request {
            return None;
        }
        let options = params["options"].as_array()?;
        let option = options.iter().find(|o| o["kind"] == "allow_once")?;
        let id = option["optionId"].as_str()?;
        if id.is_empty() || options.iter().filter(|o| o["optionId"] == id).count() != 1 {
            return None;
        }
        self.id = Some(checked.id.to_owned());
        self.permission_granted = true;
        Some(json!({"outcome":"selected","optionId":id}))
    }

    fn checked_call<'a>(&self, update: &'a Value) -> Result<ImageCall<'a>, String> {
        if matches!(update["status"].as_str(), Some("failed" | "cancelled")) {
            return Err("Antigravity image tool failed or was cancelled".into());
        }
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
            if !args.is_null() && !args.is_object() {
                return Err("Antigravity image tool requested unexpected arguments".into());
            }
            for key in ["ImageName", "image_name", "imageName"] {
                if args[key].is_null() {
                    continue;
                }
                if !args[key].as_str().is_some_and(|v| self.matches_name(v)) {
                    return Err("Antigravity image tool requested unexpected arguments".into());
                }
                named = true;
            }
            for key in ["ImagePaths", "image_paths", "imagePaths"] {
                if args[key].is_null() {
                    continue;
                }
                if !self.matches_paths(&args[key]) {
                    return Err("Antigravity image tool requested unexpected arguments".into());
                }
                confirmed = true;
            }
        }
        let title = update["title"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if self.id.is_none() && name.is_none() && !named && !title.contains("image") {
            return Err("Antigravity attempted a tool outside image generation".into());
        }
        let drawing = name.is_some()
            || matches!(
                title.as_str(),
                "generate_image" | "run generate_image" | "generate image" | "generating image"
            );
        Ok(ImageCall {
            id,
            matches_request: drawing && named && (self.references.is_empty() || confirmed),
            confirmed,
        })
    }

    fn observe(&mut self, update: &Value) -> Result<(), String> {
        let call = self.checked_call(update)?;
        self.id.get_or_insert_with(|| call.id.to_owned());
        // A completion-only update need not repeat arguments from tool_call.
        self.observed_request |= call.matches_request;
        self.reference_seen |= call.confirmed;
        if update["status"] == "completed" {
            self.completed = true;
        }
        Ok(())
    }
}

// Convert known provider errors into the same backoff signals as Rig.
// Never pass through raw ACP errors: they can include private prompt fragments.
fn provider_status(error: &Value) -> Option<i64> {
    for info in [&error["data"]["error"], &error["data"], error] {
        if let Some(n @ (429 | 500..=599)) = info["code"].as_i64() {
            return Some(n);
        }
        let message = info["message"].as_str().unwrap_or_default();
        let status = info["status"].as_str().unwrap_or_default();
        if status == "RESOURCE_EXHAUSTED"
            || message.contains("RESOURCE_EXHAUSTED")
            || message.contains("429 Too Many Requests")
        {
            return Some(429);
        }
        if matches!(status, "UNAVAILABLE" | "INTERNAL" | "DEADLINE_EXCEEDED") {
            return Some(503);
        }
        for code in [429, 500, 502, 503, 504] {
            if message.contains(&format!("HTTP {code}")) {
                return Some(code);
            }
        }
    }
    None
}

#[test]
fn acp_provider_failure_signals() {
    assert_eq!(
        provider_status(&json!({"code":-32603,"message":"RESOURCE_EXHAUSTED"})),
        Some(429)
    );
    assert_eq!(
        provider_status(&json!({"data":{"error":{"code":503}}})),
        Some(503)
    );
    assert_eq!(
        provider_status(&json!({"code":-32602,"message":"invalid params"})),
        None
    );
}

impl Client {
    pub(super) fn new(child: &mut Child) -> Result<Self, String> {
        let stderr_tail = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        if let Some(mut stderr) = child.stderr.take() {
            let buf = stderr_tail.clone();
            tokio::spawn(async move {
                let mut chunk = [0u8; 1024];
                while let Ok(n) = stderr.read(&mut chunk).await {
                    if n == 0 {
                        break;
                    }
                    let text = String::from_utf8_lossy(&chunk[..n]);
                    if let Ok(mut guard) = buf.lock() {
                        guard.push_str(&text);
                        if guard.len() > 4096 {
                            let trim = guard.len() - 4096;
                            let mut idx = trim;
                            while idx < guard.len() && !guard.is_char_boundary(idx) {
                                idx += 1;
                            }
                            guard.drain(..idx);
                        }
                    }
                }
            });
        }
        Ok(Self {
            input: child.stdin.take().ok_or("Google ACP stdin unavailable")?,
            output: BufReader::new(child.stdout.take().ok_or("Google ACP stdout unavailable")?),
            stderr_tail,
            frame: Vec::new(),
            next_id: 0,
            images: None,
            sessions: Default::default(),
            image_tool: None,
        })
    }

    fn with_stderr(&self, base: &str) -> String {
        let tail = self
            .stderr_tail
            .lock()
            .ok()
            .map(|s| s.trim().to_owned())
            .unwrap_or_default();
        if tail.is_empty() {
            base.to_owned()
        } else {
            let clipped: String = tail.chars().rev().take(400).collect::<String>().chars().rev().collect();
            format!("{base} (stderr: {clipped})")
        }
    }

    pub(super) async fn draw(
        &mut self,
        cwd: &str,
        prompt: Value,
        has_api_key: bool,
        model: &str,
        image_name: &str,
        references: Vec<String>,
    ) -> Result<String, String> {
        let (id, _) = self.model_session(cwd, has_api_key, false, model).await?;
        self.image_tool = Some(ImageTool {
            permission_granted: false,
            observed_request: false,
            image_name: image_name.into(),
            references,
            reference_seen: false,
            id: None,
            completed: false,
        });
        let stop = self
            .request(
                "session/prompt",
                json!({"sessionId":id,"prompt":[super::text_part(&prompt.to_string())]}),
                Some(&id),
                &mut ModelStep::default(),
            )
            .await?;
        if stop["stopReason"] != "end_turn" {
            return Err("Antigravity drawing stopped before completion".into());
        }
        if !self.image_tool.as_ref().is_some_and(|tool| tool.completed) {
            return Err("Antigravity did not complete its image tool".into());
        }
        if self
            .image_tool
            .as_ref()
            .is_some_and(|tool| !tool.references.is_empty() && !tool.reference_seen)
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
                    if let Some(status) = provider_status(error) {
                        return Err(format!("Google ACP {method} failed (HTTP {status})"));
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
                let params = &message["params"];
                let outcome = self
                    .image_tool
                    .as_mut()
                    .filter(|_| session.is_some() && params["sessionId"].as_str() == session)
                    .and_then(|tool| tool.allow_once(params))
                    .unwrap_or_else(|| {
                        tracing::warn!(
                            event = "model.acp_permission_denied",
                            drawing = self.image_tool.is_some()
                        );
                        json!({"outcome":"cancelled"})
                    });
                json!({"jsonrpc":"2.0","id":id,"result":{"outcome":outcome}})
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
                    return Err(ANTIGRAVITY_TOOL_ERROR.into());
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
            return Err(self.with_stderr("Google ACP exited before completing its response"));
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
            permission_granted: false,
            observed_request: false,
            image_name: "kira_test".into(),
            references: vec!["/input/reference.png".into()],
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
        let mut permission = json!({"toolCall":{"toolCallId":"draw","name":"generate_image",
             "rawInput":{"ImageName":"kira_test.PNG","ImagePaths":["./input/reference.png"],"Prompt":"edit","AspectRatio":"1:1"}},
             "options":[{"kind":"allow_once","optionId":"yes"}]});
        let mut partial = permission.clone();
        partial["toolCall"] = json!({"toolCallId":"draw"});
        assert!(tool().allow_once(&partial).is_none());
        let mut prior = tool();
        prior.observe(&update).unwrap();
        partial["toolCall"]["args"] = json!({"ImagePaths":["unexpected.png"]});
        assert!(prior.allow_once(&partial).is_none());
        partial["toolCall"]["args"] = Value::Null;
        assert!(prior.allow_once(&partial).is_some());
        let mut variant = permission.clone();
        variant["toolCall"] = json!({"toolCallId":"draw","title":"Run generate_image","rawInput":{
            "image_name":"kira_test.png","image_paths":["input/reference.png"],"prompt":"An expanded prompt!",
            "aspect_ratio":"4:3","Style":"soft","Resolution":"1K"}});
        assert!(tool().allow_once(&variant).is_some());
        variant["toolCall"]["args"] =
            json!({"imageName":"kira_test","imagePaths":["input/reference.png"]});
        assert!(tool().allow_once(&variant).is_some());
        variant["toolCall"]["args"]["imagePaths"] = json!(["other.png"]);
        assert!(tool().allow_once(&variant).is_none());
        variant["toolCall"]["args"] = Value::Null;
        variant["toolCall"]["title"] = json!("Execute shell command");
        assert!(tool().allow_once(&variant).is_none());
        variant["toolCall"]["title"] = json!("generate_image");
        variant["toolCall"]["rawInput"]
            .as_object_mut()
            .unwrap()
            .remove("image_paths");
        assert!(tool().allow_once(&variant).is_none());
        let mut grant = tool();
        assert_eq!(grant.allow_once(&permission).unwrap()["optionId"], "yes");
        assert!(!grant.reference_seen);
        assert!(grant.allow_once(&permission).is_none());
        grant.observe(&permission["toolCall"]).unwrap();
        assert!(grant.reference_seen);
        assert!(
            grant
                .observe(&json!({"toolCallId":"draw","status":"failed"}))
                .is_err()
        );
        permission["toolCall"]["name"] = json!("shell");
        assert!(tool().allow_once(&permission).is_none());
        permission["toolCall"]["name"] = json!("generate_image");
        permission["toolCall"]["rawInput"]["ImagePaths"] = json!(["../input/reference.png"]);
        assert!(tool().allow_once(&permission).is_none());
        let mut other = update;
        other["name"] = json!("different_tool");
        assert!(tool().observe(&other).is_err());

        let multi = ImageTool {
            permission_granted: false,
            observed_request: false,
            image_name: "kira_multi".into(),
            references: vec![
                "/tmp/work/input/reference_0.png".into(),
                "/tmp/work/input/reference_1.jpg".into(),
            ],
            reference_seen: false,
            id: None,
            completed: false,
        };
        assert!(multi.matches_paths(&json!(["input/reference_0.png", "input/reference_1.jpg"])));
        assert!(multi.matches_paths(&json!(["./input/reference_0.png", "/tmp/work/input/reference_1.jpg"])));
        assert!(!multi.matches_paths(&json!(["input/reference_1.jpg", "input/reference_0.png"])));
        assert!(!multi.matches_paths(&json!(["input/reference_0.png", "input/reference_0.png"])));
        assert!(!multi.matches_paths(&json!(["input/../reference_0.png", "input/reference_1.jpg"])));
        assert!(!multi.matches_paths(&json!(["input/reference_0.png"])));
    }
}
