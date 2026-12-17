//! Platform capability declarations (`ToolSpec`) and v1 JSON Schema validation.

use crate::authorization::Role;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectKind {
    Read,
    Write,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    Published,
    Commented,
    Reacted,
}

/// A custom tool declared by an adapter in `hello.capabilities`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub id: String,
    pub category: String,
    pub description: String,
    pub input_schema: Value,
    pub output_schema: Value,
    pub effect: EffectKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_kind: Option<ActivityKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_role: Option<Role>,
    #[serde(default)]
    pub usage: String,
}

impl ToolSpec {
    /// Validate that this capability specification conforms to the v1 manifest limits.
    pub fn is_valid(&self) -> bool {
        !self.id.is_empty()
            && self.id.len() <= 64
            && self
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            && !self.category.is_empty()
            && self.category.len() <= 64
            && !self.description.is_empty()
            && self.description.len() <= 512
            && self.usage.len() <= 1024
            && (self.activity_kind.is_none() || self.effect == EffectKind::Write)
            && self.input_schema["type"] == "object"
            && valid_schema(&self.input_schema, 0)
            && valid_schema(&self.output_schema, 0)
    }
}

/// Validate a JSON Schema object against the subset supported by the v1 capability manifest.
pub fn valid_schema(schema: &Value, depth: usize) -> bool {
    let Some(schema) = schema.as_object() else {
        return false;
    };
    if depth > 8
        || schema.len() > 16
        || !schema.keys().all(|key| {
            matches!(
                key.as_str(),
                "type"
                    | "properties"
                    | "required"
                    | "items"
                    | "additionalProperties"
                    | "description"
                    | "enum"
                    | "minimum"
                    | "maximum"
                    | "minLength"
                    | "maxLength"
                    | "maxItems"
            )
        })
    {
        return false;
    }
    if !matches!(
        schema.get("type").and_then(Value::as_str),
        Some("object" | "array" | "string" | "number" | "integer" | "boolean" | "null")
    ) {
        return false;
    }
    schema.iter().all(|(key, value)| match key.as_str() {
        "properties" => value.as_object().is_some_and(|fields| {
            fields.len() <= 32
                && fields
                    .values()
                    .all(|schema| valid_schema(schema, depth + 1))
        }),
        "items" => valid_schema(value, depth + 1),
        "required" => value
            .as_array()
            .is_some_and(|items| items.iter().all(Value::is_string)),
        "enum" => value.as_array().is_some_and(|items| !items.is_empty()),
        "additionalProperties" => value.is_boolean(),
        "minimum" | "maximum" => value.is_number(),
        "minLength" | "maxLength" | "maxItems" => value.as_u64().is_some(),
        "description" => value.is_string(),
        "type" => true,
        _ => false,
    })
}
