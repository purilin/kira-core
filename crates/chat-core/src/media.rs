//! Platform-neutral image sources and ordered model input for a selected turn.

use crate::{
    catalog::Scope,
    event::Event,
    inbox::{Inbox, PendingEvent},
    turn::CatalogProvider,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};
use tokio::time::{Instant, timeout_at};

pub const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_IMAGE_PIXELS: u64 = 16_000_000;
pub const MAX_IMAGES_PER_TURN: usize = 2;
pub const IMAGE_TIMEOUT: Duration = Duration::from_secs(3);
pub(crate) const MAX_PARTS_PER_EVENT: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageMime {
    Png,
    Jpeg,
}

impl ImageMime {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
        }
    }
}

#[derive(Clone)]
pub struct ImageRequest {
    pub scope: Scope,
    pub external_event_id: String,
    pub part_index: usize,
    pub media_ref: String,
    pub mime: ImageMime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageStatus {
    Unavailable,
    Expired,
    TooLarge,
    Timeout,
    Invalid,
    Unsupported,
    NotSelected,
}

impl ImageStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::Expired => "expired",
            Self::TooLarge => "too_large",
            Self::Timeout => "timeout",
            Self::Invalid => "invalid",
            Self::Unsupported => "unsupported",
            Self::NotSelected => "not_selected",
        }
    }
}

pub enum InputPart {
    Text(String),
    Image { mime: ImageMime, bytes: Vec<u8> },
}

enum Content<'a> {
    Text(&'a str),
    Image(Result<ImageRequest, ImageStatus>),
    Other,
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.trim().is_empty())
}

fn parse_parts<'a>(scope: &Scope, event: &'a Event) -> Option<Vec<Content<'a>>> {
    let parts = event.content.get("parts")?.as_array()?;
    let mut parsed = Vec::new();
    if !parts
        .iter()
        .take(MAX_PARTS_PER_EVENT)
        .any(|part| part["type"] == "text" && text(&part["text"]).is_some())
        && let Some(fallback) = text(&event.content["text"])
    {
        parsed.push(Content::Text(fallback));
    }
    parsed.extend(
        parts
            .iter()
            .take(MAX_PARTS_PER_EVENT)
            .enumerate()
            .map(|(index, part)| match part["type"].as_str() {
                Some("text") => text(&part["text"]).map_or(Content::Other, Content::Text),
                Some("image") => Content::Image(image_request(scope, event, index, part)),
                _ => Content::Other,
            }),
    );
    if parts.len() > MAX_PARTS_PER_EVENT {
        parsed.push(Content::Other);
    }
    Some(parsed)
}

fn image_request(
    scope: &Scope,
    event: &Event,
    index: usize,
    part: &Value,
) -> Result<ImageRequest, ImageStatus> {
    let mime = match part["mime"].as_str() {
        Some("image/png") => ImageMime::Png,
        Some("image/jpeg") => ImageMime::Jpeg,
        _ => return Err(ImageStatus::Unsupported),
    };
    let media_ref = part["media_ref"]
        .as_str()
        .filter(|value| !value.trim().is_empty() && value.len() <= 256)
        .ok_or(ImageStatus::Invalid)?;
    if part["size_bytes"]
        .as_u64()
        .is_some_and(|size| size > MAX_IMAGE_BYTES as u64)
    {
        return Err(ImageStatus::TooLarge);
    }
    Ok(ImageRequest {
        scope: scope.clone(),
        external_event_id: event.external_event_id.clone(),
        part_index: index,
        media_ref: media_ref.to_owned(),
        mime,
    })
}

pub(crate) fn history_content(content: &Value) -> Option<Value> {
    let field = content.get("parts")?;
    let parts = field.as_array().map(Vec::as_slice).unwrap_or_default();
    let mut history = Vec::new();
    for part in parts.iter().take(MAX_PARTS_PER_EVENT) {
        match part["type"].as_str() {
            Some("text") => {
                if let Some(text) = text(&part["text"]) {
                    history.push(json!({"type":"text", "text":text}));
                }
            }
            Some("image") => history.push(json!({"type":"image","status":"history"})),
            _ => history.push(json!({"type":"unknown","status":"unsupported"})),
        }
    }
    if !history.iter().any(|part| part["type"] == "text")
        && let Some(fallback) = text(&content["text"])
    {
        history.insert(0, json!({"type":"text", "text":fallback}));
    }
    Some(json!({"parts": history}))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ImageSource {
    pub seq: i64,
    pub part_index: i64,
    pub used: bool,
}

impl ImageSource {
    fn key(&self) -> (i64, i64) {
        (self.seq, self.part_index)
    }
}

pub(crate) struct TurnMedia {
    pub(crate) parts: Vec<InputPart>,
    pub(crate) sources: Vec<ImageSource>,
}

impl TurnMedia {
    pub(crate) async fn prepare(
        inbox: &Inbox,
        runtime: &impl CatalogProvider,
        scope: &Scope,
        batch: &[PendingEvent],
        metadata: impl FnOnce() -> Value + Send,
        images_enabled: bool,
        resume: Option<&[ImageSource]>,
    ) -> Result<Option<Self>, sqlx::Error> {
        let mut references = BTreeMap::new();
        for source in batch {
            if source.event.kind == "message"
                && let Some(target) = source.event.conversation_options.relates_to.as_deref()
                && let Some(referenced) = inbox.referenced_media(scope, target, source.seq).await?
            {
                references.insert(referenced.seq, referenced);
            }
        }
        let mut events: BTreeMap<_, _> = references
            .values()
            .map(|source| (source.seq, &source.event))
            .collect();
        events.extend(batch.iter().map(|source| (source.seq, &source.event)));
        let parsed: BTreeMap<_, _> = events
            .iter()
            .filter_map(|(&seq, event)| parse_parts(scope, event).map(|parts| (seq, parts)))
            .collect();
        if parsed.is_empty() {
            return Ok(None);
        }
        let mut candidates = Vec::new();
        if images_enabled {
            let sequences = references.keys().rev().copied().chain(
                batch
                    .iter()
                    .rev()
                    .filter(|source| !references.contains_key(&source.seq))
                    .map(|source| source.seq),
            );
            for seq in sequences {
                if let Some(parts) = parsed.get(&seq) {
                    for part in parts {
                        if let Content::Image(Ok(request)) = part {
                            candidates.push(((seq, request.part_index as i64), request));
                        }
                    }
                }
            }
        }

        let mut sources = resume.map(<[_]>::to_vec).unwrap_or_default();
        let mut fetch = Vec::new();
        let mut replies = BTreeMap::new();
        for (key, request) in candidates {
            if resume.is_some() && !sources.iter().any(|source| source.key() == key) {
                continue;
            }
            if inbox.image_source_invalidated(key.0).await? {
                tracing::info!(
                    event = "media.skipped",
                    source_event_seq = key.0,
                    part_index = key.1,
                    reason = "source_invalidated"
                );
                replies.insert(key, Err(ImageStatus::Unavailable));
                continue;
            }
            if resume.is_none() {
                sources.push(ImageSource {
                    seq: key.0,
                    part_index: key.1,
                    used: false,
                });
            }
            fetch.push((key, request));
            if fetch.len() == MAX_IMAGES_PER_TURN {
                break;
            }
        }
        let deadline = Instant::now() + IMAGE_TIMEOUT;
        let received =
            futures_util::future::join_all(fetch.into_iter().map(|(key, request)| async move {
                let result = timeout_at(deadline, runtime.fetch_image(request))
                    .await
                    .unwrap_or(Err(ImageStatus::Timeout));
                (key, result)
            }))
            .await;
        let invalidated = inbox
            .invalidated_image_sources(
                received
                    .iter()
                    .filter_map(|(key, result)| result.is_ok().then_some(key.0)),
            )
            .await?;
        for (key, result) in received {
            let result = match result {
                Ok(bytes) if bytes.len() > MAX_IMAGE_BYTES => Err(ImageStatus::TooLarge),
                Ok(_) if invalidated.contains(&key.0) => Err(ImageStatus::Unavailable),
                result => result,
            };
            if result.is_ok()
                && let Some(source) = sources.iter_mut().find(|source| source.key() == key)
            {
                source.used = true;
            }
            tracing::info!(
                event = "media.resolved",
                source_event_seq = key.0,
                part_index = key.1,
                status = match &result {
                    Ok(_) => "ready",
                    Err(status) => status.as_str(),
                }
            );
            replies.insert(key, result);
        }

        let mut metadata = metadata();
        if let Some(history) = metadata["history"].as_array_mut() {
            history.retain(|item| {
                item["role"] != "participant"
                    || !references.values().any(|event| {
                        item["content"]["external_event_id"] == event.event.external_event_id
                    })
            });
        }
        let mut output = vec![InputPart::Text(metadata.to_string())];
        for (seq, event) in events {
            let Some(parts) = parsed.get(&seq) else {
                output.push(InputPart::Text(
                    crate::model::event_for_prompt(event).to_string(),
                ));
                continue;
            };
            let mut label = json!(event);
            label
                .as_object_mut()
                .expect("event is an object")
                .remove("content");
            if references.contains_key(&seq) && !batch.iter().any(|source| source.seq == seq) {
                label["source"] = json!("quoted_message");
            }
            output.push(InputPart::Text(label.to_string()));
            let mut text_bytes = 0;
            for part in parts {
                match part {
                    Content::Text(text) => {
                        let len = text.floor_char_boundary(
                            text.len().min(2048usize.saturating_sub(text_bytes)),
                        );
                        if len > 0 {
                            output.push(InputPart::Text(text[..len].to_owned()));
                            text_bytes += len;
                        }
                        if len < text.len() && text_bytes < 2048 {
                            output.push(InputPart::Text("[text truncated]".into()));
                            text_bytes = 2048;
                        }
                    }
                    Content::Image(Ok(request)) => {
                        let key = (seq, request.part_index as i64);
                        match replies.remove(&key) {
                            Some(Ok(bytes)) => output.push(InputPart::Image {
                                mime: request.mime,
                                bytes,
                            }),
                            Some(Err(status)) => output.push(image_placeholder(status)),
                            None => {
                                let (status, reason) = if images_enabled {
                                    (ImageStatus::NotSelected, "not_selected")
                                } else {
                                    (ImageStatus::Unsupported, "model_images_disabled")
                                };
                                log_skipped(seq, reason);
                                output.push(image_placeholder(status));
                            }
                        }
                    }
                    Content::Image(Err(status)) => {
                        log_skipped(seq, status.as_str());
                        output.push(image_placeholder(*status));
                    }
                    Content::Other => output.push(InputPart::Text("[content unavailable]".into())),
                }
            }
        }
        Ok(Some(Self {
            parts: output,
            sources,
        }))
    }
}

fn image_placeholder(status: ImageStatus) -> InputPart {
    InputPart::Text(format!("[image: {}]", status.as_str()))
}

fn log_skipped(seq: i64, reason: &str) {
    tracing::info!(event = "media.skipped", source_event_seq = seq, reason);
}
