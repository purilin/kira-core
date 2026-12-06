use chat_core::{
    catalog::{EffectKind, ToolSpec},
    plugin::{Plugin, PluginRegistry},
    turn::ActionStatus,
};
use serde_json::{Value, json};

struct Text;

impl Plugin for Text {
    fn id(&self) -> &'static str {
        "text"
    }

    fn tools(&self) -> Vec<ToolSpec> {
        vec![ToolSpec {
            activity_kind: None,
            id: "text.length".into(),
            category: "text".into(),
            description: "Count the Unicode code points in text.".into(),
            usage: String::new(),
            effect: EffectKind::Read,
            min_role: None,
            input_schema: json!({"type":"object","properties":{"text":{"type":"string"}},
                "required":["text"],"additionalProperties":false}),
            output_schema: json!({"type":"object","properties":{"length":{"type":"integer"}},
                "required":["length"],"additionalProperties":false}),
        }]
    }

    fn tool(&self, id: &str, args: &Value) -> Option<ActionStatus> {
        if id != "text.length" {
            return None;
        }
        let text = args["text"].as_str()?;
        Some(ActionStatus::SucceededWith(
            json!({"length":text.chars().count()}),
        ))
    }
}

pub fn registry(config: &chat_core::config::Config) -> Result<PluginRegistry, String> {
    let mut registry = PluginRegistry::default();
    if config
        .plugins
        .get("text")
        .and_then(|table| table.get("enabled"))
        .and_then(|enabled| enabled.as_bool())
        == Some(true)
    {
        registry.register(Text)?;
    }
    Ok(registry)
}
