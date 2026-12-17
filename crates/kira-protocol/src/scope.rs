//! Conversation scope and actor scoping modes exchanged over the adapter protocol.

use serde::{Deserialize, Serialize};

/// Globally unique conversation scope across all connected platforms.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Scope {
    pub client_id: String,
    pub account: String,
    pub conversation: String,
}

/// How actor IDs are scoped for an adapter's accounts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorScope {
    /// Actor IDs are only meaningful within a single conversation.
    #[default]
    Conversation,
    /// Actor IDs are stable across conversations under the same account.
    Account,
}
