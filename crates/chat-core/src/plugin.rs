use crate::{
    catalog::{CatalogTool, Scope, ToolSpec},
    context::HistoryItem,
    event::{Event, Hint},
    turn::{Action, ActionStatus, TurnOutcome},
};
use serde_json::Value;

/// Hooks run synchronously in the host and are intended for short local work.
pub trait Plugin: Send + Sync {
    fn id(&self) -> &'static str;
    fn priority(&self) -> i32 {
        0
    }

    fn tools(&self) -> Vec<ToolSpec> {
        Vec::new()
    }
    fn tool(&self, _id: &str, _arguments: &Value) -> Option<ActionStatus> {
        None
    }

    fn attention_hint(&self, _event: &Event) -> Option<Hint> {
        None
    }
    fn context_extend(&self, _scope: &Scope) -> Vec<HistoryItem> {
        Vec::new()
    }
    fn tools_filter(&self, _scope: &Scope, _tool: &CatalogTool) -> bool {
        true
    }
    fn before_tool(&self, _action: &Action) -> bool {
        true
    }
    fn after_tool(&self, _action_id: i64, _result: &ActionStatus) {}
    fn turn_finished(&self, _scope: &Scope, _turn_id: i64, _outcome: &TurnOutcome) {}
}

#[derive(Default)]
pub struct PluginRegistry(Vec<Box<dyn Plugin>>);

impl PluginRegistry {
    pub fn register(&mut self, plugin: impl Plugin + 'static) -> Result<(), String> {
        if self
            .0
            .iter()
            .any(|registered| registered.id() == plugin.id())
        {
            return Err(format!("duplicate plugin {}", plugin.id()));
        }
        let tools = plugin.tools();
        let mut ids = std::collections::HashSet::new();
        if tools
            .iter()
            .any(|tool| !tool.is_valid() || !ids.insert(&tool.id))
        {
            return Err(format!("invalid tools for plugin {}", plugin.id()));
        }
        self.0.push(Box::new(plugin));
        self.0
            .sort_by_key(|plugin| (plugin.priority(), plugin.id()));
        Ok(())
    }

    pub fn iter(&self) -> impl Iterator<Item = &dyn Plugin> {
        self.0.iter().map(Box::as_ref)
    }

    pub fn observe(&self, plugin: &dyn Plugin, callback: impl FnOnce()) {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(callback)).is_err() {
            tracing::warn!(event = "plugin.observer_failed", plugin = plugin.id());
        }
    }

    pub fn attention_hint(&self, event: &Event) -> Option<Hint> {
        self.iter().find_map(|plugin| plugin.attention_hint(event))
    }
}
