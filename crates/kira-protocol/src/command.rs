//! Built-in host command definitions and RPC response frames.

use crate::authorization::Role;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

/// Built-in command ID for querying host system information, performance metrics, and uptime.
pub const COMMAND_SYSINFO: &str = "sysinfo";
/// Maximum number of built-in commands advertised in `hello_ack.commands`.
pub const MAX_COMMANDS: usize = 64;
/// Maximum UTF-8 serialized byte size allowed for `command.invoke.args`.
pub const MAX_COMMAND_ARGS_BYTES: usize = 16 * 1024;

/// Host-advertised built-in command specification returned in `hello_ack.commands`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct CommandSpec {
    /// Canonical command name, e.g. `"sysinfo"`.
    pub name: String,
    /// Suggested default chat trigger for platform adapters, e.g. `"/sysinfo"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_trigger: Option<String>,
    /// Short human-readable description.
    pub description: String,
    /// Minimum platform role required to invoke this command (`None` or `Guest` = unrestricted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_role: Option<Role>,
    /// Optional JSON Schema validating `args` (subset accepted by `tool::valid_schema`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args_schema: Option<Value>,
}

/// Structured error returned inside `command.result`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct CommandError {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl CommandError {
    pub fn new(code: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: None,
        }
    }

    pub fn with_message(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: Some(message.into()),
        }
    }
}

/// Result frame returned by `chatd` in response to `command.invoke`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct CommandResultFrame {
    pub request_id: Uuid,
    pub command: String,
    pub ok: bool,
    /// Ready-to-send plain-text summary for chat adapters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Structured JSON payload for rich rendering (embeds, UI cards, device screens).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<CommandError>,
}

impl CommandResultFrame {
    pub fn ok(
        request_id: Uuid,
        command: impl Into<String>,
        summary: Option<String>,
        data: Value,
    ) -> Self {
        Self {
            request_id,
            command: command.into(),
            ok: true,
            summary,
            data: Some(data),
            error: None,
        }
    }

    pub fn err(
        request_id: Uuid,
        command: impl Into<String>,
        error: CommandError,
    ) -> Self {
        Self {
            request_id,
            command: command.into(),
            ok: false,
            summary: None,
            data: None,
            error: Some(error),
        }
    }
}
