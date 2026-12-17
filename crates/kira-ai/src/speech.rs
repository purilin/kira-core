//! Stateless text-to-speech synthesis capability clients.
//!
//! Supports Fish Audio, OpenAI TTS, and ElevenLabs HTTP endpoints with bounded
//! streaming reads and MP3 frame validation. Quota and key persistence live in
//! `kira-capabilities`.

use chat_core::config::{SpeechProvider, Tts};
use reqwest::header::HeaderValue;
use serde_json::{Value, json};
use std::time::Duration;

pub const MAX_BYTES: usize = 5 * 1024 * 1024;

/// Build a provider-specific TTS HTTP request.
pub fn build_request(
    http: &reqwest::Client,
    config: &Tts,
    key: &str,
    text: &str,
) -> Result<reqwest::Request, &'static str> {
    let (path, body) = payload(config, text)?;
    let (header, value) = if config.provider == SpeechProvider::Elevenlabs {
        ("xi-api-key", key.to_owned())
    } else {
        ("authorization", format!("Bearer {key}"))
    };
    let mut value = HeaderValue::from_str(&value).map_err(|_| "tts_invalid_key")?;
    value.set_sensitive(true);
    let mut req = http
        .post(format!("{}{path}", config.endpoint()))
        .header(header, value)
        .header("accept", "audio/mpeg")
        .timeout(Duration::from_secs(config.timeout_secs))
        .json(&body);
    if config.provider == SpeechProvider::FishAudio {
        req = req.header("model", config.fish_model());
    }
    req.build().map_err(|_| "tts_bad_request")
}

/// Execute a pre-built TTS request, enforcing size limits and MP3 framing.
pub async fn execute_request(
    http: &reqwest::Client,
    request: reqwest::Request,
) -> Result<Vec<u8>, &'static str> {
    let mut result = http.execute(request).await.map_err(|err| {
        if err.is_timeout() {
            "tts_timeout"
        } else {
            "tts_connection_failed"
        }
    })?;
    match result.status().as_u16() {
        200 => {}
        401 | 403 => return Err("tts_unauthorized"),
        402 | 429 => return Err("tts_rate_limited"),
        400 | 404 | 422 => return Err("tts_bad_request"),
        _ => return Err("tts_provider_failed"),
    }
    if result
        .content_length()
        .is_some_and(|n| n > MAX_BYTES as u64)
    {
        return Err("tts_too_large");
    }
    let mut bytes = vec![];
    while let Some(chunk) = result.chunk().await.map_err(|_| "tts_stream_failed")? {
        if bytes.len() + chunk.len() > MAX_BYTES {
            return Err("tts_too_large");
        }
        bytes.extend_from_slice(&chunk);
    }
    if !looks_like_mp3(&bytes) {
        return Err("tts_invalid_audio");
    }
    Ok(bytes)
}

pub fn looks_like_mp3(bytes: &[u8]) -> bool {
    let start = if bytes.starts_with(b"ID3") && bytes.len() >= 10 {
        if bytes[6..10].iter().any(|x| *x > 127) {
            return false;
        }
        let end = 10
            + bytes[6..10]
                .iter()
                .fold(0usize, |n, b| n * 128 + *b as usize);
        if bytes[3] == 4 && bytes[5] & 0x10 != 0 {
            if bytes.get(end..end + 3) != Some(b"3DI") {
                return false;
            }
            end + 10
        } else {
            end
        }
    } else {
        0
    };
    bytes.get(start..).is_some_and(|b| {
        let padding = b.iter().take(4096).take_while(|c| **c == 0).count();
        let b = &b[padding..];
        b.len() >= 24
            && b[0] == 255
            && b[1] & 0xe6 == 0xe2
            && b[2] & 0xf0 != 0xf0
            && b[2] & 0xc != 0xc
    })
}

pub fn payload(c: &Tts, text: &str) -> Result<(String, Value), &'static str> {
    let model = c.model.as_deref();
    Ok(match c.provider {
        SpeechProvider::FishAudio => {
            let mut body = json!({"text": text, "format": "mp3", "prosody": {"speed": c.speed}});
            if let Some(id) = &c.voice {
                body["reference_id"] = json!(id)
            }
            ("/tts".into(), body)
        }
        SpeechProvider::Openai => (
            "/audio/speech".into(),
            json!({
                "input": text,
                "model": model.unwrap_or("gpt-4o-mini-tts"),
                "voice": c.voice.as_deref().unwrap_or("coral"),
                "response_format": "mp3",
                "speed": c.speed
            }),
        ),
        SpeechProvider::Elevenlabs => {
            let id = c.voice.as_deref().ok_or("tts_voice_missing")?;
            (
                format!("/text-to-speech/{id}?output_format=mp3_44100_128"),
                json!({
                    "text": text,
                    "model_id": model.unwrap_or("eleven_multilingual_v2"),
                    "voice_settings": {"speed": c.speed.clamp(0.7, 1.2)}
                }),
            )
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id3_footer_and_zero_padding_precede_the_frame() {
        let mut audio = vec![b'I', b'D', b'3', 4, 0, 0x10, 0, 0, 0, 0];
        audio.extend_from_slice(b"3DI\x04\x00\x10\x00\x00\x00\x00");
        audio.extend_from_slice(&[0; 16]);
        audio.extend_from_slice(&[0xff, 0xfb, 0x90, 0x64]);
        audio.extend_from_slice(&[0; 24]);
        assert!(looks_like_mp3(&audio));
        audio[10] = b'X';
        assert!(!looks_like_mp3(&audio));
    }
}
