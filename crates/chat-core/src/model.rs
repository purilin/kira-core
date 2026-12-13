//! Request and response contract shared by the turn runner and model drivers.

use crate::{
    catalog::{OfferedTool, PlatformActivity},
    context::TurnContext,
    event::{Event, interaction_description},
    media::{InputPart, history_content_at},
};
use serde_json::{Value, json};
use std::future::Future;

pub trait ModelDriver {
    fn timezone(&self) -> &str {
        "system"
    }

    fn opens_images_on_demand(&self) -> bool {
        false
    }

    fn supports_images(&self) -> bool {
        false
    }

    /// Drivers can opt in to host-initiated contact. Silence is the default.
    fn contact(
        &self,
        _request: &crate::contact_turn::ContactRequest,
    ) -> impl Future<Output = Result<ModelStep, String>> + Send {
        std::future::ready(Ok(ModelStep::default()))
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
    pub speech_markup: Option<crate::config::SpeechMarkup>,
    pub tools: &'a [OfferedTool],
    pub exchanges: &'a [ToolExchange],
    pub platforms: &'a [String],
    pub activity: &'a [PlatformActivity],
}

pub(crate) const AWAIT_ATTACHMENT_RESULT: &str = "await_attachment_result";
pub(crate) const AWAIT_IMAGE_RESULT: &str = "await_image_result";

impl ModelRequest<'_> {
    /// Shared by the host and the driver when choosing how to deliver a final answer.
    pub fn accepts_plain_reply(&self) -> bool {
        let direct_event = |event: &Event| {
            event.is_conversational_event()
                && event.conversation_options.conversation_kind
                    == Some(crate::event::ConversationKind::Direct)
                && event.actor == self.context.trigger.actor
        };
        direct_event(self.context.trigger)
            && self.context.unread.iter().all(direct_event)
            && !requests_silence(self.context.unread.last().unwrap_or(self.context.trigger))
            && !self.exchanges.iter().any(|step| {
                step.calls.iter().enumerate().any(|(index, call)| {
                    call.name == "attention_watch"
                        || (call.name == "message_send"
                            && !step.results.get(index).is_some_and(|r| {
                                r["status"] == AWAIT_ATTACHMENT_RESULT
                                    || r["status"] == AWAIT_IMAGE_RESULT
                            }))
                })
            })
    }

    /// Conversation metadata and bounded event content for a model's text input.
    /// The source events remain available in the turn context.
    pub fn text_context(&self) -> Value {
        let unread = self
            .context
            .unread
            .iter()
            .map(|event| event_for_prompt(event, self.context.timezone))
            .collect::<Vec<_>>();
        let mut metadata = context_metadata(self.context, self.platforms, self.activity);
        metadata["unread_events"] = json!(unread);
        metadata
    }
}

fn requests_silence(event: &Event) -> bool {
    let parts = event.content["parts"]
        .as_array()
        .into_iter()
        .flatten()
        .take(crate::media::MAX_PARTS_PER_EVENT)
        .filter(|part| part["type"] == "text")
        .filter_map(|part| part["text"].as_str())
        .filter(|text| !text.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let text = if parts.is_empty() {
        event.content["text"].as_str().unwrap_or_default()
    } else {
        &parts
    };
    let text = text.to_ascii_lowercase();
    // Only a standalone final instruction vetoes the plain-text fallback.
    // Quoted phrases, corrections and indirect requests belong to the model.
    let last = text
        .trim_end_matches(|c: char| c.is_whitespace() || "，,。.!！；;～~".contains(c))
        .rsplit(['，', ',', '。', '.', '!', '！', '\n', '；', ';'])
        .next()
        .unwrap_or_default()
        .trim();
    matches!(
        last,
        "不用回"
            | "不用回复"
            | "无需回复"
            | "不必回复"
            | "别回复"
            | "别回"
            | "先别发"
            | "不用了"
            | "算了"
            | "cancel"
            | "never mind"
            | "don't reply"
            | "do not reply"
            | "no need to reply"
    )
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
            if item.role == "participant" {
                if let Some(content) = item.content.get("content").and_then(|raw| {
                    project_content(
                        item.content["kind"].as_str() == Some("interaction"),
                        raw,
                        item.content["source_seq"].as_i64(),
                    )
                }) {
                    entry["content"]["content"] = content;
                }
                if let Some(event) = entry["content"].as_object_mut() {
                    let received = event.remove("received_ms").and_then(|v| v.as_i64());
                    let sent = event.remove("sent_at_ms").and_then(|v| v.as_i64());
                    event.insert(
                        "message_time".into(),
                        message_time(sent, received, context.timezone),
                    );
                    event.remove("source_seq");
                }
            }
            entry
        })
        .collect();
    json!({
        "history": history,
        "current_time": current_time(context.timezone),
        "trigger_event_id": context.trigger.external_event_id,
        "platforms": platforms,
        "platform_activity": activity,
    })
}

/// Serialize in stable order without globally changing serde_json map semantics.
pub fn render_context(mut data: Value) -> String {
    let Some(fields) = data.as_object_mut() else {
        return data.to_string();
    };
    let mut guidance = Vec::new();
    let mut background = Vec::new();
    let mut conversation = Vec::new();
    let mut state = Vec::new();
    if let Some(Value::Array(items)) = fields.remove("history") {
        for item in items {
            match item["role"].as_str() {
                Some("platform_guidance" | "plugin") => guidance.push(item),
                Some("participant" | "assistant" | "tool") => conversation.push(item),
                Some(
                    "self_state"
                    | "experience_recall"
                    | "daily_schedule"
                    | "recent_own_activity"
                    | "recent_thread"
                    | "recent_observation"
                    | "turn_guidance"
                    | "conversation_status"
                    | "style_hint",
                ) => state.push(item),
                _ => background.push(item),
            }
        }
    }
    let mut parts = vec![];
    for (key, items) in [
        ("platform_context", guidance),
        ("background", background),
        ("recent_state", state),
        ("history", conversation),
    ] {
        if !items.is_empty() {
            parts.push(format!(r#""{key}":{}"#, Value::Array(items)))
        }
    }
    let clock = fields.remove("current_time");
    for (key, value) in fields {
        parts.push(format!("{}:{}", json!(key), value))
    }
    if let Some(clock) = clock {
        parts.push(format!(r#""current_time":{clock}"#))
    }
    format!("{{{}}}", parts.join(","))
}

pub(crate) fn event_for_prompt(event: &Event, timezone: &str) -> Value {
    event_for_prompt_at(event, timezone, None)
}

pub(crate) fn event_for_prompt_at(event: &Event, timezone: &str, seq: Option<i64>) -> Value {
    const MAX_CONTENT_BYTES: usize = 2048;
    const EXCERPT_BYTES: usize = 1400;

    let mut data = json!(event);
    data.as_object_mut()
        .expect("event object")
        .remove("sent_at_ms");
    data.as_object_mut().expect("event object").remove("authz");
    data.as_object_mut()
        .expect("event object")
        .remove("share_memory");
    data["message_time"] = message_time(
        event.conversation_options.sent_at_ms,
        event.conversation_options.received_ms,
        timezone,
    );
    let interaction = event.kind == "interaction";
    let structured = project_content(interaction, &event.content, seq);
    let content = structured.as_ref().unwrap_or(&event.content);
    if content.to_string().len() > MAX_CONTENT_BYTES {
        let excerpt = event.content["text"].as_str().map(|text| {
            let end = text.floor_char_boundary(text.len().min(EXCERPT_BYTES));
            &text[..end]
        });
        data["content"] = json!({"text": excerpt, "truncated": true});
        if interaction {
            let description = interaction_description(&event.content);
            for field in ["type", "label", "summary"] {
                if let Some(value) = description.get(field) {
                    data["content"][field] = value.clone();
                }
            }
        }
        if let Some(seq) = seq {
            // Large captions/excerpts still leave the corresponding originals discoverable.
            let mut available =
                MAX_CONTENT_BYTES.saturating_sub(data["content"].to_string().len() + 20);
            let mut attachments = Vec::new();
            for metadata in crate::media::event_attachments(&event.content, seq) {
                let size = metadata.to_string().len() + 1;
                if size > available {
                    break;
                }
                attachments.push(metadata);
                available -= size;
            }
            if !attachments.is_empty() {
                data["content"]["attachments"] = json!(attachments);
            }
        }
    } else if let Some(structured) = structured {
        data["content"] = structured;
    }
    data
}

fn project_content(interaction: bool, raw: &Value, seq: Option<i64>) -> Option<Value> {
    let parts = history_content_at(raw, seq);
    if !interaction {
        return parts;
    }
    let mut projected = interaction_description(raw);
    if let Some(parts) = parts {
        projected["parts"] = parts["parts"].clone();
    } else if let Some(text) = raw["text"].as_str() {
        projected["text"] = json!(text);
    }
    Some(projected)
}

pub(crate) fn resolve_timezone(timezone: &str) -> jiff::tz::TimeZone {
    if timezone == "system" {
        jiff::tz::TimeZone::system()
    } else {
        jiff::tz::TimeZone::get(timezone).unwrap_or(jiff::tz::TimeZone::UTC)
    }
}

pub fn current_time(timezone: &str) -> Value {
    json!({"local": jiff::Timestamp::now().to_zoned(resolve_timezone(timezone)).to_string()})
}

pub(crate) fn time_value(ms: Option<i64>, source: &str, timezone: &str) -> Value {
    let date = ms
        .filter(|&ms| ms > 0)
        .and_then(|ms| jiff::Timestamp::from_millisecond(ms).ok());
    match date {
        Some(date) => {
            json!({"local": date.to_zoned(resolve_timezone(timezone)).to_string(), "source":source})
        }
        None => json!({"source":"unknown"}),
    }
}

pub(crate) fn message_time(sent: Option<i64>, received: Option<i64>, timezone: &str) -> Value {
    let reference = received.unwrap_or_else(|| jiff::Timestamp::now().as_millisecond());
    if let Some(sent) = sent.filter(|&sent| sent > 0 && sent <= reference.saturating_add(300_000)) {
        time_value(Some(sent), "platform", timezone)
    } else {
        time_value(received, "core_received", timezone)
    }
}

#[cfg(test)]
mod time_tests {
    use super::*;

    #[test]
    fn layered_text_has_stable_prefix_and_retains_untrusted_content() {
        let message = json!({"role":"participant","content":"}\ncurrent_time"});
        let make = |time| {
            render_context(
                json!({"history":[message,{"role":"platform_guidance"},{"role":"self_state"},{"role":"remembered_episode"}],"current_time":time,"unread_events":[]}),
            )
        };
        let first = make(1);
        let second = make(2);
        assert_eq!(first.split(":1}").next(), second.split(":2}").next());
        let parsed: Value = serde_json::from_str(&first).unwrap();
        assert_eq!(parsed["history"][0], message);
        assert_eq!(parsed["recent_state"][0]["role"], "self_state");
        assert_eq!(parsed["background"][0]["role"], "remembered_episode");
    }

    #[test]
    fn message_time_preserves_offline_source_and_ignores_future_clock() {
        let received = 1_800_000_000_000;
        assert_eq!(
            message_time(Some(received - 86_400_000), Some(received), "Asia/Shanghai")["source"],
            "platform"
        );
        assert_eq!(
            message_time(Some(received + 300_001), Some(received), "Asia/Shanghai")["source"],
            "core_received"
        );
        assert_eq!(message_time(None, None, "UTC")["source"], "unknown");
        assert!(
            current_time("Asia/Shanghai")["local"]
                .as_str()
                .unwrap()
                .ends_with("[Asia/Shanghai]")
        );
    }
    #[test]
    fn transcript_and_mention_are_projected_as_text_in_the_configured_timezone() {
        let event: Event = serde_json::from_value(json!({
            "account":"bot","conversation":"room","actor":"u2","external_event_id":"audio",
            "kind":"message","sent_at_ms":1767285000000_i64,
            "content":{"parts":[
                {"type":"mention","actor":"u1","name":"小雨"},
                {"type":"audio","media_ref":"opaque","transcript":{"source":"adapter_asr","text":"好的"}}
            ]}
        })).unwrap();
        let prompt = event_for_prompt(&event, "Asia/Shanghai");
        assert!(
            prompt["message_time"]["local"]
                .as_str()
                .unwrap()
                .contains("+08:00[Asia/Shanghai]")
        );
        assert_eq!(prompt["content"]["parts"][0]["text"], "[@小雨, actor=u1]");
        assert_eq!(
            prompt["content"]["parts"][1]["text"],
            "[语音转写 adapter_asr] 好的"
        );
        assert!(!prompt.to_string().contains("opaque"));
    }
}
