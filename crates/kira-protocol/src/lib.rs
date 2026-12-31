//! Standalone typed WebSocket adapter protocol for `kira-core`.
//!
//! External platform adapters can depend solely on `kira-protocol` (which only
//! pulls in `serde`, `serde_json`, and `uuid`) to get compile-time checked
//! frames, capabilities, authorization payloads, media chunk codecs, and
//! `adapter_config` schemas.

pub mod adapter_config;
pub mod authorization;
pub mod command;
pub mod event;
pub mod frame;
pub mod media;
pub mod message;
pub mod scope;
pub mod tool;

/// Current adapter WebSocket protocol version.
pub const PROTOCOL_VERSION: u32 = 1;

/// Standard built-in adapter tool ID for sending messages.
pub const TOOL_MESSAGE_SEND: &str = "message.send";
/// Standard built-in adapter tool ID for receiving uploaded workspace files.
pub const TOOL_FILE_UPLOAD: &str = "file.upload";
/// Standard built-in authorization operation name for fetching media from an adapter.
pub const TOOL_MEDIA_FETCH: &str = "media.fetch";

pub use adapter_config::{
    ADAPTER_CONFIG_LIMIT_BYTES, ADAPTER_CONFIG_VERSION, AdapterConfigDeclaration,
    AdapterConfigScope, ConfigChoice, ConfigColumn, ConfigError, ConfigErrorResult, ConfigField,
    ConfigFieldType, ConfigGetResult, ConfigGroup, ConfigPatchResult, ConfigReload, ConfigSnapshot,
};
pub use authorization::{
    AUTHORIZATION_VERSION, ActionAuthorization, Authorization, AuthorizationAck, Check, Decision,
    EventAuthorization, Role,
};
pub use command::{
    COMMAND_SYSINFO, CommandError, CommandResultFrame, CommandSpec, MAX_COMMAND_ARGS_BYTES,
    MAX_COMMANDS,
};
pub use event::{
    ConversationKind, ConversationOptions, Delivery, Event, Hint, MAX_PARTS_PER_EVENT,
};
pub use frame::{
    ActionFrame, ClientFrame, ConversationGuidance, ErrorFrame, Hello, HelloAck,
    MAX_CONVERSATION_GUIDANCE_BYTES, ProcessingFrame, ServerFrame, TurnStatusFrame,
};
pub use media::{
    ImageMime, MAX_ATTACHMENT_BYTES, MAX_CHUNK_BYTES, MAX_IMAGE_BYTES, MEDIA_VERSION, MediaAck,
    MediaCapabilities, MediaErrorCode, MediaRequestFrame, decode_media_chunk, encode_media_chunk,
};
pub use message::{
    FileUploadArgs, MessagePart, MessageSendArgs, MessageSendCapabilities, MessageSendResult,
    OutgoingMessagePart, OutgoingSticker, OutgoingVoice,
};
pub use scope::{ActorScope, Scope};
pub use tool::{ActivityKind, EffectKind, ToolSpec, valid_schema};
