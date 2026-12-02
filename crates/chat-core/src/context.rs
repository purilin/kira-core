use crate::{
    catalog::{OfferedTool, PlatformActivity},
    inbox::Event,
    turn::RequestedCall,
};
use serde::Serialize;
use serde_json::Value;

#[derive(Serialize)]
pub struct HistoryItem {
    pub role: &'static str,
    pub content: Value,
}

pub struct TurnContext<'a> {
    pub trigger: &'a Event,
    pub unread: &'a [Event],
    pub history: &'a [HistoryItem],
}

pub struct ToolExchange {
    pub calls: Vec<RequestedCall>,
    pub results: Vec<Value>,
}

pub struct ModelRequest<'a> {
    pub context: &'a TurnContext<'a>,
    pub tools: &'a [OfferedTool],
    pub exchanges: &'a [ToolExchange],
    pub platforms: &'a [String],
    pub activity: &'a [PlatformActivity],
}
