//! Stateless image generation and editing capability clients.
//!
//! Covers both Google ACP drawing (`GoogleImageGenerator`) and OpenAI-compatible
//! HTTP image endpoints (`/images/generations` and `/images/edits`).

use base64::{Engine, engine::general_purpose::STANDARD};
use chat_core::media::ImageMime;
use serde_json::{Value, json};

pub use crate::google_acp::GoogleImageGenerator;

pub struct ImageReference {
    pub bytes: Vec<u8>,
    pub mime: ImageMime,
}

/// Result of an OpenAI-compatible image request.
///
/// Same-origin image links are downloaded directly without forwarding the bearer key;
/// cross-origin URLs are returned as `ExternalUrl` so the host layer can enforce its
/// own public-network SSRF policy before downloading.
pub enum OpenaiImageOutput {
    Bytes(Vec<u8>),
    ExternalUrl(String),
}

/// Build an OpenAI-compatible image generation or editing endpoint URL.
pub fn openai_image_url(base_endpoint: &str, edit: bool) -> Result<reqwest::Url, &'static str> {
    reqwest::Url::parse(&format!(
        "{}/images/{}",
        base_endpoint.trim_end_matches('/'),
        if edit { "edits" } else { "generations" }
    ))
    .ok()
    .filter(|url| url.host().is_some() && url.username().is_empty() && url.password().is_none())
    .ok_or("image_endpoint_invalid")
}

/// Invoke an OpenAI-compatible `/images/generations` or `/images/edits` endpoint.
pub async fn generate_openai(
    client: &reqwest::Client,
    url: reqwest::Url,
    key: reqwest::header::HeaderValue,
    model: &str,
    prompt: &str,
    ratio: &str,
    max_bytes: usize,
    references: Vec<ImageReference>,
) -> Result<OpenaiImageOutput, &'static str> {
    let dalle = matches!(model, "dall-e-2" | "dall-e-3");
    if dalle && references.len() > 1 {
        return Err("image_edit_rejected");
    }
    let size = match ratio {
        "3:2" if model == "dall-e-3" => "1792x1024",
        "2:3" if model == "dall-e-3" => "1024x1792",
        _ if dalle => "1024x1024",
        "3:2" => "1536x1024",
        "2:3" => "1024x1536",
        _ => "1024x1024",
    };
    let request = client
        .post(url.clone())
        .header(reqwest::header::AUTHORIZATION, key);
    let edit = !references.is_empty();
    let request = if edit {
        use reqwest::multipart::{Form, Part};
        let multi = references.len() > 1;
        let mut form = Form::new();
        if dalle {
            form = form.text("response_format", "b64_json");
        }
        form = form
            .text("model", model.to_owned())
            .text("prompt", prompt.to_owned())
            .text("size", size)
            .text("n", "1");
        for (index, reference) in references.into_iter().enumerate() {
            let filename = if multi {
                format!("reference_{index}.{}", reference.mime.extension())
            } else {
                format!("reference.{}", reference.mime.extension())
            };
            let part = Part::bytes(reference.bytes)
                .file_name(filename)
                .mime_str(reference.mime.as_str())
                .map_err(|_| "reference_invalid")?;
            let field = if multi { "image[]" } else { "image" };
            form = form.part(field, part);
        }
        request.multipart(form)
    } else {
        let mut data = json!({"model": model, "prompt": prompt, "size": size, "n": 1});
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
    let limit = max_bytes.div_ceil(3) * 4 + 64 * 1024;
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "image_provider_failed")?
    {
        if body.len() + chunk.len() > limit {
            return Err("image_output_too_large");
        }
        body.extend_from_slice(&chunk);
    }
    let body: Value = serde_json::from_slice(&body).map_err(|_| "image_output_invalid")?;
    let image = &body["data"][0];
    let Some(encoded) = image["b64_json"].as_str().filter(|v| !v.is_empty()) else {
        let link = image["url"].as_str().ok_or("image_output_invalid")?;
        return resolve_image_link(client, &url, link, max_bytes).await;
    };
    if encoded.len() > max_bytes.div_ceil(3) * 4 {
        return Err("image_output_too_large");
    }
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|_| "image_output_invalid")?;
    if bytes.len() > max_bytes {
        return Err("image_output_too_large");
    }
    Ok(OpenaiImageOutput::Bytes(bytes))
}

/// Trust the configured origin only. A new GET carries no bearer key, and
/// the drawing client never follows redirects. Cross-origin links are returned
/// to the caller for host-level public-network SSRF validation.
async fn resolve_image_link(
    client: &reqwest::Client,
    provider: &reqwest::Url,
    link: &str,
    max_bytes: usize,
) -> Result<OpenaiImageOutput, &'static str> {
    let url = if link.starts_with('/') && !link.starts_with("//") {
        provider.join(link)
    } else {
        reqwest::Url::parse(link)
    }
    .map_err(|_| "image_url_denied")?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("image_url_denied");
    }
    if url.origin() != provider.origin() {
        return Ok(OpenaiImageOutput::ExternalUrl(link.to_owned()));
    }
    let response = client
        .get(url)
        .header("Accept", "image/png,image/jpeg,image/webp")
        .send()
        .await
        .map_err(|_| "image_download_failed")?;
    read_bounded_image(response, max_bytes)
        .await
        .map(OpenaiImageOutput::Bytes)
}

/// Read an HTTP image response body up to `max_bytes`.
pub async fn read_bounded_image(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, &'static str> {
    if response.status() != reqwest::StatusCode::OK {
        return Err("image_download_failed");
    }
    if response
        .content_length()
        .is_some_and(|n| n > max_bytes as u64)
    {
        return Err("image_output_too_large");
    }
    let mut data = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "image_download_failed")?
    {
        if chunk.len() > max_bytes - data.len() {
            return Err("image_output_too_large");
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}
