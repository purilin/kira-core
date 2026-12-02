use chat_core::{
    config::Model,
    inbox::Event,
    turn::{ModelDriver, ModelStep, Watch},
};
use rig_core::{
    DynModel,
    completion::{CompletionRequest, request::ToolDefinition},
    message::ToolName,
    operation::Completion,
    providers::openai::OpenAIConfig,
};

pub struct RigDriver(DynModel<Completion>);

impl RigDriver {
    pub fn new(model: DynModel<Completion>) -> Self {
        Self(model)
    }

    pub fn from_settings(settings: &Model) -> Result<Self, String> {
        if settings.provider != "openai" {
            return Err("model.provider: expected openai".into());
        }
        if settings.name.trim().is_empty() {
            return Err("model.name: choose a model first".into());
        }
        let mut config =
            OpenAIConfig::from_env().map_err(|_| "OpenAI credentials are missing or invalid")?;
        if let Some(url) = &settings.base_url {
            config = config.with_base_url(url);
        }
        Ok(Self::new(
            config.client().chat(settings.name.clone()).erase(),
        ))
    }
}

impl ModelDriver for RigDriver {
    async fn step(&self, event: &Event) -> Result<ModelStep, String> {
        self.step_with_context(event, &[]).await
    }

    async fn step_with_context(
        &self,
        event: &Event,
        recent: &[Event],
    ) -> Result<ModelStep, String> {
        let prompt = rig_core::serde_json::json!({
            "previously_read_events": recent,
            "current_event": event,
        });
        let response = self.0.call(
            CompletionRequest::new(prompt.to_string())
                .preamble("Read the event and decide whether it requires attention. Use message_send only when you intentionally want to reply. Ordinary text is never sent. Use attention_watch to wait for an actor in the current conversation.")
                .max_tokens(256)
                .tool(ToolDefinition::new(
                    ToolName::new("message_send").expect("valid built-in tool name"),
                    "Send a message to the originating conversation.",
                    rig_core::serde_json::json!({"type":"object","properties":{"text":{"type":"string"}},"required":["text"],"additionalProperties":false}),
                ))
                .tool(ToolDefinition::new(
                    ToolName::new("attention_watch").expect("valid built-in tool name"),
                    "Wait for the next event from this actor in the originating conversation.",
                    rig_core::serde_json::json!({"type":"object","properties":{"actor":{"type":"string"},"seconds":{"type":"integer","minimum":1,"maximum":86400}},"required":["actor","seconds"],"additionalProperties":false}),
                ))
        ).await.map_err(|_| "Rig provider request failed".to_string())?;
        if response.error.is_some() || response.aborted.is_some() {
            return Err("Rig provider returned an incomplete decision".into());
        }
        Ok(ModelStep {
            text: response.text(),
            reply: response.tool_calls().find_map(|call| {
                if call.function.name.as_str() == "message_send"
                    && call.function.invalid_arguments.is_none()
                    && call.function.arguments.len() == 1
                {
                    return call
                        .function
                        .arguments
                        .get("text")?
                        .as_str()
                        .map(str::to_owned);
                }
                None
            }),
            watch: response.tool_calls().find_map(|call| {
                if call.function.name.as_str() != "attention_watch"
                    || call.function.invalid_arguments.is_some()
                {
                    return None;
                }
                rig_core::serde_json::from_value::<Watch>(rig_core::serde_json::Value::Object(
                    call.function.arguments.clone(),
                ))
                .ok()
            }),
            input_tokens: response.usage.input_tokens,
            output_tokens: response.usage.output_tokens,
        })
    }
}
