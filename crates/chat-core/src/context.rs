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
