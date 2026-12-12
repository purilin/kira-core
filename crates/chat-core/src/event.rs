//! Platform-neutral incoming events, as stored and exchanged on the wire.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Hint {
    #[default]
    Background,
    Interactive,
    Wake,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Event {
    pub account: String,
    pub conversation: String,
    pub external_event_id: String,
    pub kind: String,
    pub actor: String,
    #[serde(default)]
    pub hint: Hint,
    pub content: Value,
    #[serde(default, flatten)]
    pub conversation_options: ConversationOptions,
}

impl Event {
    pub fn matches_wake_keyword(&self, keywords: &[String]) -> bool {
        if keywords.is_empty()
            || self.kind != "message"
            || self.conversation_options.conversation_kind != Some(ConversationKind::Group)
        {
            return false;
        }
        let phrases: Vec<_> = keywords
            .iter()
            .map(|word| word.trim().to_lowercase())
            .collect();
        let matches = |text: &str| {
            let text = text.to_lowercase();
            phrases
                .iter()
                .any(|phrase| !phrase.is_empty() && text.contains(phrase))
        };
        self.content["text"].as_str().is_some_and(matches)
            || self.content["parts"]
                .as_array()
                .into_iter()
                .flatten()
                .take(crate::media::MAX_PARTS_PER_EVENT)
                .filter(|part| part["type"] == "text")
                .filter_map(|part| part["text"].as_str())
                .any(matches)
    }

    pub(crate) fn is_conversational_event(&self) -> bool {
        matches!(self.kind.as_str(), "message" | "interaction")
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ConversationOptions {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prefer_voice: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authz: Option<crate::permissions::EventAuthorization>,
    /// An adapter may set this after the speaker has consented to cross-conversation recall.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub share_memory: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_kind: Option<ConversationKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<Delivery>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relates_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_title: Option<String>,
    #[serde(skip)]
    pub received_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationKind {
    Direct,
    Group,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    Immediate,
    Conversational,
}

pub(crate) fn interaction_description(content: &Value) -> Value {
    let mut description = json!({});
    for (field, limit) in [("type", 64), ("label", 96), ("summary", 384)] {
        if let Some(value) = bounded_description(&content[field], limit) {
            description[field] = json!(value);
        }
    }
    description
}

pub(crate) fn bounded_description(value: &Value, limit: usize) -> Option<&str> {
    let value = value.as_str()?.trim();
    if value.is_empty() {
        return None;
    }
    Some(&value[..value.floor_char_boundary(value.len().min(limit))])
}

#[cfg(test)]
mod wake_tests {
    use super::*;

    #[test]
    fn checks_only_group_message_text() {
        let mut event: Event = serde_json::from_value(json!({
            "account":"bot","conversation":"room","actor":"user","external_event_id":"first",
            "kind":"message","conversation_kind":"group",
            "content":{"parts":[{"type":"text","text":"嘿 KiRA"},{"type":"image","label":"小猫"}]}
        }))
        .unwrap();
        assert!(event.matches_wake_keyword(&["kira".into()]));
        assert!(!event.matches_wake_keyword(&["小猫".into()]));
        assert!(!event.matches_wake_keyword(&[]));
        event.conversation_options.conversation_kind = Some(ConversationKind::Direct);
        assert!(!event.matches_wake_keyword(&["kira".into()]));
    }
}
