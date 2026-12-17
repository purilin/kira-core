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

pub(crate) fn valid_api_base_url(value: &str, allow_non_loopback_http: bool) -> bool {
    value.len() <= 2048
        && !value.chars().any(char::is_whitespace)
        && url::Url::parse(value).ok().is_some_and(|u| {
            let local = match u.host() {
                Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
                Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
                Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
                None => false,
            };
            let scheme_ok = u.scheme() == "https"
                || (u.scheme() == "http" && (allow_non_loopback_http || local));
            scheme_ok
                && u.host().is_some()
                && u.username().is_empty()
                && u.password().is_none()
                && u.query().is_none()
                && u.fragment().is_none()
        })
}
