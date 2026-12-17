pub mod ai;
mod discovery;
mod google_acp;
mod google_login;
mod prompts;
mod request;
mod tasks;
pub(crate) use tasks::json_body;

pub use discovery::{
    google_acp_login_command, google_acp_models, google_acp_models_with_auth,
    google_acp_models_with_key,
};
pub use google_acp::{GoogleImageGenerator, google_acp_thinking_levels};
pub use google_login::GoogleLogin;

use chat_core::{
    catalog::offer_tools,
    config::{DEFAULT_PERSONA, ImageReadMode, Model},
    contact_turn::ContactRequest,
    context::TurnContext,
    event::Event,
    model::{ModelDriver, ModelRequest, ModelStep, RequestedCall},
};
use rig_core::{
    DynModel,
    catalog::{Catalog, ModelFacts, ModelSpec},
    operation::Completion,
    providers::{openai::OpenAIConfig, registry::ProviderId},
};

/// Built-in chat instructions for read-only inspection by operators.
pub use prompts::reload_prompts;

pub fn chat_prompt_layers() -> rig_core::serde_json::Value {
    prompts::chat_prompt_layers()
}

#[derive(Clone, PartialEq, Eq)]
pub enum GoogleAuthentication {
    ApiKey(std::sync::Arc<str>),
    AccountHome(std::path::PathBuf),
}

pub struct RigDriver {
    backend: Backend,
    pub(crate) persona: String,
    pub(crate) timezone: String,
    pub(crate) max_output_tokens: u64,
    sampling: request::Sampling,
    supports_images: bool,
    image_read_mode: ImageReadMode,
}

enum Backend {
    Rig(DynModel<Completion>),
    GoogleAcp(google_acp::GoogleAcp),
}

/// Effective destination used to bind a locally stored OpenAI-compatible key.
pub fn openai_endpoint(settings: &Model) -> String {
    settings
        .base_url
        .clone()
        .or_else(|| {
            std::env::var("OPENAI_BASE_URL")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| OpenAIConfig::new("").base_url)
}

impl RigDriver {
    pub fn new(model: DynModel<Completion>) -> Self {
        Self::with_backend(Backend::Rig(model))
    }

    fn with_backend(backend: Backend) -> Self {
        Self {
            backend,
            persona: DEFAULT_PERSONA.into(),
            timezone: "system".into(),
            max_output_tokens: 1024,
            sampling: request::Sampling::default(),
            supports_images: false,
            image_read_mode: ImageReadMode::default(),
        }
    }

    pub fn with_timezone(mut self, timezone: &str) -> Self {
        self.timezone = timezone.into();
        self
    }

    pub fn with_persona(mut self, prompt: &str) -> Self {
        self.persona = prompt.to_owned();
        self
    }

    pub fn capabilities(&self) -> ai::ModelCapabilities {
        ai::ModelCapabilities::multimodal(
            <Self as ModelDriver>::supports_images(self),
            false,
            false,
            true,
        )
    }

    pub fn from_settings(settings: &Model) -> Result<Self, String> {
        Self::from_settings_with_google_key(settings, None)
    }

    pub fn from_settings_with_google_key(
        settings: &Model,
        google_key: Option<std::sync::Arc<str>>,
    ) -> Result<Self, String> {
        Self::from_settings_with_google_auth(settings, google_key.map(GoogleAuthentication::ApiKey))
    }

    pub fn from_settings_with_google_auth(
        settings: &Model,
        auth: Option<GoogleAuthentication>,
    ) -> Result<Self, String> {
        Self::from_settings_with_credentials(settings, auth, None)
    }

    pub fn from_settings_with_credentials(
        settings: &Model,
        auth: Option<GoogleAuthentication>,
        openai_key: Option<String>,
    ) -> Result<Self, String> {
        if settings.name.trim().is_empty() {
            return Err("model.name: choose a model first".into());
        }
        let backend = match settings.provider.as_str() {
            "openai" => Backend::Rig(Self::openai_model(settings, openai_key)?),
            "google_acp" => Backend::GoogleAcp(
                google_acp::GoogleAcp::new(
                    &settings.name,
                    settings.acp_thinking_level.as_deref(),
                    auth,
                )?
                .reuse(settings.acp_reuse_process),
            ),
            _ => return Err("model.provider: expected openai or google_acp".into()),
        };
        let mut driver = Self::with_backend(backend);
        driver.max_output_tokens = settings.max_output_tokens;
        driver.sampling = request::Sampling::from(settings);
        driver.supports_images = settings.images_enabled();
        driver.image_read_mode = settings.image_read_mode;
        Ok(driver)
    }

    fn openai_model(settings: &Model, key: Option<String>) -> Result<DynModel<Completion>, String> {
        let mut config = match key {
            Some(key) => OpenAIConfig::new(key).with_base_url(openai_endpoint(settings)),
            None => {
                OpenAIConfig::from_env().map_err(|_| "OpenAI credentials are missing or invalid")?
            }
        };
        if let Some(url) = &settings.base_url {
            config = config.with_base_url(url);
        }
        let mut model = config.client().chat(settings.name.clone());
        if settings.images_enabled() {
            // A compatible gateway can use a model alias that Rig's catalog lists as text-only.
            // Respect the operator's explicit declaration for this configured endpoint.
            let provider =
                ProviderId::catalog("openai").ok_or("Rig OpenAI provider unavailable")?;
            let mut spec = Catalog::builtin()
                .get(provider, &settings.name)
                .map_or_else(
                    || ModelSpec::new(provider, &settings.name),
                    |model| model.spec.clone(),
                );
            spec.id.clone_from(&settings.name);
            spec.input.image = true;
            model.wire = model.wire.with_facts(ModelFacts::new(spec));
        }
        Ok(model.erase())
    }

    pub(crate) async fn invoke(
        &self,
        completion: rig_core::completion::CompletionRequest,
        plain_reply: bool,
    ) -> Result<ModelStep, String> {
        let model = match &self.backend {
            Backend::Rig(model) => model,
            Backend::GoogleAcp(agent) => return agent.complete(completion, plain_reply).await,
        };
        let response = tokio::time::timeout(
            std::time::Duration::from_secs(90),
            model.call(self.sampling.apply(completion)),
        )
        .await
        .map_err(|_| "model processing timed out".to_owned())?
        .map_err(|error| match error.provider_response_status() {
            Some(status) => format!("Rig provider request failed (HTTP {})", status.as_u16()),
            None => "Rig provider request failed".to_owned(),
        })?;
        tracing::debug!(event = "model.finished", reason = ?response.finish_reason());
        Ok(ModelStep {
            text: response.text(),
            incomplete: response
                .finish_reason()
                .is_some_and(|reason| reason.truncated_output())
                || response.error.is_some()
                || response.aborted.is_some(),
            calls: response
                .tool_calls()
                .map(|call| RequestedCall {
                    id: call.id.provider().map(|id| id.as_str().to_owned()),
                    name: call.function.name.as_str().to_owned(),
                    arguments: call.function.invalid_arguments.is_none().then(|| {
                        rig_core::serde_json::Value::Object(call.function.arguments.clone())
                    }),
                })
                .collect(),
            input_tokens: response.usage.input_tokens,
            output_tokens: response.usage.output_tokens,
        })
    }
}

impl ModelDriver for RigDriver {
    fn timezone(&self) -> &str {
        &self.timezone
    }
    fn opens_images_on_demand(&self) -> bool {
        self.supports_images && self.image_read_mode == ImageReadMode::OnDemand
    }

    fn supports_images(&self) -> bool {
        self.supports_images
    }

    async fn step(&self, event: &Event) -> Result<ModelStep, String> {
        self.step_with_context(&TurnContext {
            trigger: event,
            unread: std::slice::from_ref(event),
            history: &[],
            timezone: &self.timezone,
        })
        .await
    }

    async fn step_with_context(&self, context: &TurnContext<'_>) -> Result<ModelStep, String> {
        self.complete(&ModelRequest {
            context,
            speech_markup: None,
            media_input: None,
            tools: &offer_tools(&[], 2, false),
            exchanges: &[],
            platforms: &[],
            activity: &[],
        })
        .await
    }

    async fn complete(&self, request: &ModelRequest<'_>) -> Result<ModelStep, String> {
        let prompt = prompts::chat(request, &self.persona);
        let completion = request::completion(request, &prompt, self.max_output_tokens)?;
        self.invoke(
            completion,
            request.accepts_plain_reply()
                && request.tools.iter().any(|tool| tool.name == "message_send"),
        )
        .await
    }

    async fn contact(&self, request: &ContactRequest) -> Result<ModelStep, String> {
        self.run_contact(request).await
    }
}

impl ai::ChatCapability for RigDriver {
    fn capabilities(&self) -> ai::ModelCapabilities {
        self.capabilities()
    }

    fn complete_turn<'a>(
        &'a self,
        request: &'a ModelRequest<'a>,
    ) -> ai::BoxFuture<'a, Result<ModelStep, String>> {
        Box::pin(async move { <Self as ModelDriver>::complete(self, request).await })
    }
}

impl ai::ImageCapability for GoogleImageGenerator {
    fn generate_image<'a>(
        &'a self,
        prompt: &'a str,
        aspect_ratio: Option<&'a str>,
        name: &'a str,
        max_bytes: usize,
        reference: Option<(chat_core::media::ImageMime, &'a [u8])>,
    ) -> ai::BoxFuture<'a, Result<Vec<u8>, String>> {
        Box::pin(async move {
            self.generate_with_reference(
                prompt,
                aspect_ratio.unwrap_or("1:1"),
                name,
                max_bytes,
                reference,
            )
            .await
        })
    }
}
