//! Capability-oriented AI invocation layer.
//!
//! Stateless provider/protocol clients grouped by AI capability:
//! - [`chat`]: LLM chat, prompt rendering, model discovery, background tasks, and Google ACP login.
//! - [`image`]: Image generation and editing (Google ACP and OpenAI-compatible HTTP).
//! - [`speech`]: Text-to-speech synthesis (Fish Audio, OpenAI TTS, ElevenLabs).
//! - [`transcription`]: Speech-to-text transcription (OpenAI-compatible Whisper).
//!
//! Host concerns such as quotas, credential persistence, workspace storage, and tool
//! authorization intentionally live upstream in `kira-capabilities`.

pub mod chat;
mod google_acp;
pub mod image;
pub mod speech;
pub mod transcription;

pub(crate) use chat::json_body;
pub use chat::{
    ChatDriver, GoogleAuthentication, GoogleLogin, chat_prompt_layers, google_acp_models_with_auth,
    google_acp_thinking_levels, openai_endpoint, reload_prompts,
};
