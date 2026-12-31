//! Stream a public HTTPS file into workspace `download/` with pinned DNS,
//! extension whitelist, forced readable naming, and atomic NOREPLACE publish.
use crate::{
    tools::web_fetch::{pinned_client, resolve_redirect, validate_url},
    workspace::Workspace,
};
use chat_core::{
    catalog::{EffectKind, ToolSpec, matches_schema},
    config::Tools,
    turn::{Action, ActionStatus},
};
use reqwest::Url;
use serde_json::{Value, json};
use std::{io::Write, sync::Arc, time::Duration};

pub const TOOL: &str = "web_download";
const HEADER_TIMEOUT: Duration = Duration::from_secs(60);
const CHUNK_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(30 * 60);

pub fn spec(browse: bool, max_mb: u64, ttl_hours: u64) -> ToolSpec {
    ToolSpec {
        id: TOOL.into(),
        category: "web".into(),
        effect: EffectKind::Write,
        description: format!(
            "将公网 HTTPS 链接中的文件流式下载到当前会话工作区 download/ 目录（单文件上限 {max_mb} MiB，{ttl_hours} 小时后自动清理）。"
        ),
        usage: if browse {
            "必须提供一个简短可读的 name 作为重命名后的文件名（可不带后缀，服务端会按白名单校验并自动补齐安全扩展名）。下载文件落在 download/ 临时区，确认需长期保存时请调用 workspace_move 移到 collections/ 或 notes/ 等目录。"
        } else {
            "只下载本轮用户给出的链接或 web_search/web_fetch 返回的链接，最多跟随 8 次安全 HTTPS 重定向。必须提供简短可读的 name 作为重命名后的文件名；需长期保存时请调用 workspace_move 移出 download/。"
        }
        .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "url": {"type": "string", "minLength": 1, "maxLength": 2048},
                "name": {"type": "string", "minLength": 1, "maxLength": 80, "description": "简短可读的新文件名（如 bevy_020_guide 或 橘猫壁纸），服务端会自动清洗并补齐允许的扩展名。"}
            },
            "required": ["url", "name"],
            "additionalProperties": false
        }),
        output_schema: json!({"type": "object"}),
        activity_kind: None,
        min_role: None,
    }
}

fn is_real_extension(ext: &str) -> bool {
    !ext.is_empty()
        && ext.len() <= 16
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        && ext.bytes().any(|b| b.is_ascii_alphabetic())
}

fn extract_extension(name: &str) -> Option<String> {
    let base = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(name)
        .trim()
        .trim_end_matches('.');
    let (_, ext) = base.rsplit_once('.')?;
    let ext = ext.trim().to_ascii_lowercase();
    if is_real_extension(&ext) {
        Some(ext)
    } else {
        None
    }
}

fn strip_extension(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && is_real_extension(ext) => stem,
        _ => name,
    }
}

fn sanitize_stem(raw: &str, max_chars: usize) -> String {
    let base = raw
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(raw.trim());
    let stem = strip_extension(base);
    let mut out = String::new();
    let mut prev_sep = false;
    let mut count = 0usize;
    const MAX_STEM_BYTES: usize = 180;
    for ch in stem.chars() {
        if count >= max_chars || out.len() + ch.len_utf8() > MAX_STEM_BYTES {
            break;
        }
        if ch.is_control()
            || matches!(
                ch,
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0'
            )
        {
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
    let cleaned = out.trim_matches(|c| c == '_' || c == '.' || c == '-');
    let cleaned = cleaned.strip_prefix(".kira-tmp-").unwrap_or(cleaned);
    let cleaned = cleaned.strip_prefix("kira-tmp-").unwrap_or(cleaned);
    cleaned.to_owned()
}

fn percent_decode_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn content_disposition_filename(header: Option<&str>) -> Option<String> {
    let header = header?;
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;
    for (i, ch) in header.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            ';' if !in_quotes => {
                parts.push(header[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(header[start..].trim());

    for part in parts.iter().skip(1) {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case("filename*") {
            let value = v.trim().trim_matches('"');
            let encoded = value.split("''").nth(1).unwrap_or(value);
            if let Some(decoded) = percent_decode_utf8(encoded)
                && !decoded.trim().is_empty()
            {
                return Some(decoded);
            }
        }
    }
    for part in parts.iter().skip(1) {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case("filename") {
            let value = v.trim().trim_matches('"').trim();
            if !value.is_empty() {
                return Some(value.to_owned());
            }
        }
    }
    None
}

fn url_basename(url: &Url) -> Option<String> {
    url.path_segments()
        .and_then(|mut s| s.next_back())
        .filter(|s| !s.is_empty())
        .map(|seg| percent_decode_utf8(seg).unwrap_or_else(|| seg.to_owned()))
}

fn mime_to_extension(mime: &str) -> Option<&'static str> {
    match mime {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        "image/bmp" => Some("bmp"),
        "image/svg+xml" => Some("svg"),
        "image/x-icon" | "image/vnd.microsoft.icon" => Some("ico"),
        "image/avif" => Some("avif"),
        "image/heic" => Some("heic"),
        "application/pdf" => Some("pdf"),
        "application/msword" => Some("doc"),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => Some("docx"),
        "application/vnd.ms-excel" => Some("xls"),
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => Some("xlsx"),
        "application/vnd.ms-powerpoint" => Some("ppt"),
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => Some("pptx"),
        "application/epub+zip" => Some("epub"),
        "application/rtf" | "text/rtf" => Some("rtf"),
        "text/plain" => Some("txt"),
        "text/markdown" => Some("md"),
        "text/csv" => Some("csv"),
        "text/tab-separated-values" => Some("tsv"),
        "application/json" => Some("json"),
        "application/x-ndjson" | "application/jsonl" => Some("jsonl"),
        "application/yaml" | "text/yaml" | "application/x-yaml" => Some("yaml"),
        "application/toml" => Some("toml"),
        "application/xml" | "text/xml" => Some("xml"),
        "text/html" => Some("html"),
        "text/css" => Some("css"),
        "audio/mpeg" => Some("mp3"),
        "audio/wav" | "audio/x-wav" => Some("wav"),
        "audio/flac" => Some("flac"),
        "audio/ogg" => Some("ogg"),
        "audio/opus" => Some("opus"),
        "audio/mp4" | "audio/x-m4a" => Some("m4a"),
        "audio/aac" => Some("aac"),
        "video/mp4" => Some("mp4"),
        "video/webm" => Some("webm"),
        "video/x-matroska" => Some("mkv"),
        "video/quicktime" => Some("mov"),
        "application/zip" => Some("zip"),
        "application/x-tar" => Some("tar"),
        "application/gzip" => Some("gz"),
        "application/x-bzip2" => Some("bz2"),
        "application/x-xz" => Some("xz"),
        "application/x-7z-compressed" => Some("7z"),
        "application/vnd.rar" | "application/x-rar-compressed" => Some("rar"),
        "font/ttf" => Some("ttf"),
        "font/otf" => Some("otf"),
        "font/woff" => Some("woff"),
        "font/woff2" => Some("woff2"),
        "application/zstd" => Some("zst"),
        "image/tiff" => Some("tiff"),
        "image/heif" => Some("heif"),
        "image/jxl" => Some("jxl"),
        "model/gltf-binary" => Some("glb"),
        "model/gltf+json" => Some("gltf"),
        "text/calendar" => Some("ics"),
        "text/vcard" => Some("vcf"),
        "application/geo+json" => Some("geojson"),
        _ => None,
    }
}

fn query_filename(url: &Url) -> Option<String> {
    for (k, v) in url.query_pairs() {
        let key = k.to_ascii_lowercase();
        if key == "filename" || key == "file" {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        } else if key == "response-content-disposition"
            && let Some(name) = content_disposition_filename(Some(&v))
        {
            return Some(name);
        }
    }
    None
}

fn resolve_extension(
    requested_name: &str,
    cd_filename: Option<&str>,
    url: &Url,
    mime: &str,
    allowed: &[String],
) -> Result<String, &'static str> {
    let is_allowed = |ext: &str| allowed.iter().any(|a| a.eq_ignore_ascii_case(ext));
    let cd_ext = cd_filename.and_then(extract_extension);
    let query_ext = query_filename(url).as_deref().and_then(extract_extension);
    let url_ext = url_basename(url).as_deref().and_then(extract_extension);
    let name_ext = extract_extension(requested_name);

    // Reject if the remote source explicitly declares a disallowed extension
    // (prevents .exe/.sh served with application/octet-stream or text/plain).
    if let Some(ref ext) = cd_ext
        && !is_allowed(ext)
    {
        return Err("extension_not_allowed");
    }
    if cd_ext.is_none()
        && let Some(ref ext) = query_ext
        && !is_allowed(ext)
    {
        return Err("extension_not_allowed");
    }
    if cd_ext.is_none()
        && let Some(ref ext) = url_ext
        && !is_allowed(ext)
    {
        return Err("extension_not_allowed");
    }
    if let Some(ref ext) = name_ext
        && !is_allowed(ext)
    {
        return Err("extension_not_allowed");
    }

    if let Some(ext) = name_ext.or(cd_ext).or(query_ext).or(url_ext) {
        return Ok(ext);
    }
    if let Some(ext) = mime_to_extension(mime)
        && is_allowed(ext)
    {
        return Ok(ext.to_owned());
    }
    Err("extension_not_allowed")
}

async fn download_request(url: &Url) -> Result<reqwest::Response, &'static str> {
    let host = url.domain().ok_or("domain_required")?;
    tokio::time::timeout(HEADER_TIMEOUT, async {
        let client = pinned_client(host, None).await?;
        client
            .get(url.clone())
            .send()
            .await
            .map_err(|_| "request_failed")
    })
    .await
    .map_err(|_| "timeout")?
}

async fn perform_download(
    workspace: Arc<Workspace>,
    origin: chat_core::catalog::Scope,
    tools: &Tools,
    input_url: &str,
    requested_name: &str,
) -> Result<Value, &'static str> {
    let stem = sanitize_stem(requested_name, 64);
    if stem.is_empty() {
        return Err("invalid_filename");
    }
    let max_bytes = tools.web_download_max_mb.saturating_mul(1024 * 1024);
    if max_bytes == 0 {
        return Err("download_disabled");
    }

    let mut url = validate_url(input_url)?;
    let mut response = download_request(&url).await?;
    for _ in 0..8 {
        if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            break;
        }
        let target = response
            .headers()
            .get("location")
            .and_then(|s| s.to_str().ok())
            .ok_or("invalid_redirect")?;
        url = resolve_redirect(&url, target)?;
        response = download_request(&url).await?;
    }
    if response.status().is_redirection() {
        return Err("redirect_limit");
    }
    if !response.status().is_success() {
        return Err("http_error");
    }
    if let Some(len) = response.content_length()
        && len > max_bytes
    {
        return Err("file_too_large");
    }

    let mime = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let cd_filename = content_disposition_filename(
        response
            .headers()
            .get("content-disposition")
            .and_then(|v| v.to_str().ok()),
    );
    let ext = resolve_extension(
        requested_name,
        cd_filename.as_deref(),
        &url,
        &mime,
        &tools.web_download_allowed_extensions,
    )?;

    let primary_name = format!("{stem}.{ext}");
    let short_id = &uuid::Uuid::new_v4().simple().to_string()[..6];
    let fallback_name = format!("{stem}_{short_id}.{ext}");

    let ws_stage = workspace.clone();
    let stage_name = primary_name.clone();
    let stage_origin = origin.clone();
    let mut staging = tokio::task::spawn_blocking(move || {
        ws_stage.begin_download_scoped(&stage_origin, &stage_name)
    })
        .await
        .map_err(|_| "download_save_failed")?
        .map_err(|_| "download_save_failed")?;

    let mut written: u64 = 0;
    loop {
        let next = tokio::time::timeout(CHUNK_IDLE_TIMEOUT, response.chunk())
            .await
            .map_err(|_| "timeout")?
            .map_err(|_| "read_failed")?;
        let Some(chunk) = next else {
            break;
        };
        written = written
            .checked_add(chunk.len() as u64)
            .ok_or("file_too_large")?;
        if written > max_bytes {
            return Err("file_too_large");
        }
        let mut file = staging.take_file().ok_or("download_save_failed")?;
        let write_res = tokio::task::spawn_blocking(move || {
            file.write_all(&chunk)?;
            Ok::<_, std::io::Error>(file)
        })
        .await
        .map_err(|_| "download_save_failed")?;
        match write_res {
            Ok(file) => staging.put_file(file),
            Err(_) => return Err("download_save_failed"),
        }
    }
    if written == 0 {
        return Err("empty_file");
    }

    let final_name = tokio::task::spawn_blocking(move || {
        match staging.publish_as(&primary_name) {
            Ok(()) => Ok(primary_name),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                staging.publish_as(&fallback_name)?;
                Ok(fallback_name)
            }
            Err(err) => Err(err),
        }
    })
    .await
    .map_err(|_| "download_save_failed")?
    .map_err(|_| "download_save_failed")?;

    Ok(json!({
        "path": format!("download/{final_name}"),
        "url": url.as_str(),
        "size_bytes": written,
        "extension": ext,
        "mime": if mime.is_empty() { Value::Null } else { json!(mime) },
        "ttl_hours": tools.web_download_ttl_hours,
    }))
}

pub async fn run(
    mut action: Action,
    workspace: Option<Arc<Workspace>>,
    tools: &Tools,
) -> ActionStatus {
    let required = action
        .arguments
        .as_mut()
        .and_then(Value::as_object_mut)
        .and_then(|args| args.remove("_browse"))
        .is_some();
    if required && !tools.web_browse {
        return ActionStatus::RejectedWith(json!({"code": "browse_disabled"}));
    }
    let Some(workspace) = workspace else {
        return ActionStatus::RejectedWith(json!({"code": "workspace_disabled"}));
    };
    let Some(origin) = action.origin.clone() else {
        return ActionStatus::RejectedWith(json!({"code": "missing_origin"}));
    };
    let spec = spec(
        tools.web_browse,
        tools.web_download_max_mb,
        tools.web_download_ttl_hours,
    );
    let Some(args) = action.arguments.as_ref().filter(|v| {
        action.tool.as_deref() == Some(TOOL)
            && action.effect == Some(spec.effect)
            && matches_schema(v, &spec.input_schema)
    }) else {
        return ActionStatus::Rejected;
    };
    let url = args["url"].as_str().unwrap_or_default();
    let name = args["name"].as_str().unwrap_or_default();
    match tokio::time::timeout(
        TOTAL_TIMEOUT,
        perform_download(workspace, origin, tools, url, name),
    )
    .await
    .unwrap_or(Err("timeout"))
    {
        Ok(data) => ActionStatus::checked_output(data, &spec.output_schema),
        Err(code) => ActionStatus::RejectedWith(json!({"code": code})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_and_extension_whitelist_block_disallowed_remote_types() {
        let allowed = vec!["pdf".into(), "png".into(), "txt".into(), "zip".into()];
        let url_exe = Url::parse("https://example.org/files/installer.exe").unwrap();
        assert_eq!(
            resolve_extension("readme", None, &url_exe, "text/plain", &allowed),
            Err("extension_not_allowed")
        );
        let url_pdf = Url::parse("https://example.org/files/report.pdf").unwrap();
        assert_eq!(
            resolve_extension("季度报告", None, &url_pdf, "application/pdf", &allowed),
            Ok("pdf".into())
        );
        let url_noext = Url::parse("https://example.org/download?id=42").unwrap();
        assert_eq!(
            resolve_extension("壁纸", None, &url_noext, "image/png", &allowed),
            Ok("png".into())
        );
        assert_eq!(
            resolve_extension("bad.sh", None, &url_noext, "text/plain", &allowed),
            Err("extension_not_allowed")
        );
        assert_eq!(
            resolve_extension(
                "notes",
                Some("script.sh"),
                &url_noext,
                "text/plain",
                &allowed
            ),
            Err("extension_not_allowed")
        );
        assert_eq!(sanitize_stem("  ../../季度/报告:v1.pdf  ", 64), "报告v1");
        assert_eq!(sanitize_stem("download/bevy.020.zip", 64), "bevy.020");
        let ver_url = Url::parse("https://github.com/org/repo/releases/tag/v1.2.3").unwrap();
        assert_eq!(
            resolve_extension("release_notes", Some("notes.pdf"), &ver_url, "application/pdf", &allowed),
            Ok("pdf".into())
        );
        let q_url = Url::parse("https://cdn.example.org/dl?filename=archive.zip").unwrap();
        assert_eq!(
            resolve_extension("pack", None, &q_url, "application/octet-stream", &allowed),
            Ok("zip".into())
        );
        let bypass_url = Url::parse("https://example.org/malware.exe?filename=safe.pdf").unwrap();
        assert_eq!(
            resolve_extension("doc", None, &bypass_url, "application/pdf", &allowed),
            Err("extension_not_allowed")
        );
    }

    #[test]
    fn content_disposition_parses_quoted_and_rfc5987() {
        assert_eq!(
            content_disposition_filename(Some("attachment; filename=\"guide.pdf\"")),
            Some("guide.pdf".into())
        );
        assert_eq!(
            content_disposition_filename(Some(
                "attachment; filename*=UTF-8''hello%20world.txt"
            )),
            Some("hello world.txt".into())
        );
    }
}
