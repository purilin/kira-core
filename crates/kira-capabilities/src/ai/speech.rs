//! One shared, bounded speech service for chat deliveries and console previews.
//! Never include response bodies, text, headers or download URLs in diagnostics.
use crate::model_credentials::{read_private, valid_key, write_private};
use chat_core::{
    config::{SpeechProvider, Tts},
    inbox::Inbox,
};
use reqwest::header::HeaderValue;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::sync::{Mutex, Semaphore};

use chat_core::turn::MAX_VOICE_CHARS;
const MAX_BYTES: usize = 5 * 1024 * 1024;
pub struct Speech {
    database: PathBuf,
    http: std::sync::LazyLock<Option<reqwest::Client>>,
    slots: Semaphore,
    lock: Mutex<()>,
}
impl Speech {
    pub fn new(db: &Path) -> Self {
        Self {
            database: db.into(),
            slots: Semaphore::new(2),
            lock: Mutex::new(()),
            http: std::sync::LazyLock::new(|| {
                reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .retry(reqwest::retry::never())
                    .build()
                    .ok()
            }),
        }
    }
    fn path(&self, c: &Tts) -> PathBuf {
        let mut name = self.database.as_os_str().to_owned();
        name.push(format!(".tts-{}.key", Self::binding(c)));
        name.into()
    }
    pub fn binding(c: &Tts) -> String {
        crate::digest(&format!("{:?}|{}", c.provider, c.endpoint()))
    }
    pub fn source(&self, c: &Tts) -> &'static str {
        self.key(c).map_or("missing", |(_, source)| source)
    }
    fn key(&self, c: &Tts) -> Option<(String, &'static str)> {
        if let Ok(key) = read_private(&self.path(c))
            && valid_key(&key)
        {
            return Some((key, "stored_key"));
        }
        let var = match c.provider {
            SpeechProvider::FishAudio => "FISH_API_KEY",
            SpeechProvider::Openai if c.base_url.is_none() => "KIRA_TTS_OPENAI_KEY",
            SpeechProvider::Openai => return None,
            SpeechProvider::Elevenlabs => "ELEVENLABS_API_KEY",
        };
        let key = std::env::var(var).ok()?;
        valid_key(key.trim()).then(|| (key.trim().to_owned(), "environment_key"))
    }
    pub async fn save(&self, c: &Tts, key: Option<&str>) -> std::io::Result<()> {
        let _guard = self.lock.lock().await;
        let path = self.path(c);
        if let Some(k) = key {
            return write_private(&path, k);
        }
        match std::fs::remove_file(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }
    pub fn ready(&self, c: &Tts) -> bool {
        c.enabled
            && c.daily_limit > 0
            && (c.provider != SpeechProvider::Elevenlabs || c.voice.is_some())
            && self.key(c).is_some()
            && self.http.is_some()
    }
    fn request(&self, c: &Tts, text: &str) -> Result<reqwest::Request, &'static str> {
        let (key, _) = self.key(c).ok_or("tts_key_missing")?;
        let http = self.http.as_ref().ok_or("tts_unavailable")?;
        let (path, body) = payload(c, text)?;
        let (header, value) = if c.provider == SpeechProvider::Elevenlabs {
            ("xi-api-key", key)
        } else {
            ("authorization", format!("Bearer {key}"))
        };
        let mut value = HeaderValue::from_str(&value).map_err(|_| "tts_invalid_key")?;
        value.set_sensitive(true);
        let mut req = http
            .post(format!("{}{path}", c.endpoint()))
            .header(header, value)
            .header("accept", "audio/mpeg")
            .timeout(Duration::from_secs(c.timeout_secs))
            .json(&body);
        if c.provider == SpeechProvider::FishAudio {
            req = req.header("model", c.fish_model());
        }
        req.build().map_err(|_| "tts_bad_request")
    }
    pub async fn synthesize(
        &self,
        inbox: &Inbox,
        c: &Tts,
        text: &str,
    ) -> Result<Vec<u8>, &'static str> {
        if !c.enabled {
            return Err("tts_disabled");
        }
        let text = text.trim();
        if text.is_empty() || text.chars().count() > MAX_VOICE_CHARS {
            return Err("tts_invalid_text");
        }
        let _slot = self.slots.try_acquire().map_err(|_| "tts_busy")?;
        let request = self.request(c, text)?;
        let day = time::OffsetDateTime::now_utc().date().to_string();
        if !inbox
            .reserve_speech(&day, c.daily_limit)
            .await
            .map_err(|_| "tts_storage_error")?
        {
            return Err("tts_budget_exhausted");
        }
        let outcome: Result<Vec<u8>, &'static str> = async {
            let mut result = self
                .http
                .as_ref()
                .ok_or("tts_unavailable")?
                .execute(request)
                .await
                .map_err(|err| {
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
        .await;
        if outcome.is_err() {
            let _ = inbox.release_speech(&day).await;
        }
        outcome
    }
}

/// Capability adapter binding `Speech` with runtime `Inbox` and live `Config`
/// so callers can invoke TTS through `rig_driver::ai::TtsCapability`.
#[derive(Clone)]
pub struct BoundSpeech {
    service: std::sync::Arc<Speech>,
    inbox: Inbox,
    settings: tokio::sync::watch::Receiver<chat_core::config::Config>,
}

impl BoundSpeech {
    pub fn new(
        service: std::sync::Arc<Speech>,
        inbox: Inbox,
        settings: tokio::sync::watch::Receiver<chat_core::config::Config>,
    ) -> Self {
        Self {
            service,
            inbox,
            settings,
        }
    }
}

impl rig_driver::ai::TtsCapability for BoundSpeech {
    fn synthesize_speech<'a>(
        &'a self,
        text: &'a str,
    ) -> rig_driver::ai::BoxFuture<'a, Result<Vec<u8>, String>> {
        Box::pin(async move {
            let tts = self.settings.borrow().tts.clone();
            self.service
                .synthesize(&self.inbox, &tts, text)
                .await
                .map_err(str::to_owned)
        })
    }
}

fn looks_like_mp3(bytes: &[u8]) -> bool {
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
fn payload(c: &Tts, text: &str) -> Result<(String, Value), &'static str> {
    let model = c.model.as_deref();
    Ok(match c.provider {
        SpeechProvider::FishAudio => {
            let mut body = json!({"text":text,"format":"mp3","prosody":{"speed":c.speed}});
            if let Some(id) = &c.voice {
                body["reference_id"] = json!(id)
            }
            ("/tts".into(), body)
        }
        SpeechProvider::Openai => (
            "/audio/speech".into(),
            json!({"input":text,"model":model.unwrap_or("gpt-4o-mini-tts"),
            "voice":c.voice.as_deref().unwrap_or("coral"),"response_format":"mp3","speed":c.speed}),
        ),
        SpeechProvider::Elevenlabs => {
            let id = c.voice.as_deref().ok_or("tts_voice_missing")?;
            (
                format!("/text-to-speech/{id}?output_format=mp3_44100_128"),
                json!({"text":text,"model_id":model.unwrap_or("eleven_multilingual_v2"),"voice_settings":{"speed":c.speed.clamp(0.7,1.2)}}),
            )
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chat_core::config::Config;
    fn body(request: &reqwest::Request) -> Value {
        serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap()
    }
    #[tokio::test]
    async fn provider_requests_and_credentials_are_bound_to_their_service() {
        let dir = tempfile::tempdir().unwrap();
        let service = Speech::new(&dir.path().join("chat.db"));
        let mut c = Tts {
            enabled: true,
            voice: Some("voice-id".into()),
            ..Default::default()
        };
        service.save(&c, Some("fish-key")).await.unwrap();
        let req = service.request(&c, "早安").unwrap();
        assert_eq!(req.url().as_str(), "https://api.fish.audio/v1/tts");
        assert_eq!(req.headers()["model"], "s2-pro");
        assert_eq!(req.headers()["authorization"], "Bearer fish-key");
        assert!(req.headers()["authorization"].is_sensitive());
        assert_eq!(
            body(&req),
            json!({"text":"早安","reference_id":"voice-id","format":"mp3","prosody":{"speed":1.0}})
        );
        let action: chat_core::turn::Action = serde_json::from_value(json!({
            "action_id":1,"client_id":"c","account":"bot","conversation":"one",
            "voice":true,"text":"早安","voice_script":"[chuckling]早安"
        }))
        .unwrap();
        let spoken = service.request(&c, action.speech_text(&c)).unwrap();
        assert_eq!(body(&spoken)["text"], "[chuckling]早安");
        c.model = Some("s1".into());
        assert_eq!(action.speech_text(&c), "早安");
        c.model = None;
        c.voice = None;
        assert!(
            body(&service.request(&c, "hi").unwrap())
                .get("reference_id")
                .is_none()
        );
        c.provider = SpeechProvider::Openai;
        assert_eq!(action.speech_text(&c), "早安");
        c.base_url = Some("http://127.0.0.1:8081/v1/".into());
        assert_eq!(service.source(&c), "missing");
        service.save(&c, Some("compatible-key")).await.unwrap();
        let req = service.request(&c, "hi").unwrap();
        assert_eq!(req.url().path(), "/v1/audio/speech");
        assert_eq!(body(&req)["input"], "hi");
        assert_eq!(body(&req)["voice"], "coral");
        c.base_url = Some("http://localhost:8082/v1".into());
        assert_eq!(service.source(&c), "missing");
        c.provider = SpeechProvider::Elevenlabs;
        assert_eq!(payload(&c, "hi").unwrap_err(), "tts_voice_missing");
        c.voice = Some("abc123".into());
        c.speed = 2.;
        service.save(&c, Some("xi-key")).await.unwrap();
        let req = service.request(&c, "hi").unwrap();
        assert_eq!(req.url().path(), "/v1/text-to-speech/abc123");
        assert_eq!(req.headers()["xi-api-key"], "xi-key");
        assert!(!req.headers().contains_key("authorization"));
        assert_eq!(body(&req)["voice_settings"]["speed"].as_f64().unwrap(), 1.2);
    }

    #[tokio::test]
    async fn speech_budget_cannot_be_overspent_or_billed_before_validation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.db");
        let db = Inbox::open(&path).await.unwrap();
        let service = Speech::new(&path);
        let c = Tts {
            enabled: true,
            ..Default::default()
        };
        assert_eq!(
            service.synthesize(&db, &c, &"猫".repeat(501)).await,
            Err("tts_invalid_text")
        );
        assert!(!db.reserve_speech("first", 0).await.unwrap());
        let (a, b) = tokio::join!(db.reserve_speech("first", 1), db.reserve_speech("first", 1));
        assert_ne!(a.unwrap(), b.unwrap());
        assert_eq!(db.speech_used("first").await.unwrap(), 1);
        assert!(db.reserve_speech("next", 1).await.unwrap());
    }

    #[test]
    fn id3_footer_and_zero_padding_precede_the_frame() {
        let mut b = b"ID3\x04\x00\x10\0\0\0\0".to_vec();
        b.extend(b"3DI\x04\x00\x10\0\0\0\0\0\0\xff\xfb\x90");
        b.extend([0; 24]);
        assert!(looks_like_mp3(&b));
        b[15] = 0; // Some encoders do not mirror the header flags.
        assert!(looks_like_mp3(&b));
        b[10] = 0;
        assert!(!looks_like_mp3(&b));
    }

    #[test]
    fn audio_and_config_reject_invalid_input() {
        assert!(!looks_like_mp3(b"{\"error\":\"oops\"}"));
        assert!(!looks_like_mp3(b"ID3\x04\0\0\x7f\x7f\x7f\x7f"));
        let mut audio = b"ID3\x04\0\0\0\0\0\0\xff\xfb\x90\x64".to_vec();
        audio.extend([0; 256]);
        assert!(looks_like_mp3(&audio));
        for bad in [
            "speed=0.1",
            "voice='../evil'",
            "base_url='http://example.org'",
            "base_url='https://key@site.org'",
            "timeout_secs=1000",
        ] {
            assert!(Config::parse(&format!("[tts]\n{bad}")).is_err(), "{bad}");
        }
    }
}
