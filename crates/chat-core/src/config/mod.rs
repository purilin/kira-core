mod tts;
pub use tts::{SpeechMarkup, SpeechProvider, Tts};
mod image_generation;
mod schema;
pub use image_generation::{ImageGeneration, ImageProvider};
pub use schema::*;
mod social;
pub use social::{ContactPace, ContactRoute, SocialContact};
mod admin;
pub use admin::Admin;

pub use schema::valid_google_model_id;

pub(crate) fn valid_api_base_url(value: &str) -> bool {
    value.len() <= 2048
        && !value.chars().any(char::is_whitespace)
        && url::Url::parse(value).ok().is_some_and(|u| {
            let local = matches!(u.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
            (u.scheme() == "https" || (u.scheme() == "http" && local))
                && u.host().is_some()
                && u.username().is_empty()
                && u.password().is_none()
                && u.query().is_none()
                && u.fragment().is_none()
        })
}
