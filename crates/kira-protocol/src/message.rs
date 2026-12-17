//! Standard `message.send` and `file.upload` capabilities, arguments, and result payloads.

use serde::{Deserialize, Serialize};

/// Capabilities supported by an adapter's `message.send` tool, negotiated in `hello.message_send`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct MessageSendCapabilities {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stickers: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub voice: bool,
    pub parts: bool,
    pub reply: bool,
}

impl MessageSendCapabilities {
    pub fn any(self) -> bool {
        self.parts || self.reply || self.stickers || self.voice
    }
}

/// Structured reply segment produced by the model inside an action.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum MessagePart {
    Text { text: String },
    Mention { actor: String },
}

/// Outgoing `message.send` structured part (includes resolved display name for mentions when known).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OutgoingMessagePart {
    Text {
        text: String,
    },
    Mention {
        actor: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
}

/// Voice attachment metadata inside `message.send` arguments.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingVoice {
    pub mime: String,
    pub size_bytes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_path: Option<String>,
}

/// Sticker attachment metadata inside `message.send` arguments.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingSticker {
    pub id: i64,
    pub mime: String,
    pub size_bytes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_path: Option<String>,
}

/// Typed arguments for the standard `message.send` action.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSendArgs {
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<OutgoingMessagePart>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<OutgoingVoice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sticker: Option<OutgoingSticker>,
}

/// Optional structured `data` payload returned by an adapter in `result` for `message.send`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSendResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_delivered: Option<bool>,
}

/// Typed arguments for the standard `file.upload` action.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileUploadArgs {
    pub filename: String,
    pub size_bytes: usize,
    pub download_path: String,
}
