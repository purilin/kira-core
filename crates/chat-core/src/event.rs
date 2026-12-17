//! Platform-neutral incoming events, re-exported from `kira-protocol`.

pub use kira_protocol::event::{ConversationKind, ConversationOptions, Delivery, Event, Hint};
use serde_json::{Value, json};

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
