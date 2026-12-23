//! Read-only Streamable HTTP subset, bounded JSON or SSE responses. Every invocation
//! discovers the live schema in a fresh session. Never spawn server processes.
use super::*;
use reqwest::header::HeaderValue;

const VERSION: &str = "2025-06-18";

// Stop at the matching response. Servers can keep an SSE connection open
// indefinitely and interleave progress updates or keepalive comments.
async fn stream_response(mut response: reqwest::Response, id: u32) -> Result<Value> {
    if !response.status().is_success() {
        return Err("service_rejected");
    }
    let mut line = Vec::new();
    let mut data = Vec::new();
    let mut remaining = 256 * 1024usize;
    let mut cr = false;
    while let Some(chunk) = response.chunk().await.map_err(|_| "service_unavailable")? {
        for byte in chunk {
            remaining = remaining.checked_sub(1).ok_or("response_too_large")?;
            let skip = cr && byte == b'\n';
            cr = byte == b'\r';
            if skip {
                continue;
            }
            if !cr && byte != b'\n' {
                line.push(byte);
                continue;
            }
            if line.is_empty() && !data.is_empty() {
                // MCP servers can prime a resumable stream with an empty event.
                if data.iter().all(u8::is_ascii_whitespace) {
                    data.clear();
                    continue;
                }
                let frame: Value =
                    serde_json::from_slice(&data).map_err(|_| "mcp_invalid_response")?;
                if frame["id"] == id && frame.get("method").is_none() {
                    return Ok(frame);
                }
                data.clear();
            } else if let Some(value) = line.strip_prefix(b"data:") {
                data.extend_from_slice(value.strip_prefix(b" ").unwrap_or(value));
                data.push(b'\n');
            }
            line.clear();
        }
    }
    Err("mcp_invalid_response")
}

struct Session<'a> {
    version: String,
    remote: &'a Remote<'a>,
    id: Option<HeaderValue>,
}
impl Session<'_> {
    fn headers(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let mut request = request.header("MCP-Protocol-Version", &self.version);
        if let Some(id) = &self.id {
            request = request.header("Mcp-Session-Id", id)
        }
        request
    }
    async fn rpc(&mut self, id: u32, method: &str, params: Value) -> Result<Value> {
        let mut request = self
            .remote
            .post()
            .header("Accept", "application/json, text/event-stream");
        if id != 1 {
            request = self.headers(request)
        }
        let mut body = json!({"jsonrpc":"2.0","method":method,"params":params});
        if id != 0 {
            body["id"] = json!(id)
        }
        let response = request
            .json(&body)
            .send()
            .await
            .map_err(|_| "mcp_unavailable")?;
        if id == 0 {
            return if response.status().is_success() {
                Ok(Value::Null)
            } else {
                Err("mcp_rejected")
            };
        }
        if id == 1 {
            self.id = response.headers().get("Mcp-Session-Id").cloned();
        }
        let frame = if response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| {
                v.split(';')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .eq_ignore_ascii_case("text/event-stream")
            }) {
            stream_response(response, id).await?
        } else {
            bounded(response).await?
        };
        if frame["jsonrpc"] != "2.0"
            || frame["id"] != id
            || !frame["result"].is_object()
            || frame.get("error").is_some()
        {
            return Err("mcp_invalid_response");
        }
        Ok(frame["result"].clone())
    }
    async fn perform(&mut self, t: &Tools, tool: &str, args: &Value) -> Result<Value> {
        let name = args["name"].as_str();
        if name.is_some_and(|n| !t.mcp_tools.iter().any(|a| a == n)) {
            return Err("mcp_not_allowed");
        }
        let init=self.rpc(1,"initialize",json!({"protocolVersion":VERSION,"capabilities":{},"clientInfo":{"name":"chatd","version":env!("CARGO_PKG_VERSION")}})).await?;
        if !matches!(
            init["protocolVersion"].as_str(),
            Some(VERSION | "2025-03-26" | "2025-11-25")
        ) || !init["capabilities"]["tools"].is_object()
        {
            return Err("mcp_unsupported");
        }
        self.version = init["protocolVersion"].as_str().unwrap().to_owned();
        self.rpc(0, "notifications/initialized", json!({})).await?;
        let mut params = json!({});
        let mut names = Vec::new();
        let mut truncated = true;
        for id in 2..=5 {
            let list = self.rpc(id, "tools/list", params).await?;
            for spec in list["tools"].as_array().ok_or("mcp_missing_tools")? {
                let Some(n) = spec["name"].as_str() else {
                    continue;
                };
                let read_only = spec["annotations"]["readOnlyHint"].as_bool();
                let destructive = spec["annotations"]["destructiveHint"].as_bool() == Some(true);
                let allowed_readonly = if t.mcp_require_readonly_hint {
                    read_only == Some(true)
                } else {
                    read_only != Some(false)
                };
                if !t.mcp_tools.iter().any(|a| a == n) || !allowed_readonly || destructive {
                    continue;
                }
                if name == Some(n) {
                    if tool == "mcp_list" {
                        return Ok(
                            json!({"name":n,"description":spec["description"],"input_schema":spec["inputSchema"]}),
                        );
                    }
                    let result = self
                        .rpc(
                            6,
                            "tools/call",
                            json!({"name":n,"arguments":args["arguments"]}),
                        )
                        .await?;
                    if result["isError"] == true {
                        return Err("mcp_tool_error");
                    }
                    let text = result["content"]
                        .as_array()
                        .ok_or("mcp_missing_content")?
                        .iter()
                        .filter(|p| p["type"] == "text")
                        .filter_map(|p| p["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    return if text.is_empty() {
                        Err("mcp_text_required")
                    } else {
                        Ok(excerpt(&text))
                    };
                }
                if !names.iter().any(|name| name == n) {
                    names.push(n.to_owned())
                }
            }
            let Some(cursor) = list["nextCursor"].as_str() else {
                truncated = false;
                break;
            };
            params = json!({"cursor":cursor});
        }
        if name.is_some() || tool != "mcp_list" {
            return Err("mcp_unavailable_or_not_read_only");
        }
        Ok(json!({"names":names,"truncated":truncated}))
    }
}

pub(super) async fn run(remote: &Remote<'_>, t: &Tools, tool: &str, args: &Value) -> Result<Value> {
    let mut session = Session {
        remote,
        id: None,
        version: VERSION.into(),
    };
    let result = session.perform(t, tool, args).await;
    if session.id.is_some() {
        let req = session.headers(remote.delete());
        let _ = tokio::time::timeout(Duration::from_millis(800), req.send()).await;
    }
    result
}
