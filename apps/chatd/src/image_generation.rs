use crate::{
    model_credentials::ModelCredentials, platforms::media::validate_image, workspace::Workspace,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use chat_core::{
    catalog::{EffectKind, ToolSpec, matches_schema},
    config::{ImageGeneration, ImageProvider},
    inbox::Inbox,
    media::{ImageMime, MAX_IMAGE_BYTES},
    turn::{Action, ActionStatus},
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::sync::{Semaphore, watch};

pub(crate) use chat_core::catalog::IMAGE_GENERATE as TOOL;
pub(crate) const TARGET: &str = "host:image_generation";
const RATIOS: &[&str] = &["1:1", "3:2", "2:3", "4:3", "3:4", "16:9", "9:16"];

pub(crate) fn spec(provider: ImageProvider) -> ToolSpec {
    let ratios = if provider == ImageProvider::GoogleAcp {
        RATIOS
    } else {
        &RATIOS[..3]
    };
    ToolSpec {
        id: TOOL.into(),
        category: "images".into(),
        description: "Generate one new image from a visual brief and save it in the shared workspace.".into(),
        usage: "Use only when someone asks to create an image. Wait for the saved path, then use workspace.upload to share it with the current conversation if available. Do not claim success before the result.".into(),
        effect: EffectKind::Write,
        activity_kind: None,
        min_role: None,
        input_schema: json!({"type":"object","properties":{
            "prompt":{"type":"string","minLength":1,"maxLength":4000},
            "aspect_ratio":{"type":"string","enum":ratios}
        },"required":["prompt"],"additionalProperties":false}),
        output_schema: json!({"type":"object"}),
    }
}

pub(crate) struct Drawing {
    http: std::sync::LazyLock<Option<reqwest::Client>>,
    credentials: Arc<ModelCredentials>,
    slot: Semaphore,
}

enum Backend {
    Google(rig_driver::GoogleImageGenerator),
    Openai {
        url: reqwest::Url,
        model: String,
        key: reqwest::header::HeaderValue,
    },
}

impl Drawing {
    pub(crate) fn new(credentials: Arc<ModelCredentials>) -> Self {
        Self {
            http: std::sync::LazyLock::new(|| {
                reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .retry(reqwest::retry::never())
                    .build()
                    .ok()
            }),
            credentials,
            slot: Semaphore::new(1),
        }
    }

    fn backend(&self, config: &ImageGeneration) -> Result<Backend, &'static str> {
        match config.provider {
            ImageProvider::GoogleAcp => rig_driver::GoogleImageGenerator::new(
                config.agy_model.as_deref(),
                self.credentials.auth(),
            )
            .map(Backend::Google)
            .map_err(|_| "image_provider_not_configured"),
            ImageProvider::Openai => {
                if self.http.is_none() {
                    return Err("image_provider_not_configured");
                }
                let key = self
                    .credentials
                    .image_credentials()
                    .0
                    .ok_or("image_provider_not_configured")?;
                let mut key =
                    reqwest::header::HeaderValue::from_str(&format!("Bearer {}", key.trim()))
                        .ok()
                        .filter(|key| key.len() > 7)
                        .ok_or("image_provider_not_configured")?;
                key.set_sensitive(true);
                let url = config
                    .base_url
                    .as_deref()
                    .unwrap_or("https://api.openai.com/v1");
                let url = reqwest::Url::parse(&format!(
                    "{}/images/generations",
                    url.trim_end_matches('/')
                ))
                .ok()
                .filter(|url| {
                    url.host().is_some() && url.username().is_empty() && url.password().is_none()
                })
                .ok_or("image_endpoint_invalid")?;
                Ok(Backend::Openai {
                    url,
                    model: config.model.clone().unwrap_or_else(|| "gpt-image-1".into()),
                    key,
                })
            }
        }
    }

    pub(crate) async fn run(
        &self,
        inbox: &Inbox,
        workspace: Arc<Workspace>,
        settings: &watch::Receiver<chat_core::config::Config>,
        action: &Action,
    ) -> ActionStatus {
        let reject = |code| ActionStatus::RejectedWith(json!({"code":code}));
        let config = settings.borrow().image_generation.clone();
        if !config.available() {
            return reject("image_generation_disabled");
        }
        if action.tool.as_deref() != Some(TOOL) || action.effect != Some(EffectKind::Write) {
            return reject("invalid_arguments");
        }
        let Some(origin) = &action.origin else {
            return reject("invalid_arguments");
        };
        if !matches!(inbox.conversation_blocked(origin).await, Ok(false)) {
            return reject("conversation_blocked");
        }
        let Some(args) = action
            .arguments
            .as_ref()
            .filter(|args| matches_schema(args, &spec(config.provider).input_schema))
        else {
            return reject("invalid_arguments");
        };
        let prompt = args["prompt"].as_str().unwrap_or_default().trim();
        if prompt.is_empty() {
            return reject("invalid_arguments");
        }
        let ratio = args["aspect_ratio"].as_str().unwrap_or("1:1");
        let backend = match self.backend(&config) {
            Ok(backend) => backend,
            Err(code) => return reject(code),
        };
        let Ok(_slot) = self.slot.try_acquire() else {
            return reject("image_generation_busy");
        };
        let day = time::OffsetDateTime::now_utc().date().to_string();
        match inbox
            .reserve_image_generation(action.action_id, &day, config.daily_limit)
            .await
        {
            Ok(true) => {}
            Ok(false) => return reject("image_daily_limit"),
            Err(_) => return reject("image_generation_storage"),
        }
        let provider = config.provider;
        let name = format!("kira_{}", uuid::Uuid::new_v4().simple());
        let result = tokio::time::timeout(Duration::from_secs(config.timeout_secs), async {
            match backend {
                Backend::Google(backend) => backend.generate(prompt, ratio, &name, MAX_IMAGE_BYTES).await.map_err(|reason| {
                    tracing::warn!(event = "image.generation_failed", action_id = action.action_id, %reason);
                    "image_provider_failed"
                }),
                Backend::Openai { url, model, key } => self.openai(url, key, &model, prompt, ratio).await,
            }
        }).await;
        let bytes = match result {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(code)) => return reject(code),
            Err(_) => return reject("image_provider_timeout"),
        };
        let mime = match image::guess_format(&bytes) {
            Ok(image::ImageFormat::Png) => ImageMime::Png,
            Ok(image::ImageFormat::Jpeg) => ImageMime::Jpeg,
            Ok(image::ImageFormat::WebP) => ImageMime::Webp,
            _ => return reject("image_output_invalid"),
        };
        let Ok(bytes) = validate_image(bytes, mime).await else {
            return reject("image_output_invalid");
        };
        if !settings.borrow().image_generation.available() {
            return reject("image_generation_disabled");
        }
        if !matches!(inbox.conversation_blocked(origin).await, Ok(false)) {
            return reject("conversation_blocked");
        }
        let extension = match mime {
            ImageMime::Png => "png",
            ImageMime::Jpeg => "jpg",
            ImageMime::Webp => "webp",
        };
        let path = format!("generated/{name}.{extension}");
        let destination = path.clone();
        let size = bytes.len();
        let Ok(Ok(())) = tokio::task::spawn_blocking(move || {
            workspace
                .stage_attachment(&destination, &bytes)?
                .publish_new()
        })
        .await
        else {
            return reject("image_save_failed");
        };
        tracing::info!(
            event = "image.generated",
            action_id = action.action_id,
            ?provider,
            size
        );
        ActionStatus::SucceededWith(
            json!({"path":path,"size_bytes":size,"mime":mime.as_str(),"provider":provider}),
        )
    }

    async fn openai(
        &self,
        url: reqwest::Url,
        key: reqwest::header::HeaderValue,
        model: &str,
        prompt: &str,
        ratio: &str,
    ) -> Result<Vec<u8>, &'static str> {
        let size = match ratio {
            "3:2" => "1536x1024",
            "2:3" => "1024x1536",
            _ => "1024x1024",
        };
        let mut response = self
            .http
            .as_ref()
            .ok_or("image_provider_not_configured")?
            .post(url)
            .header(reqwest::header::AUTHORIZATION, key)
            .json(&json!({"model":model,"prompt":prompt,"size":size,"n":1}))
            .send()
            .await
            .map_err(|_| "image_provider_failed")?;
        match response.status().as_u16() {
            200..=299 => {}
            401 | 403 => return Err("image_provider_auth"),
            429 => return Err("image_provider_rate_limited"),
            _ => return Err("image_provider_failed"),
        }
        const LIMIT: usize = MAX_IMAGE_BYTES.div_ceil(3) * 4 + 64 * 1024;
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "image_provider_failed")?
        {
            if body.len() + chunk.len() > LIMIT {
                return Err("image_output_too_large");
            }
            body.extend_from_slice(&chunk);
        }
        let body: Value = serde_json::from_slice(&body).map_err(|_| "image_output_invalid")?;
        let encoded = body["data"][0]["b64_json"]
            .as_str()
            .ok_or("image_output_invalid")?;
        if encoded.len() > MAX_IMAGE_BYTES.div_ceil(3) * 4 {
            return Err("image_output_too_large");
        }
        let bytes = STANDARD
            .decode(encoded)
            .map_err(|_| "image_output_invalid")?;
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err("image_output_too_large");
        }
        Ok(bytes)
    }
}
