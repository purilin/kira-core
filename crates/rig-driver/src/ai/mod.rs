//! Capability-oriented AI provider abstractions.
//!
//! Instead of coupling business logic to vendor-specific drivers (OpenAI, ACP,
//! Fish Audio, etc.), callers interact with unified capability traits and
//! capability descriptors (`ModelCapabilities`).

use chat_core::{
    media::ImageMime,
    model::{ModelRequest, ModelStep},
};
use std::{future::Future, pin::Pin};

/// Declares which modalities and interaction features a chat model supports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModelCapabilities {
    pub text: bool,
    pub vision: bool,
    pub audio: bool,
    pub video: bool,
    pub tools: bool,
}

impl ModelCapabilities {
    pub const fn text_only(tools: bool) -> Self {
        Self {
            text: true,
            vision: false,
            audio: false,
            video: false,
            tools,
        }
    }

    pub const fn multimodal(vision: bool, audio: bool, video: bool, tools: bool) -> Self {
        Self {
            text: true,
            vision,
            audio,
            video,
            tools,
        }
    }
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Unified chat/reasoning capability across OpenAI-compatible and ACP backends.
pub trait ChatCapability: Send + Sync {
    fn capabilities(&self) -> ModelCapabilities;
    fn complete_turn<'a>(&'a self, request: &'a ModelRequest<'a>) -> BoxFuture<'a, Result<ModelStep, String>>;
}

/// Unified image generation/editing capability across OpenAI and ACP image backends.
pub trait ImageCapability: Send + Sync {
    fn generate_image<'a>(
        &'a self,
        prompt: &'a str,
        aspect_ratio: Option<&'a str>,
        name: &'a str,
        max_bytes: usize,
        reference: Option<(ImageMime, &'a [u8])>,
    ) -> BoxFuture<'a, Result<Vec<u8>, String>>;
}

/// Unified TTS synthesis capability (e.g., Fish Audio, OpenAI TTS).
pub trait TtsCapability: Send + Sync {
    fn synthesize_speech<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Result<Vec<u8>, String>>;
}

/// Unified speech-to-text transcription capability (e.g., Whisper).
pub trait SttCapability: Send + Sync {
    fn transcribe_audio<'a>(
        &'a self,
        audio_bytes: &'a [u8],
        mime: &'a str,
    ) -> BoxFuture<'a, Result<String, String>>;
}
