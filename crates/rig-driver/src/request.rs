//! Encode a core model request as Rig messages and tool definitions.

use chat_core::model::ModelRequest;
use rig_core::{
    completion::{CompletionRequest, request::ToolDefinition},
    message::{AssistantContent, AssistantMessage, CallId, Message, ToolName},
};

pub(super) fn completion(
    request: &ModelRequest<'_>,
    preamble: &str,
) -> Result<CompletionRequest, String> {
    let mut completion = CompletionRequest::new(request.text_context().to_string())
        .preamble(preamble)
        .max_tokens(1024);
    for tool in request.tools {
        let name = ToolName::new(tool.name.clone()).map_err(|_| "invalid offered tool name")?;
        completion = completion.tool(ToolDefinition::new(
            name,
            tool.description.clone(),
            tool.schema.clone(),
        ));
    }
    for exchange in request.exchanges {
        let mut calls = Vec::new();
        let mut results = Vec::new();
        for (call, result) in exchange.calls.iter().zip(&exchange.results) {
            let id = call.id.as_deref().ok_or("missing tool call id")?;
            let name = ToolName::new(call.name.clone()).map_err(|_| "invalid tool call name")?;
            calls.push(AssistantContent::tool_call(
                id,
                name.clone(),
                call.arguments
                    .clone()
                    .unwrap_or_else(|| rig_core::serde_json::json!({})),
            ));
            results.push(std::sync::Arc::new(Message::tool_result(
                CallId::from_wire(id),
                name,
                result.to_string(),
            )));
        }
        completion
            .chat_history
            .push(std::sync::Arc::new(Message::Assistant(
                AssistantMessage::new(calls),
            )));
        completion.chat_history.extend(results);
    }
    Ok(completion)
}
