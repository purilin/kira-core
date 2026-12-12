use crate::event::Event;
use serde::Serialize;
use serde_json::Value;

// These request types were originally exported alongside TurnContext.
pub use crate::model::{ModelRequest, ToolExchange};

#[derive(Serialize)]
pub struct HistoryItem {
    pub role: &'static str,
    pub content: Value,
}

pub struct TurnContext<'a> {
    pub trigger: &'a Event,
    pub unread: &'a [Event],
    pub history: &'a [HistoryItem],
    pub timezone: &'a str,
}

pub(crate) fn repeating_opening(history: &[HistoryItem]) -> bool {
    let mut counts = std::collections::HashMap::new();
    history
        .iter()
        .rev()
        .filter(|item| item.role == "assistant" && item.content["delivery_status"] == "succeeded")
        .filter_map(|item| item.content["text"].as_str())
        .take(8)
        .any(|text| {
            let key = text.trim().chars().take(2).collect::<String>();
            if key.is_empty() {
                return false;
            }
            let n = counts.entry(key).or_insert(0);
            *n += 1;
            *n >= 3
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_confirmed_repetition_suggests_a_change() {
        let mut recent = Vec::new();
        for status in ["succeeded", "succeeded", "unknown", "succeeded"] {
            assert!(!repeating_opening(&recent));
            recent.push(HistoryItem {
                role: "assistant",
                content: serde_json::json!({"delivery_status":status,"text":"好呀！"}),
            });
        }
        assert!(repeating_opening(&recent));
    }
}
