use crate::permissions::Role;
use serde::Deserialize;

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ImageGeneration {
    pub enabled: bool,
    pub provider: ImageProvider,
    pub daily_limit: u32,
    pub min_role: Role,
    pub agy_model: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub timeout_secs: u64,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ImageProvider {
    #[default]
    GoogleAcp,
    Openai,
}

impl Default for ImageGeneration {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: ImageProvider::GoogleAcp,
            daily_limit: 5,
            min_role: Role::Admin,
            agy_model: None,
            model: None,
            base_url: None,
            timeout_secs: 120,
        }
    }
}

impl ImageGeneration {
    pub const DEFAULT_API: &'static str = "https://api.openai.com/v1";
    pub fn endpoint(&self) -> &str {
        self.base_url
            .as_deref()
            .unwrap_or(Self::DEFAULT_API)
            .trim_end_matches('/')
    }

    pub fn available(&self) -> bool {
        self.enabled && self.daily_limit > 0
    }

    pub(super) fn validate(&self) -> Result<(), String> {
        if self.daily_limit > 10_000 {
            return Err("image_generation.daily_limit: expected 0..=10000".into());
        }
        if !(15..=240).contains(&self.timeout_secs) {
            return Err("image_generation.timeout_secs: expected 15..=240".into());
        }
        for (field, model) in [("model", &self.model), ("agy_model", &self.agy_model)] {
            if model
                .as_deref()
                .is_some_and(|value| value.is_empty() || !super::valid_google_model_id(value))
            {
                return Err(format!(
                    "image_generation.{field}: invalid model identifier"
                ));
            }
        }
        if self.base_url.as_deref().is_some_and(|url| {
            url.len() > 2048
                || url.chars().any(char::is_whitespace)
                || url::Url::parse(url).ok().is_none_or(|parsed| {
                    !matches!(parsed.scheme(), "http" | "https")
                        || parsed.host().is_none()
                        || !parsed.username().is_empty()
                        || parsed.password().is_some()
                        || parsed.query().is_some()
                        || parsed.fragment().is_some()
                })
        }) {
            return Err("image_generation.base_url: expected an HTTP(S) API base URL without credentials, query or fragment".into());
        }
        Ok(())
    }
}
