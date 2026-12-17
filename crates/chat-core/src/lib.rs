pub mod attention;
pub mod catalog;
pub mod clock;
pub mod config;
pub mod contact_turn;
pub mod context;
pub mod event;
pub mod inbox;
pub mod media;
pub mod model;
pub mod permissions;
pub mod platform_api;
pub mod plugin;
pub mod turn;

pub use kira_protocol::{TOOL_FILE_UPLOAD, TOOL_MEDIA_FETCH, TOOL_MESSAGE_SEND};

pub fn digest(value: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(value.as_bytes()))
}
