//! Conversation-scoped attachment sources and ordered model input for a selected turn.

use crate::{
    catalog::Scope,
    event::{Event, bounded_description, interaction_description},
    inbox::{Inbox, PendingEvent},
    turn::CatalogProvider,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};
use tokio::time::{Instant, timeout_at};

pub use kira_protocol::{ImageMime, MAX_IMAGE_BYTES, MAX_PARTS_PER_EVENT};

pub const MAX_IMAGE_PIXELS: u64 = 16_000_000;
pub const MAX_IMAGES_PER_TURN: usize = 6;
pub const IMAGE_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Clone, PartialEq, Eq)]
pub struct ImageRequest {
    pub scope: Scope,
    pub external_event_id: String,
    pub part_index: usize,
    pub media_ref: String,
    pub mime: ImageMime,
}

/// Adapter-owned source resolved from a conversation attachment ID. Only the adapter sees media_ref.
#[derive(Clone, PartialEq, Eq)]
pub struct AttachmentSource {
    pub scope: Scope,
    pub seq: i64,
    pub part_index: usize,
    pub external_event_id: String,
    pub media_ref: String,
    pub kind: String,
    pub sticker: bool,
    pub name: Option<String>,
    pub mime: Option<String>,
    pub size_bytes: Option<u64>,
}

fn attachment_name(part: &Value) -> Option<&str> {
    text(&part["name"])
        .or_else(|| text(&part["filename"]))
        .filter(|name| {
            name.len() <= 256
                && !name.contains(['/', '\\', ':'])
                && !name.chars().any(char::is_control)
                && !matches!(*name, "." | "..")
        })
}

fn attachment_mime(part: &Value) -> Option<&str> {
    let mime = text(&part["mime"])?;
    let (kind, subtype) = mime.split_once('/')?;
    let token = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&b))
    };
    (mime.len() <= 128 && token(kind) && token(subtype)).then_some(mime)
}

fn attachment_ref(part: &Value) -> Option<&str> {
    let kind = text(&part["type"])?;
    if matches!(kind, "text" | "mention")
        || kind.len() > 64
        || !kind
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return None;
    }
    text(&part["media_ref"]).filter(|v| v.len() <= 256 && !v.chars().any(char::is_control))
}

fn attachment_id(part: &Value, seq: i64, index: usize) -> Option<String> {
    attachment_ref(part)?;
    let prefix = if part["type"] == "image" {
        "img"
    } else {
        "att"
    };
    Some(format!("{prefix}_{seq}_{index}"))
}

impl AttachmentSource {
    pub(crate) fn from_event(
        scope: &Scope,
        event: &PendingEvent,
        index: usize,
        id: &str,
    ) -> Option<Self> {
        let part = event.event.content["parts"].as_array()?.get(index)?;
        if attachment_id(part, event.seq, index)? != id {
            return None;
        }
        Some(Self {
            scope: scope.clone(),
            seq: event.seq,
            part_index: index,
            external_event_id: event.event.external_event_id.clone(),
            media_ref: attachment_ref(part)?.to_owned(),
            kind: part["type"].as_str()?.to_owned(),
            sticker: part["type"] == "sticker"
                || (part["type"] == "image" && part["sticker"] == true),
            name: attachment_name(part).map(str::to_owned),
            mime: attachment_mime(part).map(str::to_owned),
            size_bytes: part["size_bytes"].as_u64(),
        })
    }
}

/// Common model-visible metadata, including the raw part's position when preceding parts were omitted.
pub(crate) fn attachment_metadata(part: &Value, seq: i64, index: usize) -> Option<Value> {
    let kind = part["type"].as_str()?;
    let id = attachment_id(part, seq, index);
    if id.is_none() && !matches!(kind, "image" | "file" | "attachment" | "audio") {
        return None;
    }
    let mut metadata = json!({"type":kind, "part_index":index});
    if kind == "sticker" || (kind == "image" && part["sticker"] == true) {
        metadata["sticker"] = json!(true);
    }
    if let Some(id) = id {
        if kind == "image" {
            metadata["image_id"] = json!(id);
        }
        metadata["id"] = json!(id);
        metadata["attachment_id"] = json!(id);
    }
    if let Some(name) = attachment_name(part) {
        metadata["name"] = json!(name);
    }
    if let Some(mime) = attachment_mime(part) {
        metadata["mime"] = json!(mime);
    }
    if let Some(size) = part["size_bytes"].as_u64() {
        metadata["size_bytes"] = json!(size);
    }
    Some(metadata)
}

pub(crate) fn event_attachments(content: &Value, seq: i64) -> impl Iterator<Item = Value> + '_ {
    content["parts"]
        .as_array()
        .into_iter()
        .flatten()
        .take(MAX_PARTS_PER_EVENT)
        .enumerate()
        .filter_map(move |(index, part)| attachment_metadata(part, seq, index))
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
    pub fn as_str(self) -> &'static str {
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
    Text(std::borrow::Cow<'a, str>),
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
        parsed.push(Content::Text(fallback.into()));
    }
    parsed.extend(
        parts
            .iter()
            .take(MAX_PARTS_PER_EVENT)
            .enumerate()
            .map(|(index, part)| match part["type"].as_str() {
                Some("text") => {
                    text(&part["text"]).map_or(Content::Other, |value| Content::Text(value.into()))
                }
                Some("image") => Content::Image(image_request(scope, event, index, part)),
                _ => descriptive_part(part)
                    .map_or(Content::Other, |value| Content::Text(value.into())),
            }),
    );
    if parts.len() > MAX_PARTS_PER_EVENT {
        parsed.push(Content::Other);
    }
    Some(parsed)
}

fn extension_part(part: &Value) -> Option<Value> {
    let kind = text(&part["type"])?;
    if kind.len() > 64
        || !kind
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return None;
    }
    let label = bounded_description(&part["label"], 96);
    let summary = bounded_description(&part["summary"], 384);
    if label.is_none() && summary.is_none() {
        return None;
    }
    let mut description = json!({"type":kind});
    if let Some(label) = label {
        description["label"] = json!(label);
    }
    if let Some(summary) = summary {
        description["summary"] = json!(summary);
    }
    Some(description)
}

pub(crate) fn descriptive_part(part: &Value) -> Option<String> {
    match part["type"].as_str()? {
        "mention" => {
            let actor = text(&part["actor"])
                .filter(|id| id.len() <= 256 && !id.chars().any(char::is_control))?;
            let label = text(&part["name"])
                .filter(|name| name.len() <= 256)
                .unwrap_or(actor);
            Some(format!("[@{label}, actor={actor}]"))
        }
        "audio" => Some(match derived_text(part) {
            Some((source, excerpt)) => format!("[语音转写 {source}] {excerpt}"),
            None => "[语音，暂无转写]".into(),
        }),
        "file" | "attachment" => {
            let filename = attachment_name(part).unwrap_or("未知文件");
            Some(match derived_text(part) {
                Some((source, excerpt)) => format!("[附件摘录 {source} · {filename}] {excerpt}"),
                None => format!("[附件，未读取正文] {filename}"),
            })
        }
        _ => extension_part(part).map(|description| format!("[平台描述的消息段] {description}")),
    }
}

/// Accept known adapter source labels and bound the untrusted text before projection.
pub(crate) fn derived_text(part: &Value) -> Option<(&str, &str)> {
    let derived = match part["type"].as_str()? {
        "audio" => &part["transcript"],
        "file" | "attachment" => &part["excerpt"],
        _ => return None,
    };
    let source = derived["source"].as_str()?;
    if !matches!(
        (part["type"].as_str()?, source),
        ("audio", "adapter_asr" | "platform") | ("file" | "attachment", "adapter" | "platform")
    ) {
        return None;
    }
    let value = text(&derived["text"])?;
    let excerpt = &value[..value.floor_char_boundary(value.len().min(1400))];
    Some((source, excerpt))
}

pub(crate) fn derived_sources(
    batch: &[PendingEvent],
    history: &[crate::context::HistoryItem],
) -> Vec<ImageSource> {
    let unread = batch.iter().map(|event| (event.seq, &event.event.content));
    let recent = history.iter().filter_map(|entry| {
        let seq = entry.content["source_seq"].as_i64()?;
        (entry.role == "participant").then_some((seq, &entry.content["content"]))
    });
    unread
        .chain(recent)
        .flat_map(|(seq, content)| {
            content["parts"]
                .as_array()
                .into_iter()
                .flatten()
                .take(MAX_PARTS_PER_EVENT)
                .enumerate()
                .filter_map(move |(part_index, part)| {
                    derived_text(part).map(|_| ImageSource {
                        seq,
                        part_index: part_index as i64,
                        used: true,
                    })
                })
        })
        .collect()
}

fn image_request(
    scope: &Scope,
    event: &Event,
    index: usize,
    part: &Value,
) -> Result<ImageRequest, ImageStatus> {
    if part["type"] != "image" {
        return Err(ImageStatus::Invalid);
    }
    let mime = part["mime"]
        .as_str()
        .and_then(ImageMime::from_mime)
        .ok_or(ImageStatus::Unsupported)?;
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
    history_content_at(content, None)
}

pub(crate) fn history_content_at(content: &Value, seq: Option<i64>) -> Option<Value> {
    let field = content.get("parts")?;
    let parts = field.as_array().map(Vec::as_slice).unwrap_or_default();
    let mut history = Vec::new();
    for (index, part) in parts.iter().take(MAX_PARTS_PER_EVENT).enumerate() {
        let mut projected = match part["type"].as_str() {
            Some("text") => {
                let Some(text) = text(&part["text"]) else {
                    continue;
                };
                json!({"type":"text", "text":text})
            }
            Some("image") => json!({"type":"image","status":"history"}),
            Some("mention" | "audio" | "file" | "attachment") => {
                if let Some(description) = descriptive_part(part) {
                    json!({"type":"text", "text":description, "original_type":part["type"]})
                } else {
                    json!({"type":"unknown","status":"unsupported"})
                }
            }
            _ => {
                if let Some(description) = extension_part(part) {
                    description
                } else if attachment_ref(part).is_some() {
                    json!({"type":part["type"]})
                } else {
                    json!({"type":"unknown","status":"unsupported"})
                }
            }
        };
        if let Some(mut metadata) = seq.and_then(|s| attachment_metadata(part, s, index)) {
            // Keep the existing text/placeholder representation for drivers that read ordered parts.
            let fields = metadata.as_object_mut().expect("attachment metadata");
            fields.remove("type");
            projected
                .as_object_mut()
                .expect("projected part")
                .append(fields);
        }
        history.push(projected);
    }
    if !history
        .iter()
        .any(|part| part["type"] == "text" && part["original_type"].is_null())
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

pub(crate) struct EagerSelection<'a> {
    pub enabled: bool,
    pub saved: &'a [ImageSource],
    pub new_inputs: &'a [PendingEvent],
}

impl OpenImages {
    pub(crate) async fn prepare_eager(
        &mut self,
        inbox: &Inbox,
        runtime: &impl CatalogProvider,
        scope: &Scope,
        batch: &[PendingEvent],
        metadata: impl FnOnce() -> Value + Send,
        selection: EagerSelection<'_>,
    ) -> Result<Option<TurnMedia>, sqlx::Error> {
        let timezone = runtime.timezone();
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
        if selection.enabled {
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

        // Keep previously chosen inputs first when a tool continuation also
        // picks up a new attachment. The image limit applies to the whole turn.
        candidates.sort_by_key(|(key, _)| !selection.saved.iter().any(|s| s.key() == *key));
        let mut sources = selection.saved.to_vec();
        let mut fetch = Vec::new();
        let mut replies = BTreeMap::new();
        for (key, request) in candidates {
            let saved = selection.saved.iter().any(|source| source.key() == key);
            if !saved
                && !selection.new_inputs.iter().any(|item| {
                    item.seq == key.0
                        || item.event.conversation_options.relates_to.as_deref()
                            == Some(request.external_event_id.as_str())
                })
            {
                continue;
            }
            if !self.images.contains_key(&key)
                && self.images.len() + fetch.len() >= MAX_IMAGES_PER_TURN
            {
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
            if !saved {
                sources.push(ImageSource {
                    seq: key.0,
                    part_index: key.1,
                    used: false,
                });
            }
            if let Some(cached) = self.images.get(&key) {
                let result = cached.clone().map(|(_, bytes)| bytes);
                if result.is_ok()
                    && let Some(source) = sources.iter_mut().find(|source| source.key() == key)
                {
                    source.used = true;
                }
                replies.insert(key, result);
            } else {
                fetch.push((key, request));
            }
        }
        let deadline = Instant::now() + IMAGE_TIMEOUT;
        let received =
            futures_util::future::join_all(fetch.into_iter().map(|(key, request)| async move {
                let result = timeout_at(deadline, runtime.fetch_image(request))
                    .await
                    .unwrap_or(Err(ImageStatus::Timeout));
                (key, request.mime, result)
            }))
            .await;
        let invalidated = inbox
            .invalidated_image_sources(
                received
                    .iter()
                    .filter_map(|(key, _, result)| result.is_ok().then_some(key.0)),
            )
            .await?;
        for (key, mime, result) in received {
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
            self.images
                .insert(key, result.clone().map(|bytes| (mime, bytes)));
            replies.insert(key, result);
        }

        let affected = inbox
            .invalidated_image_sources(events.keys().copied())
            .await?;
        let mut metadata = metadata();
        if let Some(history) = metadata["history"].as_array_mut() {
            history.retain(|item| {
                item["role"] != "participant"
                    || !references.values().any(|event| {
                        item["content"]["external_event_id"] == event.event.external_event_id
                    })
            });
        }
        let mut output = vec![InputPart::Text(crate::model::render_context(metadata))];
        for (seq, event) in events {
            if affected.contains(&seq) {
                output.push(InputPart::Text(
                    json!({"external_event_id":event.external_event_id, "content":"[消息内容已失效]"}).to_string(),
                ));
                continue;
            }
            let Some(parts) = parsed.get(&seq) else {
                output.push(InputPart::Text(
                    crate::model::event_for_prompt(event, &timezone).to_string(),
                ));
                continue;
            };
            let mut label = crate::model::event_for_prompt(event, &timezone);
            label
                .as_object_mut()
                .expect("event is an object")
                .remove("content");
            if event.kind == "interaction" {
                label["interaction"] = interaction_description(&event.content);
            }
            if references.contains_key(&seq) && !batch.iter().any(|source| source.seq == seq) {
                label["source"] = json!("quoted_message");
            }
            let attachments: Vec<_> = event_attachments(&event.content, seq).collect();
            if !attachments.is_empty() {
                label["attachments"] = json!(attachments);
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
                                let (status, reason) = if selection.enabled {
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
        Ok(Some(TurnMedia {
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

pub(crate) fn parse_image_id(id: &str) -> Option<(i64, i64)> {
    parse_part_position(id.strip_prefix("img_")?)
}

pub(crate) fn parse_attachment_id(id: &str) -> Option<(i64, i64)> {
    parse_part_position(
        id.strip_prefix("att_")
            .or_else(|| id.strip_prefix("img_"))?,
    )
}

fn parse_part_position(position: &str) -> Option<(i64, i64)> {
    let (seq, index) = position.split_once('_')?;
    let (seq, index) = (seq.parse().ok()?, index.parse().ok()?);
    (seq > 0 && (0..MAX_PARTS_PER_EVENT as i64).contains(&index)).then_some((seq, index))
}

type OpenedImage = Result<(ImageMime, Vec<u8>), ImageStatus>;

#[derive(Default)]
pub(crate) struct OpenImages {
    images: BTreeMap<(i64, i64), OpenedImage>,
}

impl OpenImages {
    pub(crate) async fn prepare(
        &mut self,
        inbox: &Inbox,
        runtime: &impl CatalogProvider,
        scope: &Scope,
        batch: &[PendingEvent],
        mut metadata: Value,
        exchanges: &mut [crate::model::ToolExchange],
    ) -> Result<TurnMedia, sqlx::Error> {
        let timezone = runtime.timezone();
        let through = batch.last().map_or(0, |event| event.seq);
        metadata["unread_events"] = json!(
            batch
                .iter()
                .map(|item| crate::model::event_for_prompt_at(
                    &item.event,
                    &timezone,
                    Some(item.seq)
                ))
                .collect::<Vec<_>>()
        );
        let mut quoted = Vec::new();
        for item in batch {
            if item.event.kind == "message"
                && let Some(target) = item.event.conversation_options.relates_to.as_deref()
                && let Some(source) = inbox.referenced_media(scope, target, item.seq).await?
                && !inbox.image_source_invalidated(source.seq).await?
            {
                quoted.push(crate::model::event_for_prompt_at(
                    &source.event,
                    &timezone,
                    Some(source.seq),
                ));
            }
        }
        if !quoted.is_empty() {
            metadata["quoted_images"] = json!(quoted);
        }
        let mut output = vec![InputPart::Text(crate::model::render_context(metadata))];
        let mut sources = Vec::new();
        let deadline = Instant::now() + IMAGE_TIMEOUT;
        for exchange in exchanges {
            for (call, result) in exchange.calls.iter().zip(&mut exchange.results) {
                if call.name != "image_open"
                    || !matches!(result["status"].as_str(), Some("succeeded" | "unavailable"))
                {
                    continue;
                }
                let Some(args) = call.arguments.as_ref() else {
                    continue;
                };
                let (is_batch, requested): (bool, Vec<(&str, (i64, i64))>) =
                    if let Some(id) = args.get("id").and_then(Value::as_str) {
                        let Some(key) = parse_image_id(id) else {
                            continue;
                        };
                        (false, vec![(id, key)])
                    } else if let Some(list) = args.get("ids").and_then(Value::as_array) {
                        let mut parsed = Vec::new();
                        for item in list {
                            if let Some(id) = item.as_str()
                                && let Some(key) = parse_image_id(id)
                                && !parsed.iter().any(|(_, existing)| *existing == key)
                            {
                                parsed.push((id, key));
                            }
                        }
                        if parsed.is_empty() {
                            continue;
                        }
                        (true, parsed)
                    } else {
                        continue;
                    };

                let mut to_fetch = Vec::new();
                for &(_, key) in &requested {
                    if self.images.contains_key(&key)
                        || self.images.len() + to_fetch.len() >= MAX_IMAGES_PER_TURN
                    {
                        continue;
                    }
                    if inbox.image_source_invalidated(key.0).await? {
                        self.images.insert(key, Err(ImageStatus::Unavailable));
                        continue;
                    }
                    match inbox.media_source(scope, key.0, through).await? {
                        Some(source) => match image_request(
                            scope,
                            &source.event,
                            key.1 as usize,
                            &source.event.content["parts"][key.1 as usize],
                        ) {
                            Ok(request) => to_fetch.push((key, request)),
                            Err(status) => {
                                self.images.insert(key, Err(status));
                            }
                        },
                        None => {
                            self.images.insert(key, Err(ImageStatus::Unavailable));
                        }
                    }
                }
                if !to_fetch.is_empty() {
                    let fetched = futures_util::future::join_all(to_fetch.into_iter().map(
                        |(key, request)| async move {
                            let result = match timeout_at(deadline, runtime.open_image(&request)).await
                            {
                                Ok(Ok(bytes)) if bytes.len() <= MAX_IMAGE_BYTES => {
                                    Ok((request.mime, bytes))
                                }
                                Ok(Ok(_)) => Err(ImageStatus::TooLarge),
                                Ok(Err(status)) => Err(status),
                                Err(_) => Err(ImageStatus::Timeout),
                            };
                            (key, result)
                        },
                    ))
                    .await;
                    for (key, downloaded) in fetched {
                        self.images.insert(key, downloaded);
                    }
                }
                let mut statuses = Vec::with_capacity(requested.len());
                for (id, key) in requested {
                    let status = match self.images.get(&key) {
                        Some(Ok((mime, bytes))) if !inbox.image_source_invalidated(key.0).await? => {
                            if !sources
                                .iter()
                                .any(|source: &ImageSource| source.key() == key)
                            {
                                output.push(InputPart::Text(json!({"opened_image":id}).to_string()));
                                output.push(InputPart::Image {
                                    mime: *mime,
                                    bytes: bytes.clone(),
                                });
                                sources.push(ImageSource {
                                    seq: key.0,
                                    part_index: key.1,
                                    used: true,
                                });
                            }
                            "ready"
                        }
                        Some(Err(status)) => status.as_str(),
                        Some(Ok(_)) => "unavailable",
                        None => "not_selected",
                    };
                    statuses.push((id, status));
                }
                if !is_batch {
                    let (id, status) = statuses[0];
                    *result = json!({"status": if status == "ready" { "succeeded" } else { "unavailable" },
                        "data":{"id":id,"image_status":status}});
                } else {
                    let any_ready = statuses.iter().any(|(_, status)| *status == "ready");
                    let items: Vec<Value> = statuses
                        .into_iter()
                        .map(|(id, status)| json!({"id":id,"image_status":status}))
                        .collect();
                    *result = json!({"status": if any_ready { "succeeded" } else { "unavailable" },
                        "data":{"images":items}});
                }
            }
        }
        Ok(TurnMedia {
            parts: output,
            sources,
        })
    }
}
