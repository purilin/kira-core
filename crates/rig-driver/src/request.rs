//! Encode a core model request as Rig messages and tool definitions.

use chat_core::{
    media::{ImageMime, InputPart},
    model::ModelRequest,
};
use rig_core::{
    completion::{CompletionRequest, request::ToolDefinition},
    message::{
        AssistantContent, AssistantMessage, CallId, ImageMediaType, Message, ToolName, UserContent,
    },
};

fn user_message(request: &ModelRequest<'_>) -> Message {
    let Some(parts) = request.media_input else {
        return Message::user(request.text_context().to_string());
    };
    if parts.iter().all(|part| matches!(part, InputPart::Text(_))) {
        let text = parts
            .iter()
            .filter_map(|part| match part {
                InputPart::Text(text) => Some(text.as_str()),
                InputPart::Image { .. } => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        return Message::user(text);
    }
    Message::User {
        content: parts
            .iter()
            .map(|part| match part {
                InputPart::Text(text) => UserContent::text(text),
                InputPart::Image { mime, bytes } => {
                    let media_type = match mime {
                        ImageMime::Png => ImageMediaType::PNG,
                        ImageMime::Jpeg => ImageMediaType::JPEG,
                    };
                    UserContent::image_raw(bytes.clone(), Some(media_type), None)
                }
            })
            .collect(),
    }
}

pub(super) fn completion(
    request: &ModelRequest<'_>,
    preamble: &str,
    max_output_tokens: u64,
) -> Result<CompletionRequest, String> {
    let mut completion = CompletionRequest::new(user_message(request))
        .preamble(preamble)
        .max_tokens(max_output_tokens);
    completion = add_tools(completion, request.tools)?;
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

pub(super) fn add_tools(
    mut completion: CompletionRequest,
    tools: &[chat_core::catalog::OfferedTool],
) -> Result<CompletionRequest, String> {
    for tool in tools {
        let name = ToolName::new(tool.name.clone()).map_err(|_| "invalid offered tool name")?;
        completion = completion.tool(ToolDefinition::new(
            name,
            tool.description.clone(),
            tool.schema.clone(),
        ));
    }
    Ok(completion)
}
