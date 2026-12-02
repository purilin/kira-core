//! Request and response contract shared by the turn runner and model drivers.

use crate::{
    catalog::{OfferedTool, PlatformActivity},
    context::TurnContext,
    event::Event,
    media::{InputPart, history_content},
};
use serde_json::{Value, json};
use std::future::Future;

pub trait ModelDriver {
    fn supports_images(&self) -> bool {
        false
    }

    fn step(&self, event: &Event) -> impl Future<Output = Result<ModelStep, String>> + Send;

    fn step_with_context(
        &self,
        context: &TurnContext<'_>,
    ) -> impl Future<Output = Result<ModelStep, String>> + Send {
        self.step(context.trigger)
    }
    fn complete(
        &self,
        request: &ModelRequest<'_>,
    ) -> impl Future<Output = Result<ModelStep, String>> + Send {
        self.step_with_context(request.context)
    }
}

#[derive(Default)]
pub struct ModelStep {
    pub text: String,
    pub calls: Vec<RequestedCall>,
    pub incomplete: bool,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

#[derive(Clone)]
pub struct RequestedCall {
    pub id: Option<String>,
    pub name: String,
    pub arguments: Option<serde_json::Value>,
}

pub struct ToolExchange {
    pub calls: Vec<RequestedCall>,
    pub results: Vec<Value>,
}

pub struct ModelRequest<'a> {
    pub context: &'a TurnContext<'a>,
    pub media_input: Option<&'a [InputPart]>,
    pub tools: &'a [OfferedTool],
    pub exchanges: &'a [ToolExchange],
    pub platforms: &'a [String],
    pub activity: &'a [PlatformActivity],
}

impl ModelRequest<'_> {
    /// Conversation metadata and bounded event content for a model's text input.
    /// The source events remain available in the turn context.
    pub fn text_context(&self) -> Value {
        let unread = self
            .context
            .unread
            .iter()
            .map(event_for_prompt)
            .collect::<Vec<_>>();
        let mut metadata = context_metadata(self.context, self.platforms, self.activity);
        metadata["unread_events"] = json!(unread);
        metadata
    }
}

pub(crate) fn context_metadata(
    context: &TurnContext<'_>,
    platforms: &[String],
    activity: &[PlatformActivity],
) -> Value {
    let history: Vec<_> = context
        .history
        .iter()
        .map(|item| {
            let mut entry = json!(item);
            if item.role == "participant"
                && let Some(content) = item.content.get("content").and_then(history_content)
            {
                entry["content"]["content"] = content;
            }
            entry
        })
        .collect();
    json!({
        "history": history,
        "trigger_event_id": context.trigger.external_event_id,
        "platforms": platforms,
        "platform_activity": activity,
    })
}

pub(crate) fn event_for_prompt(event: &Event) -> Value {
    const MAX_CONTENT_BYTES: usize = 2048;
    const EXCERPT_BYTES: usize = 1400;

    let mut data = json!(event);
    let structured = history_content(&event.content);
    let content = structured.as_ref().unwrap_or(&event.content);
    if content.to_string().len() > MAX_CONTENT_BYTES {
        let excerpt = event.content["text"].as_str().map(|text| {
            let end = text.floor_char_boundary(text.len().min(EXCERPT_BYTES));
            &text[..end]
        });
        data["content"] = json!({"text": excerpt, "truncated": true});
    } else if let Some(structured) = structured {
        data["content"] = structured;
    }
    data
}
