use chat_core::{catalog::Scope, permissions::Role};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use tokio::sync::oneshot;
use uuid::Uuid;

#[derive(Clone, Deserialize)]
pub(crate) struct Authorization {
    pub version: u8,
    pub revision: String,
    #[serde(default)]
    pub standard: HashMap<String, Role>,
    #[serde(default)]
    pub routes: Vec<Scope>,
    #[serde(default)]
    pub conversation_results: Vec<String>,
}

#[derive(Serialize)]
pub(crate) struct Check {
    pub origin: Scope,
    pub actors: Vec<String>,
    pub target: Scope,
    pub operation: String,
    pub arguments: Option<Value>,
    pub action_id: Option<i64>,
}

#[derive(Deserialize)]
pub(crate) struct Decision {
    pub role: Role,
    pub allowed: bool,
    pub revision: String,
}

pub(crate) struct Query {
    pub id: Uuid,
    pub check: Check,
    pub reply: oneshot::Sender<Decision>,
}
