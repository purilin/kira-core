//! Role-based authorization structures exchanged between adapters and chatd.

use crate::scope::Scope;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

/// Authorization protocol version.
pub const AUTHORIZATION_VERSION: u8 = 1;

/// Ordered privilege level reported by a platform adapter.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    #[default]
    Guest,
    User,
    Admin,
}

/// Per-event authorization snapshot attached to an incoming `event` frame.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct EventAuthorization {
    pub role: Role,
    pub revision: String,
}

/// Authorization context attached by chatd to outbound `action` and `media.request` frames.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ActionAuthorization {
    pub origin: Scope,
    pub actors: Vec<String>,
    pub revision: String,
}

/// Adapter authorization declaration sent inside `hello`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Authorization {
    pub version: u8,
    pub revision: String,
    #[serde(default)]
    pub standard: HashMap<String, Role>,
    #[serde(default)]
    pub routes: Vec<Scope>,
    #[serde(default)]
    pub conversation_results: Vec<String>,
}

/// Payload inside an outbound `authz.check` frame asking the adapter to evaluate a permission.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Check {
    pub origin: Scope,
    pub actors: Vec<String>,
    pub target: Scope,
    pub operation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_id: Option<i64>,
}

/// Adapter response payload flattened into `authz.result`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Decision {
    pub role: Role,
    pub allowed: bool,
    pub revision: String,
}

/// Server acknowledgement of adapter-managed authorization inside `hello_ack`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct AuthorizationAck {
    pub version: u8,
}
