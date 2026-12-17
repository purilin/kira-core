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

pub use chat_core::catalog::IMAGE_GENERATE as TOOL;
pub const TARGET: &str = "host:image_generation";
const RATIOS: &[&str] = &["1:1", "3:2", "2:3", "4:3", "3:4", "16:9", "9:16"];

pub fn spec(provider: ImageProvider) -> ToolSpec {
    let ratios = if provider == ImageProvider::GoogleAcp {
        RATIOS
    } else {
        &RATIOS[..3]
    };
    ToolSpec {
        id: TOOL.into(),
        category: "images".into(),
        description: "按文字生成一张图，保存到共享工作区并默认发回当前会话。".into(),
        usage: "仅在明确要求创作或改图时使用。请顺手提供一个简短可读的 title 作为保存文件名。改图必须带一张指定的参考图，prompt 写出保留和修改的内容。早期图片可用 history_search 找 ID。缺图或失败时询问，勿自行改成文生图。默认自动发回当前会话（send_to_chat=true）；若只需保存不发送则传 send_to_chat=false。".into(),
        effect: EffectKind::Write,
        activity_kind: None,
        min_role: None,
        input_schema: json!({"type":"object","properties":{
            "prompt":{"type":"string","minLength":1,"maxLength":4000},
            "title":{"type":"string","minLength":1,"maxLength":80,"description":"简短可读的图片标题，用作保存文件名（如 橘猫喝咖啡）。"},
            "aspect_ratio":{"type":"string","enum":ratios},
            "image_id":{"type":"string","minLength":1,"maxLength":64,"description":"本会话原图的 image_id，如 img_18_0。直接传 ID，无需先看图或保存。"},
            "reference_path":{"type":"string","minLength":1,"maxLength":1024,"description":"已保存图片的工作区相对路径，如 generated/example.png。与 image_id 二选一。"},
            "send_to_chat":{"type":"boolean","description":"生成后是否自动发回当前会话，默认 true。仅保存不发送时传 false。"}
        },"required":["prompt"],"additionalProperties":false}),
        output_schema: json!({"type":"object"}),
    }
}

pub fn limit_references(spec: &mut ToolSpec, chat: bool, files: bool) {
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
        ImageMime::Gif => "gif",
    }
}

fn sanitize_title(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut prev_sep = false;
    let mut count = 0usize;
    for ch in raw.trim().chars() {
        if count >= max_chars {
            break;
        }
        if ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            continue;
        }
        if ch.is_whitespace() || matches!(ch, ',' | '，' | '。' | '；' | ';' | '!' | '！' | '、') {
            if !out.is_empty() && !prev_sep {
                out.push('_');
                prev_sep = true;
                count += 1;
            }
            continue;
        }
        if ch == '.' && out.is_empty() {
            continue;
        }
        out.push(ch);
        prev_sep = ch == '_';
        count += 1;
    }
    out.trim_matches(|c| c == '_' || c == '.' || c == '-').to_string()
}

pub(crate) fn build_image_filename(
    title: Option<&str>,
    prompt: &str,
    day: &str,
    short_id: &str,
    ext: &str,
) -> (String, String) {
    let clean = title
        .map(|t| sanitize_title(t, 32))
        .filter(|t| !t.is_empty())
        .or_else(|| {
            let clause = prompt
                .lines()
                .next()
                .unwrap_or(prompt)
                .split(['。', '！', '？', '.', '!', '?', '，', ','])
                .next()
                .unwrap_or(prompt);
            let derived = sanitize_title(clause, 24);
            (!derived.is_empty()).then_some(derived)
        });
    match clean {
        Some(label) => (label.clone(), format!("{day}_{label}_{short_id}.{ext}")),
        None => {
            let fallback = format!("kira_{short_id}");
            (fallback.clone(), format!("{fallback}.{ext}"))
        }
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

pub struct Drawing {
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
    pub fn new(credentials: Arc<ModelCredentials>) -> Self {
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

    pub async fn run(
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
            Ok(Err(code)) => {
                let _ = inbox.release_image_generation(action.action_id).await;
                return reject(code);
            }
            Err(_) => {
                let _ = inbox.release_image_generation(action.action_id).await;
                return reject("image_provider_timeout");
            }
        };
        let Some(mime) = image_mime(&bytes) else {
            let _ = inbox.release_image_generation(action.action_id).await;
            return reject("image_output_invalid");
        };
        let Ok(bytes) = validate_image(bytes, mime).await else {
            let _ = inbox.release_image_generation(action.action_id).await;
            return reject("image_output_invalid");
        };
        if !settings.borrow().image_generation.available() {
            let _ = inbox.release_image_generation(action.action_id).await;
            return reject("image_generation_disabled");
        }
        if !matches!(inbox.conversation_blocked(origin).await, Ok(false)) {
            let _ = inbox.release_image_generation(action.action_id).await;
            return reject("conversation_blocked");
        }
        if !source_available().await {
            let _ = inbox.release_image_generation(action.action_id).await;
            return reject("reference_unavailable");
        }
        let extension = extension(mime);
        let full_id = name.strip_prefix("kira_").unwrap_or(&name);
        let short_id = &full_id[..6.min(full_id.len())];
        let (title, filename) = build_image_filename(
            args["title"].as_str(),
            prompt,
            &day,
            short_id,
            extension,
        );
        let primary_path = format!("generated/{filename}");
        let (_, fallback_filename) = build_image_filename(
            args["title"].as_str(),
            prompt,
            &day,
            full_id,
            extension,
        );
        let fallback_path = format!("generated/{fallback_filename}");
        let size = bytes.len();
        let save_result = tokio::task::spawn_blocking(move || {
            match workspace
                .stage_attachment(&primary_path, &bytes)?
                .publish_new()
            {
                Ok(()) => Ok(primary_path),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists && fallback_path != primary_path => {
                    workspace
                        .stage_attachment(&fallback_path, &bytes)?
                        .publish_new()?;
                    Ok(fallback_path)
                }
                Err(err) => Err(err),
            }
        })
        .await;
        let Ok(Ok(path)) = save_result else {
            let _ = inbox.release_image_generation(action.action_id).await;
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
        ActionStatus::SucceededWith(json!({
            "path": path,
            "title": title,
            "size_bytes": size,
            "mime": mime.as_str(),
            "provider": provider
        }))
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
        let client = self.http.as_ref().ok_or("image_provider_not_configured")?;
        let request = client
            .post(url.clone())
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
        let image = &body["data"][0];
        let Some(encoded) = image["b64_json"].as_str().filter(|v| !v.is_empty()) else {
            let link = image["url"].as_str().ok_or("image_output_invalid")?;
            return download_image(client, &url, link).await;
        };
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

// Trust the configured origin only. A new GET carries no bearer key, and
// the drawing client never follows redirects. Other hosts must be public.
async fn download_image(
    client: &reqwest::Client,
    provider: &reqwest::Url,
    link: &str,
) -> Result<Vec<u8>, &'static str> {
    let url = if link.starts_with('/') && !link.starts_with("//") {
        provider.join(link)
    } else {
        reqwest::Url::parse(link)
    }
    .map_err(|_| "image_url_denied")?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("image_url_denied");
    }
    let mut response = if url.origin() == provider.origin() {
        client
            .get(url)
            .header("Accept", "image/png,image/jpeg,image/webp")
            .send()
            .await
            .map_err(|_| "image_download_failed")?
    } else {
        crate::web_fetch::public_image(link).await?
    };
    if response.status() != reqwest::StatusCode::OK {
        return Err("image_download_failed");
    }
    if response
        .content_length()
        .is_some_and(|n| n > MAX_IMAGE_BYTES as u64)
    {
        return Err("image_output_too_large");
    }
    let mut data = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "image_download_failed")?
    {
        if chunk.len() > MAX_IMAGE_BYTES - data.len() {
            return Err("image_output_too_large");
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    #[test]
    fn build_image_filename_sanitizes_title_and_falls_back_to_prompt() {
        let (title, name) = build_image_filename(
            Some("  橘猫/喝:咖啡? "),
            "an orange cat",
            "2026-12-17",
            "a1b2c3",
            "png",
        );
        assert_eq!(title, "橘猫喝咖啡");
        assert_eq!(name, "2026-12-17_橘猫喝咖啡_a1b2c3.png");

        let (title, name) = build_image_filename(
            None,
            "赛博朋克东京雨夜，霓虹灯倒影",
            "2026-12-17",
            "deadbe",
            "jpg",
        );
        assert_eq!(title, "赛博朋克东京雨夜");
        assert_eq!(name, "2026-12-17_赛博朋克东京雨夜_deadbe.jpg");

        let (title, name) = build_image_filename(Some("///:::"), "???", "2026-12-17", "123456", "webp");
        assert_eq!(title, "kira_123456");
        assert_eq!(name, "kira_123456.webp");
    }

    use super::*;
    #[tokio::test]
    async fn local_provider_can_return_absolute_or_relative_images_without_leaking_auth() {
        use axum::{
            Router,
            http::{HeaderMap, header},
            response::Redirect,
            routing::{get, post},
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let api = reqwest::Url::parse(&format!("{origin}/v1/images/generations")).unwrap();
        let app = Router::new()
            .route(
                "/v1/images/generations",
                post(
                    |headers: HeaderMap, axum::Json(body): axum::Json<Value>| async move {
                        assert_eq!(headers[header::AUTHORIZATION], "Bearer private");
                        axum::Json(json!({"data":[{"url":body["prompt"],"b64_json":""}]}))
                    },
                ),
            )
            .route(
                "/result",
                get(|headers: HeaderMap| async move {
                    assert!(!headers.contains_key(header::AUTHORIZATION));
                    "image bytes"
                }),
            )
            .route(
                "/redirect",
                get(|| async { Redirect::temporary("/result") }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let drawing = Drawing::new(Arc::new(ModelCredentials::load(&dir.path().join("db"))));
        for (link, expected) in [
            (
                format!("{origin}/result?sig=abc"),
                Ok(b"image bytes".to_vec()),
            ),
            ("/result".into(), Ok(b"image bytes".to_vec())),
            ("/redirect".into(), Err("image_download_failed")),
            ("http://127.0.0.1:1/result".into(), Err("image_url_denied")),
            (
                origin.replace("http://", "http://user:pass@"),
                Err("image_url_denied"),
            ),
        ] {
            let result = drawing
                .openai(
                    api.clone(),
                    "Bearer private".parse().unwrap(),
                    "gpt-image-1",
                    &link,
                    "1:1",
                    None,
                )
                .await;
            assert_eq!(result, expected);
        }
        server.abort();
    }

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
