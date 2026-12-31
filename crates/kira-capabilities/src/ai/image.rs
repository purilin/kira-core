use crate::{
    ai::credentials::ModelCredentials,
    platforms::{PlatformSessions, media::validate_image},
    workspace::Workspace,
};
use chat_core::{
    catalog::{EffectKind, ToolSpec, matches_schema},
    config::{ImageGeneration, ImageProvider},
    inbox::Inbox,
    media::{ImageMime, MAX_IMAGE_BYTES},
    turn::{Action, ActionStatus},
};
use kira_ai::image::{GoogleImageGenerator, ImageReference, OpenaiImageOutput};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::sync::{Semaphore, watch};

pub use chat_core::catalog::IMAGE_GENERATE as TOOL;
pub const TARGET: &str = "host:image_generation";
pub const MAX_REFERENCE_IMAGES: usize = 4;
pub const MAX_TOTAL_REFERENCE_BYTES: usize = 24 * 1024 * 1024;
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
        description: "按文字生成一张图，保存到当前会话工作区 generated/ 并默认发回当前会话。".into(),
        usage: "仅在明确要求创作或改图时使用。请顺手提供一个简短可读的 title 作为保存文件名。改图或融合参考图时可传入 1~4 张参考图（单张可用 image_id/reference_path，多张可用 image_ids/reference_paths，支持混用，总数不超过 4 张），并在 prompt 中说明保留、融合和修改的内容。早期图片可用 history_search 找 ID。缺图或失败时询问，勿自行改成文生图。默认自动发回当前会话（send_to_chat=true）；若只需保存不发送则传 send_to_chat=false。如果是创作表情包且希望直接收进表情库复用，可附带简短情绪与画面关键词 sticker。".into(),
        effect: EffectKind::Write,
        activity_kind: None,
        min_role: None,
        input_schema: json!({"type":"object","properties":{
            "prompt":{"type":"string","minLength":1,"maxLength":4000},
            "title":{"type":"string","minLength":1,"maxLength":80,"description":"简短可读的图片标题，用作保存文件名（如 橘猫喝咖啡）。"},
            "aspect_ratio":{"type":"string","enum":ratios},
            "image_id":{"type":"string","minLength":1,"maxLength":64,"description":"本会话单张原图的 image_id，如 img_18_0。直接传 ID，无需先看图或保存。"},
            "image_ids":{"type":"array","maxItems":MAX_REFERENCE_IMAGES,"items":{"type":"string","minLength":1,"maxLength":64},"description":"本会话多张参考图的 image_id 列表（最多 4 张），如 [\"img_18_0\",\"img_18_1\"]。可与 reference_paths 混用，总数不超过 4 张。"},
            "reference_path":{"type":"string","minLength":1,"maxLength":1024,"description":"已保存图片的工作区相对路径，如 generated/example.png。"},
            "reference_paths":{"type":"array","maxItems":MAX_REFERENCE_IMAGES,"items":{"type":"string","minLength":1,"maxLength":1024},"description":"工作区多张已保存图片的相对路径列表（最多 4 张），如 [\"generated/a.png\",\"generated/b.png\"]。可与 image_ids 混用，总数不超过 4 张。"},
            "send_to_chat":{"type":"boolean","description":"生成后是否自动发回当前会话，默认 true。仅保存不发送时传 false。"},
            "sticker":{"type":"string","minLength":1,"maxLength":96,"description":"可选。要把新生成的图片直接收藏进表情库复用时填写简短画面、情绪、适用场景关键词。"}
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
        fields.remove("image_ids");
    }
    if !files {
        fields.remove("reference_path");
        fields.remove("reference_paths");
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

pub(crate) fn has_invalid_reference_args(args: &Value) -> bool {
    let blank_str = |v: &Value| v.as_str().is_some_and(|s| s.trim().is_empty());
    if ["image_id", "reference_path"]
        .iter()
        .any(|key| args.get(*key).is_some_and(blank_str))
    {
        return true;
    }
    ["image_ids", "reference_paths"].iter().any(|key| {
        args.get(*key).is_some_and(|v| {
            v.as_array()
                .is_some_and(|arr| arr.is_empty() || arr.iter().any(blank_str))
        })
    })
}

pub(crate) fn collect_chat_image_ids<'a>(args: &'a Value) -> Vec<&'a str> {
    let mut ids = Vec::new();
    let mut push_unique = |id: &'a str| {
        let id = id.trim();
        if !id.is_empty() && !ids.contains(&id) {
            ids.push(id);
        }
    };
    if let Some(id) = args.get("image_id").and_then(Value::as_str) {
        push_unique(id);
    }
    if let Some(list) = args.get("image_ids").and_then(Value::as_array) {
        for item in list {
            if let Some(id) = item.as_str() {
                push_unique(id);
            }
        }
    }
    ids
}

pub(crate) fn collect_reference_paths<'a>(args: &'a Value) -> Vec<&'a str> {
    let mut paths = Vec::new();
    let mut push_unique = |path: &'a str| {
        let path = path.trim();
        if !path.is_empty() && !paths.contains(&path) {
            paths.push(path);
        }
    };
    if let Some(path) = args.get("reference_path").and_then(Value::as_str) {
        push_unique(path);
    }
    if let Some(list) = args.get("reference_paths").and_then(Value::as_array) {
        for item in list {
            if let Some(path) = item.as_str() {
                push_unique(path);
            }
        }
    }
    paths
}

pub(crate) fn has_chat_reference(args: &Value) -> bool {
    !collect_chat_image_ids(args).is_empty()
}

async fn validate_reference_bytes(bytes: Vec<u8>) -> Result<Reference, &'static str> {
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err("reference_too_large");
    }
    let mime = image_mime(&bytes).ok_or("reference_invalid")?;
    let bytes = validate_image(bytes, mime)
        .await
        .map_err(|_| "reference_invalid")?;
    Ok(Reference { mime, bytes })
}

async fn reference_images(
    inbox: &Inbox,
    workspace: &Arc<Workspace>,
    platforms: &PlatformSessions,
    action: &Action,
    chat_ids: &[&str],
    workspace_paths: &[&str],
) -> Result<Vec<Reference>, &'static str> {
    let total = chat_ids.len() + workspace_paths.len();
    if total == 0 {
        return Ok(Vec::new());
    }
    if total > MAX_REFERENCE_IMAGES {
        return Err("too_many_references");
    }
    let mut refs = Vec::with_capacity(total);
    let mut total_bytes = 0usize;

    for &id in chat_ids {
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
        let reference = if let Some(mime) = media.validated_mime {
            if media.bytes.len() > MAX_IMAGE_BYTES {
                return Err("reference_too_large");
            }
            Reference {
                mime,
                bytes: media.bytes,
            }
        } else {
            validate_reference_bytes(media.bytes).await?
        };
        total_bytes = total_bytes.saturating_add(reference.bytes.len());
        if total_bytes > MAX_TOTAL_REFERENCE_BYTES {
            return Err("reference_too_large");
        }
        refs.push(reference);
    }

    for &path in workspace_paths {
        if Workspace::is_sessions_path(path) {
            return Err("reference_unavailable");
        }
        let origin = action.origin.clone().ok_or("missing_origin")?;
        let workspace = workspace.clone();
        let path = path.to_owned();
        let bytes: Vec<u8> = tokio::task::spawn_blocking(move || {
            workspace.snapshot_bounded_scoped::<{ MAX_IMAGE_BYTES as u64 }>(&origin, &path)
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
        .into();
        let reference = validate_reference_bytes(bytes).await?;
        total_bytes = total_bytes.saturating_add(reference.bytes.len());
        if total_bytes > MAX_TOTAL_REFERENCE_BYTES {
            return Err("reference_too_large");
        }
        refs.push(reference);
    }

    Ok(refs)
}

pub struct Drawing {
    http: std::sync::LazyLock<Option<reqwest::Client>>,
    credentials: Arc<ModelCredentials>,
    slot: Semaphore,
}

enum Backend {
    Google(GoogleImageGenerator),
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
            ImageProvider::GoogleAcp => GoogleImageGenerator::new(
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
                let url = kira_ai::image::openai_image_url(&config.endpoint(), edit)?;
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
        if has_invalid_reference_args(args) {
            return reject("invalid_arguments");
        }
        let ratio = args["aspect_ratio"].as_str().unwrap_or("1:1");
        let chat_ids = collect_chat_image_ids(args);
        let workspace_paths = collect_reference_paths(args);
        if chat_ids.len() + workspace_paths.len() > MAX_REFERENCE_IMAGES {
            return reject("too_many_references");
        }
        let edit = !chat_ids.is_empty() || !workspace_paths.is_empty();
        let backend = match self.backend(&config, edit) {
            Ok(backend) => backend,
            Err(code) => return reject(code),
        };
        let Ok(_slot) = self.slot.try_acquire() else {
            return reject("image_generation_busy");
        };
        let references =
            match reference_images(inbox, &workspace, platforms, action, &chat_ids, &workspace_paths)
                .await
            {
                Ok(references) => references,
                Err(code) => return reject(code),
            };
        // Any source can be withdrawn during transfer or while the provider works.
        let source_available = async || {
            for &id in &chat_ids {
                if !matches!(
                    inbox
                        .action_attachment_source(origin, id, action.action_id)
                        .await,
                    Ok(Some(_))
                ) {
                    return false;
                }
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
        let day = chat_core::clock::utc_today();
        match inbox
            .reserve_image_generation(action.action_id, &day, config.daily_limit)
            .await
        {
            Ok(true) => {}
            Ok(false) => return reject("image_daily_limit"),
            Err(_) => return reject("image_generation_storage"),
        }
        let mut quota_guard = crate::quota::QuotaGuard::new(
            inbox.clone(),
            crate::quota::QuotaKind::ImageGeneration(action.action_id),
        );
        let provider = config.provider;
        let name = format!("kira_{}", uuid::Uuid::new_v4().simple());
        let result = tokio::time::timeout(Duration::from_secs(config.timeout_secs), async {
            match backend {
                Backend::Google(backend) => {
                    let inputs: Vec<(ImageMime, &[u8])> = references
                        .iter()
                        .map(|r| (r.mime, r.bytes.as_slice()))
                        .collect();
                    backend
                        .generate_with_references(prompt, ratio, &name, MAX_IMAGE_BYTES, &inputs)
                        .await
                        .map_err(|reason| {
                            tracing::warn!(
                                event = "image.generation_failed",
                                action_id = action.action_id,
                                %reason
                            );
                            "image_provider_failed"
                        })
                }
                Backend::Openai { url, model, key } => {
                    self.openai(url, key, &model, prompt, ratio, references).await
                }
            }
        })
        .await;
        let bytes = match result {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(code)) => {
                quota_guard.release().await;
                return reject(code);
            }
            Err(_) => {
                quota_guard.release().await;
                return reject("image_provider_timeout");
            }
        };
        let Some(mime) = image_mime(&bytes) else {
            quota_guard.release().await;
            return reject("image_output_invalid");
        };
        let Ok(bytes) = validate_image(bytes, mime).await else {
            quota_guard.release().await;
            return reject("image_output_invalid");
        };
        if !settings.borrow().image_generation.available() {
            quota_guard.release().await;
            return reject("image_generation_disabled");
        }
        match inbox.conversation_blocked(origin).await {
            Ok(false) => {}
            Ok(true) => {
                quota_guard.release().await;
                return reject("conversation_blocked");
            }
            Err(error) => {
                tracing::warn!(event = "image.block_check_failed", action_id = action.action_id, %error);
                quota_guard.release().await;
                return reject("image_generation_storage");
            }
        }
        if !source_available().await {
            quota_guard.release().await;
            return reject("reference_unavailable");
        }
        let extension = mime.extension();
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
        let sticker_desc = args
            .get("sticker")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let sticker_digest = sticker_desc
            .as_ref()
            .map(|_| crate::workspace::stickers::checksum(&bytes));
        let save_origin = origin.clone();
        let save_ws = workspace.clone();
        let sticker_bytes = sticker_desc.as_ref().map(|_| bytes.clone());
        let save_result = tokio::task::spawn_blocking(move || {
            match save_ws
                .stage_attachment_scoped(&save_origin, &primary_path, &bytes)?
                .publish_new()
            {
                Ok(()) => Ok(primary_path),
                Err(err)
                    if err.kind() == std::io::ErrorKind::AlreadyExists
                        && fallback_path != primary_path =>
                {
                    save_ws
                        .stage_attachment_scoped(&save_origin, &fallback_path, &bytes)?
                        .publish_new()?;
                    Ok(fallback_path)
                }
                Err(err) => Err(err),
            }
        })
        .await;
        let Ok(Ok(path)) = save_result else {
            quota_guard.release().await;
            return reject("image_save_failed");
        };
        quota_guard.disarm();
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
        let mut output = json!({
            "path": path,
            "title": title,
            "size_bytes": size,
            "mime": mime.as_str(),
            "provider": provider
        });
        if let (Some(description), Some(digest), Some(raw_sticker)) =
            (sticker_desc, sticker_digest, sticker_bytes)
        {
            if !platforms.reply_media(origin).await.stickers {
                output["sticker_saved"] = json!(false);
                output["sticker_error"] = json!("stickers_unsupported");
            } else {
                let mat_ws = workspace.clone();
                let mat_digest = digest.clone();
                let mat_ext = extension.to_owned();
                match tokio::task::spawn_blocking(move || {
                    mat_ws.materialize_sticker(&raw_sticker, &mat_digest, &mat_ext)
                })
                .await
                {
                    Ok(Ok(sticker_path)) => {
                        if let Ok(Some(sticker_id)) = inbox
                            .save_sticker(None, &sticker_path, &digest, mime.as_str(), &description)
                            .await
                        {
                            output["sticker_id"] = json!(sticker_id);
                        } else {
                            output["sticker_saved"] = json!(false);
                            output["sticker_error"] = json!("invalid_sticker_description");
                        }
                    }
                    _ => {
                        output["sticker_saved"] = json!(false);
                        output["sticker_error"] = json!("sticker_save_failed");
                    }
                }
            }
        }
        ActionStatus::SucceededWith(output)
    }

    async fn openai(
        &self,
        url: reqwest::Url,
        key: reqwest::header::HeaderValue,
        model: &str,
        prompt: &str,
        ratio: &str,
        references: Vec<Reference>,
    ) -> Result<Vec<u8>, &'static str> {
        let client = self.http.as_ref().ok_or("image_provider_not_configured")?;
        let references = references
            .into_iter()
            .map(|r| ImageReference {
                bytes: r.bytes,
                mime: r.mime,
            })
            .collect();
        match kira_ai::image::generate_openai(
            client,
            url,
            key,
            model,
            prompt,
            ratio,
            MAX_IMAGE_BYTES,
            references,
        )
        .await?
        {
            OpenaiImageOutput::Bytes(bytes) => Ok(bytes),
            OpenaiImageOutput::ExternalUrl(link) => {
                let response = crate::web_fetch::public_image(&link).await?;
                kira_ai::image::read_bounded_image(response, MAX_IMAGE_BYTES).await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

        let (title, name) =
            build_image_filename(Some("///:::"), "???", "2026-12-17", "123456", "webp");
        assert_eq!(title, "kira_123456");
        assert_eq!(name, "kira_123456.webp");
    }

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
                    Vec::new(),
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
                Vec::new(),
            )
            .await
            .unwrap_err();
        server.abort();
        assert_eq!(error, "image_url_denied");
    }

    #[test]
    fn rejects_empty_and_whitespace_only_reference_arguments() {
        assert!(has_invalid_reference_args(&json!({"prompt":"x","image_id":"   "})));
        assert!(has_invalid_reference_args(&json!({"prompt":"x","reference_path":"	"})));
        assert!(has_invalid_reference_args(&json!({"prompt":"x","image_ids":[]})));
        assert!(has_invalid_reference_args(&json!({"prompt":"x","image_ids":["img_1_0","  "]})));
        assert!(has_invalid_reference_args(&json!({"prompt":"x","reference_paths":[]})));
        assert!(has_invalid_reference_args(&json!({"prompt":"x","reference_paths":[" "]})));
        assert!(!has_invalid_reference_args(&json!({"prompt":"x","image_ids":["img_1_0"]})));
        assert!(!has_invalid_reference_args(&json!({"prompt":"x"})));
    }

    #[tokio::test]
    async fn dalle_rejects_multiple_reference_images() {
        let dir = tempfile::tempdir().unwrap();
        let drawing = Drawing::new(Arc::new(ModelCredentials::load(&dir.path().join("db"))));
        let url = "http://127.0.0.1:1/v1/images/edits".parse().unwrap();
        let err = drawing
            .openai(
                url,
                "Bearer test".parse().unwrap(),
                "dall-e-3",
                "combine",
                "1:1",
                vec![
                    Reference { mime: ImageMime::Png, bytes: vec![1, 2, 3] },
                    Reference { mime: ImageMime::Png, bytes: vec![4, 5, 6] },
                ],
            )
            .await
            .unwrap_err();
        assert_eq!(err, "image_edit_rejected");
    }
}
