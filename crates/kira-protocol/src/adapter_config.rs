//! Declarative `adapter_config` protocol types for administrator-managed adapter settings.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Adapter configuration side-channel protocol version.
pub const ADAPTER_CONFIG_VERSION: u8 = 1;
/// Maximum serialized byte size for a single `config.get` / `config.patch` / `config.result` frame.
pub const ADAPTER_CONFIG_LIMIT_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AdapterConfigScope {
    Instance,
    Account,
}

/// Adapter configuration capability declaration sent inside `hello.adapter_config`
/// and echoed back in `hello_ack.adapter_config` (with optional `accounts` in admin status).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct AdapterConfigDeclaration {
    pub version: u8,
    pub scopes: Vec<AdapterConfigScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accounts: Option<Vec<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigReload {
    Hot,
    Reconnect,
    Restart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigFieldType {
    Boolean,
    Integer,
    Number,
    String,
    Array,
    Secret,
    Table,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ConfigChoice {
    pub value: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ConfigColumn {
    pub key: String,
    pub title: String,
    #[serde(rename = "type")]
    pub field_type: ConfigFieldType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choices: Option<Vec<ConfigChoice>>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ConfigField {
    pub path: String,
    #[serde(rename = "type")]
    pub field_type: ConfigFieldType,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configured: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reload: Option<ConfigReload>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multiline: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choices: Option<Vec<ConfigChoice>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub columns: Option<Vec<ConfigColumn>>,
}

/// Snapshot body returned inside `config.result` for a `config.get` or successful `config.patch`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ConfigSnapshot {
    pub ok: bool,
    pub revision: String,
    pub fields: Vec<ConfigField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reload: Option<ConfigReload>,
}
