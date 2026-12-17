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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigReload {
    Hot,
    Reconnect,
    Restart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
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
    pub active_value: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configured: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only: Option<bool>,
    pub reload: ConfigReload,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_if: Option<Value>,
}

/// Logical section of fields inside a [`ConfigSnapshot`].
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ConfigGroup {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub fields: Vec<ConfigField>,
}

/// Snapshot object nested under `result.snapshot` for a successful `config.get`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ConfigSnapshot {
    pub revision: String,
    pub groups: Vec<ConfigGroup>,
}

/// `config.result.result` payload for a successful `config.get`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ConfigGetResult {
    pub ok: bool,
    pub snapshot: ConfigSnapshot,
}

impl ConfigGetResult {
    pub fn ok(snapshot: ConfigSnapshot) -> Self {
        Self { ok: true, snapshot }
    }
}

/// `config.result.result` payload for a successful `config.patch`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ConfigPatchResult {
    pub ok: bool,
    pub revision: String,
}

impl ConfigPatchResult {
    pub fn ok(revision: impl Into<String>) -> Self {
        Self {
            ok: true,
            revision: revision.into(),
        }
    }
}

/// Structured error body nested under `result.error` when `ok` is `false`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ConfigError {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// `config.result.result` payload for a rejected `config.get` or `config.patch`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ConfigErrorResult {
    pub ok: bool,
    pub error: ConfigError,
}

impl ConfigErrorResult {
    pub fn new(code: impl Into<String>, message: Option<String>) -> Self {
        Self {
            ok: false,
            error: ConfigError {
                code: code.into(),
                message,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn config_get_and_patch_results_match_wire_schema() {
        let get = ConfigGetResult::ok(ConfigSnapshot {
            revision: "rev-1".into(),
            groups: vec![ConfigGroup {
                id: "general".into(),
                title: "General".into(),
                description: None,
                fields: vec![ConfigField {
                    path: "general.enabled".into(),
                    field_type: ConfigFieldType::Boolean,
                    title: "Enabled".into(),
                    description: None,
                    value: Some(json!(true)),
                    active_value: Some(json!(true)),
                    default: Some(json!(false)),
                    configured: None,
                    read_only: None,
                    reload: ConfigReload::Hot,
                    min: None,
                    max: None,
                    unit: None,
                    multiline: None,
                    choices: None,
                    columns: None,
                    show_if: None,
                }],
            }],
        });
        let value = serde_json::to_value(&get).unwrap();
        assert_eq!(value["ok"], true);
        assert_eq!(value["snapshot"]["revision"], "rev-1");
        assert_eq!(value["snapshot"]["groups"][0]["id"], "general");
        assert_eq!(value["snapshot"]["groups"][0]["fields"][0]["reload"], "hot");

        let patch = ConfigPatchResult::ok("rev-2");
        assert_eq!(
            serde_json::to_value(&patch).unwrap(),
            json!({"ok": true, "revision": "rev-2"})
        );

        let err = ConfigErrorResult::new("stale_config", Some("outdated".into()));
        assert_eq!(
            serde_json::to_value(&err).unwrap(),
            json!({"ok": false, "error": {"code": "stale_config", "message": "outdated"}})
        );
    }
}
