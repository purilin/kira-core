//! Platform-neutral incoming events, as stored and exchanged on the wire.

use serde::{Deserialize, Serialize};
use serde_json::Value;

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

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ConversationOptions {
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
