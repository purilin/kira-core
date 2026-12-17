//! Media fetch capabilities, limits, request frames, and binary chunk framing.

use crate::authorization::ActionAuthorization;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Media transfer protocol version.
pub const MEDIA_VERSION: u32 = 1;
/// Maximum payload bytes per binary WebSocket media chunk.
pub const MAX_CHUNK_BYTES: usize = 256 * 1024;
/// Maximum image size accepted for model vision inputs (8 MiB).
pub const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
/// Maximum opaque attachment size accepted over media transfer (32 MiB).
pub const MAX_ATTACHMENT_BYTES: usize = 32 * 1024 * 1024;

/// Supported model image MIME types.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ImageMime {
    #[serde(rename = "image/png")]
    Png,
    #[serde(rename = "image/jpeg")]
    Jpeg,
    #[serde(rename = "image/webp")]
    Webp,
    #[serde(rename = "image/gif")]
    Gif,
}

impl ImageMime {
    pub fn from_mime(mime: &str) -> Option<Self> {
        match mime {
            "image/png" => Some(Self::Png),
            "image/jpeg" => Some(Self::Jpeg),
            "image/webp" => Some(Self::Webp),
            "image/gif" => Some(Self::Gif),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
            Self::Gif => "image/gif",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
            Self::Gif => "gif",
        }
    }
}

/// Media transfer capabilities declared by an adapter inside `hello.media`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct MediaCapabilities {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fetch: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub attachments: bool,
}

impl MediaCapabilities {
    pub fn enabled(self) -> bool {
        self.fetch || self.attachments
    }
}

/// Negotiated media transfer parameters returned inside `hello_ack.media`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct MediaAck {
    pub version: u32,
    pub max_chunk_bytes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_image_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub attachments: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attachment_bytes: Option<usize>,
}

/// Outbound `media.request` payload sent by chatd to fetch an image or attachment.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct MediaRequestFrame {
    pub request_id: Uuid,
    pub account: String,
    pub conversation: String,
    pub external_event_id: String,
    pub part_index: usize,
    pub media_ref: String,
    pub max_bytes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization: Option<ActionAuthorization>,
}

/// Standard error codes reported by an adapter in `media.error`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaErrorCode {
    Expired,
    TooLarge,
    Invalid,
    Unsupported,
    Timeout,
    Unavailable,
}

impl MediaErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Expired => "expired",
            Self::TooLarge => "too_large",
            Self::Invalid => "invalid",
            Self::Unsupported => "unsupported",
            Self::Timeout => "timeout",
            Self::Unavailable => "unavailable",
        }
    }
}

/// Encode a binary WebSocket media chunk: `[16-byte UUID][4-byte big-endian chunk index][payload]`.
pub fn encode_media_chunk(request_id: Uuid, chunk_index: u32, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(20 + payload.len());
    frame.extend_from_slice(request_id.as_bytes());
    frame.extend_from_slice(&chunk_index.to_be_bytes());
    frame.extend_from_slice(payload);
    frame
}

/// Decode a binary WebSocket media chunk into `(request_id, chunk_index, payload)`.
///
/// Returns `None` if the frame is shorter than the 16-byte request ID prefix.
/// Returns `Some((request_id, None))` if the 4-byte chunk index is missing.
pub fn decode_media_chunk(frame: &[u8]) -> Option<(Uuid, Option<(u32, &[u8])>)> {
    let (id, payload) = frame.split_first_chunk::<16>()?;
    let request_id = Uuid::from_bytes(*id);
    let chunk = payload
        .split_first_chunk::<4>()
        .map(|(number, bytes)| (u32::from_be_bytes(*number), bytes));
    Some((request_id, chunk))
}
