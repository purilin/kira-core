use crate::permissions::Role;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SpeechProvider {
    #[default]
    FishAudio,
    Openai,
    Elevenlabs,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Tts {
    pub enabled: bool,
    pub provider: SpeechProvider,
    pub model: Option<String>,
    pub voice: Option<String>,
    pub base_url: Option<String>,
    pub speed: f64,
    pub daily_limit: u32,
    pub min_role: Role,
    pub automatic: bool,
    pub timeout_secs: u64,
}

impl Default for Tts {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: SpeechProvider::FishAudio,
            model: None,
            voice: None,
            base_url: None,
            speed: 1.0,
            daily_limit: 30,
            min_role: Role::User,
            automatic: false,
            timeout_secs: 20,
        }
    }
}

/// The subset of delivery cues Kira offers for a single voice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpeechMarkup {
    FishS1,
    FishS2,
    FishS3,
}

impl Tts {
    pub fn fish_model(&self) -> &str {
        self.model.as_deref().unwrap_or("s2-pro")
    }

    pub fn speech_markup(&self) -> Option<SpeechMarkup> {
        if self.provider != SpeechProvider::FishAudio {
            return None;
        }
        match self.fish_model() {
            "s1" => Some(SpeechMarkup::FishS1),
            "s2-pro" | "s2.1-pro" => Some(SpeechMarkup::FishS2),
            "s3-pro" | "drama-3" => Some(SpeechMarkup::FishS3),
            _ => None,
        }
    }

    pub fn endpoint(&self) -> &str {
        match self.provider {
            SpeechProvider::FishAudio => "https://api.fish.audio/v1",
            SpeechProvider::Openai => self
                .base_url
                .as_deref()
                .unwrap_or("https://api.openai.com/v1")
                .trim_end_matches('/'),
            SpeechProvider::Elevenlabs => "https://api.elevenlabs.io/v1",
        }
    }
    pub(super) fn validate(&self) -> Result<(), String> {
        if !(0.5..=2.0).contains(&self.speed)
            || self.daily_limit > 10000
            || !(3..=60).contains(&self.timeout_secs)
        {
            return Err(
                "tts: speed must be 0.5..=2, daily_limit 0..=10000, timeout_secs 3..=60".into(),
            );
        }
        for (field, allow_path) in [
            (&self.model, true),
            (&self.voice, self.provider != SpeechProvider::Elevenlabs),
        ] {
            let Some(value) = field else { continue };
            if value.is_empty()
                || value.len() > 160
                || !value.bytes().all(|c| {
                    c.is_ascii_alphanumeric() || b"_-.:".contains(&c) || (allow_path && c == b'/')
                })
                || value.split('/').any(|s| matches!(s, "" | "." | ".."))
            {
                return Err("tts: invalid model or voice ID".into());
            }
        }
        if self.base_url.as_deref().is_some_and(|v| {
            v.len() > 2048
                || v.chars().any(char::is_whitespace)
                || url::Url::parse(v).ok().is_none_or(|u| {
                    let local = matches!(u.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
                    !(u.scheme() == "https" || (u.scheme() == "http" && local))
                        || u.host().is_none()
                        || !u.username().is_empty()
                        || u.password().is_some()
                        || u.query().is_some()
                        || u.fragment().is_some()
                })
        }) {
            return Err(
                "tts.base_url: use HTTPS or a loopback HTTP endpoint without credentials or query"
                    .into(),
            );
        }
        Ok(())
    }
}
