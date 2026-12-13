use crate::{
    model_credentials::ModelCredentials,
    platforms::{PlatformSessions, media::validate_image},
    workspace::Workspace,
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
        description: "按文字生成一张图，保存到共享工作区。".into(),
        usage: "仅在明确要求创作或改图时使用。改图必须带一张指定的参考图，prompt 写出保留和修改的内容。早期图片可用 history_search 找 ID。缺图或失败时询问，勿自行改成文生图。成功后用 workspace_upload 发回当前会话（若可用）。".into(),
        effect: EffectKind::Write,
        activity_kind: None,
        min_role: None,
        input_schema: json!({"type":"object","properties":{
            "prompt":{"type":"string","minLength":1,"maxLength":4000},
            "aspect_ratio":{"type":"string","enum":ratios},
            "image_id":{"type":"string","minLength":1,"maxLength":64,"description":"本会话原图的 image_id，如 img_18_0。直接传 ID，无需先看图或保存。"},
            "reference_path":{"type":"string","minLength":1,"maxLength":1024,"description":"已保存图片的工作区相对路径，如 generated/example.png。与 image_id 二选一。"}
        },"required":["prompt"],"additionalProperties":false}),
        output_schema: json!({"type":"object"}),
    }
}

pub(crate) fn limit_references(spec: &mut ToolSpec, chat: bool, files: bool) {
    let fields = spec.input_schema["properties"]
        .as_object_mut()
        .expect("drawing schema");
    if !chat {
        fields.remove("image_id");
    }
    if !files {
        fields.remove("reference_path");
    }
    if chat || files {
        spec.description.push_str(" 支持图生图、参考图重绘和编辑。");
    } else {
        spec.description
            .push_str(" 当前仅可文生图，不支持读参考图。");
    }
}

struct Reference {
    mime: ImageMime,
    bytes: Vec<u8>,
}

fn image_mime(bytes: &[u8]) -> Option<ImageMime> {
    match image::guess_format(bytes).ok()? {
        image::ImageFormat::Png => Some(ImageMime::Png),
        image::ImageFormat::Jpeg => Some(ImageMime::Jpeg),
        image::ImageFormat::WebP => Some(ImageMime::Webp),
        _ => None,
    }
}

fn extension(mime: ImageMime) -> &'static str {
    match mime {
        ImageMime::Png => "png",
        ImageMime::Jpeg => "jpg",
        ImageMime::Webp => "webp",
    }
}

async fn reference_image(
    inbox: &Inbox,
    workspace: &Arc<Workspace>,
    platforms: &PlatformSessions,
    action: &Action,
    args: &Value,
) -> Result<Option<Reference>, &'static str> {
    let bytes = match (args["image_id"].as_str(), args["reference_path"].as_str()) {
        (None, None) => return Ok(None),
        (Some(_), Some(_)) => return Err("choose_one_reference"),
        (Some(id), None) => {
            let origin = action.origin.as_ref().ok_or("invalid_arguments")?;
            let source = inbox
                .action_attachment_source(origin, id, action.action_id)
                .await
                .ok()
                .flatten()
                .filter(|source| source.kind == "image")
                .ok_or("reference_unavailable")?;
            if source
                .size_bytes
                .is_some_and(|size| size > MAX_IMAGE_BYTES as u64)
            {
                return Err("reference_too_large");
            }
            let media = platforms
                .fetch_attachment(&source, action.authority.as_ref())
                .await
                .map_err(|_| "reference_fetch_failed")?;
            // Image transfers were decoded by the gateway. Generic attachments
            // and files still need the same format, size and pixel checks.
            if let Some(mime) = media.validated_mime {
                return Ok(Some(Reference {
                    mime,
                    bytes: media.bytes,
                }));
            }
            media.bytes
        }
        (None, Some(path)) => {
            let workspace = workspace.clone();
            let path = path.to_owned();
            tokio::task::spawn_blocking(move || {
                workspace.snapshot_bounded::<{ MAX_IMAGE_BYTES as u64 }>(&path)
            })
            .await
            .map_err(|_| "reference_unavailable")?
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::FileTooLarge {
                    "reference_too_large"
                } else {
                    "reference_unavailable"
                }
            })?
            .bytes
            .into()
        }
    };
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err("reference_too_large");
    }
    let mime = image_mime(&bytes).ok_or("reference_invalid")?;
    let bytes = validate_image(bytes, mime)
        .await
        .map_err(|_| "reference_invalid")?;
    Ok(Some(Reference { mime, bytes }))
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

    fn backend(&self, config: &ImageGeneration, edit: bool) -> Result<Backend, &'static str> {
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
                    .image_credentials(config)
                    .0
                    .ok_or("image_provider_not_configured")?;
                let mut key =
                    reqwest::header::HeaderValue::from_str(&format!("Bearer {}", key.trim()))
                        .ok()
                        .filter(|key| key.len() > 7)
                        .ok_or("image_provider_not_configured")?;
                key.set_sensitive(true);
                let url = config.endpoint();
                let url = reqwest::Url::parse(&format!(
                    "{}/images/{}",
                    url.trim_end_matches('/'),
                    if edit { "edits" } else { "generations" }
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
        platforms: &PlatformSessions,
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
        let edit = args.get("image_id").is_some() || args.get("reference_path").is_some();
        let backend = match self.backend(&config, edit) {
            Ok(backend) => backend,
            Err(code) => return reject(code),
        };
        let Ok(_slot) = self.slot.try_acquire() else {
            return reject("image_generation_busy");
        };
        let reference = match reference_image(inbox, &workspace, platforms, action, args).await {
            Ok(reference) => reference,
            Err(code) => return reject(code),
        };
        // The source can be withdrawn during transfer or while the provider works.
        let source_available = async || {
            if let Some(id) = args["image_id"].as_str() {
                return matches!(
                    inbox
                        .action_attachment_source(origin, id, action.action_id)
                        .await,
                    Ok(Some(_))
                );
            }
            true
        };
        if edit
            && (!source_available().await
                || !matches!(inbox.conversation_blocked(origin).await, Ok(false)))
        {
            return reject("reference_unavailable");
        }
        if edit && !settings.borrow().image_generation.available() {
            return reject("image_generation_disabled");
        }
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
                Backend::Google(backend) => {
                    let input = reference.as_ref().map(|r| (r.mime, r.bytes.as_slice()));
                    backend.generate_with_reference(prompt, ratio, &name, MAX_IMAGE_BYTES, input)
                        .await.map_err(|reason| {
                            tracing::warn!(event = "image.generation_failed", action_id = action.action_id, %reason);
                            "image_provider_failed"
                        })
                }
                Backend::Openai { url, model, key } => {
                    self.openai(url, key, &model, prompt, ratio, reference).await
                }
            }
        }).await;
        let bytes = match result {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(code)) => return reject(code),
            Err(_) => return reject("image_provider_timeout"),
        };
        let Some(mime) = image_mime(&bytes) else {
            return reject("image_output_invalid");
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
        if !source_available().await {
            return reject("reference_unavailable");
        }
        let extension = extension(mime);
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
            event = if edit {
                "image.edited"
            } else {
                "image.generated"
            },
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
        reference: Option<Reference>,
    ) -> Result<Vec<u8>, &'static str> {
        let dalle = matches!(model, "dall-e-2" | "dall-e-3");
        let size = match ratio {
            "3:2" if model == "dall-e-3" => "1792x1024",
            "2:3" if model == "dall-e-3" => "1024x1792",
            _ if dalle => "1024x1024",
            "3:2" => "1536x1024",
            "2:3" => "1024x1536",
            _ => "1024x1024",
        };
        let request = self
            .http
            .as_ref()
            .ok_or("image_provider_not_configured")?
            .post(url)
            .header(reqwest::header::AUTHORIZATION, key);
        let edit = reference.is_some();
        let request = if let Some(reference) = reference {
            use reqwest::multipart::{Form, Part};
            let part = Part::bytes(reference.bytes)
                .file_name(format!("reference.{}", extension(reference.mime)))
                .mime_str(reference.mime.as_str())
                .map_err(|_| "reference_invalid")?;
            let form = Form::new();
            let form = if dalle {
                form.text("response_format", "b64_json")
            } else {
                form
            };
            request.multipart(
                form.text("model", model.to_owned())
                    .text("prompt", prompt.to_owned())
                    .text("size", size)
                    .text("n", "1")
                    .part("image", part),
            )
        } else {
            let mut data = json!({"model":model,"prompt":prompt,"size":size,"n":1});
            if dalle {
                data["response_format"] = json!("b64_json");
            }
            request.json(&data)
        };
        let mut response = request.send().await.map_err(|_| "image_provider_failed")?;
        match response.status().as_u16() {
            200..=299 => {}
            401 | 403 => return Err("image_provider_auth"),
            429 => return Err("image_provider_rate_limited"),
            404 | 405 | 501 if edit => return Err("image_edit_unavailable"),
            400 | 415 | 422 if edit => return Err("image_edit_rejected"),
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
        if body["data"][0]["b64_json"].is_null()
            && let Some(url) = body["data"][0]["url"].as_str()
        {
            return crate::web_fetch::generated_image(url, MAX_IMAGE_BYTES).await;
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn dalle_requests_base64_and_rejects_private_result_urls() {
        let app = axum::Router::new().route(
            "/",
            axum::routing::post(|axum::Json(body): axum::Json<Value>| async move {
                assert_eq!(body["response_format"], "b64_json");
                assert_eq!(body["size"], "1792x1024");
                axum::Json(json!({"data":[{"url":"https://127.0.0.1/private"}]}))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap())
            .parse()
            .unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let drawing = Drawing::new(Arc::new(ModelCredentials::load(&dir.path().join("db"))));
        let error = drawing
            .openai(
                url,
                "Bearer test".parse().unwrap(),
                "dall-e-3",
                "sunrise",
                "3:2",
                None,
            )
            .await
            .unwrap_err();
        server.abort();
        assert_eq!(error, "image_url_denied");
    }
}
