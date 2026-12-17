//! Validate the small declarative form language at both the read and write boundaries.
use serde_json::Value;
use std::collections::{HashMap, HashSet};

fn identifier(s: &str) -> bool {
    s.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && s != "constructor"
        && s != "prototype"
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn keys(v: &Value, allowed: &[&str]) -> bool {
    v.as_object()
        .is_some_and(|map| map.keys().all(|k| allowed.contains(&k.as_str())))
}

fn title(v: &Value) -> bool {
    v["title"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= 64)
        && v.get("description")
            .is_none_or(|d| d.as_str().is_some_and(|s| s.chars().count() <= 256))
}

fn short_string(v: &Value) -> bool {
    v.as_str().is_some_and(|s| s.len() <= 4096)
}

fn number(v: &Value, integer: bool) -> bool {
    v.as_f64().is_some_and(|n| {
        n.is_finite() && (!integer || (n.fract() == 0. && n.abs() <= 9_007_199_254_740_991.))
    })
}

fn valid_type(field: &Value, column: bool) -> bool {
    let kind = field["type"].as_str().unwrap_or_default();
    let numeric = matches!(kind, "number" | "integer");
    if (!numeric
        && ["min", "max", "unit"]
            .iter()
            .any(|key| field.get(key).is_some()))
        || (kind != "string"
            && (field.get("choices").is_some() || field.get("multiline").is_some()))
        || (kind != "table" && field.get("columns").is_some())
    {
        return false;
    }
    match kind {
        "boolean" => true,
        "integer" | "number" => {
            ["min", "max"]
                .iter()
                .all(|k| field.get(k).is_none_or(|v| number(v, kind == "integer")))
                && field["min"].as_f64().unwrap_or(f64::MIN)
                    <= field["max"].as_f64().unwrap_or(f64::MAX)
                && field
                    .get("unit")
                    .is_none_or(|u| u.as_str().is_some_and(|s| s.chars().count() <= 24))
        }
        "string" => {
            let mut seen = HashSet::new();
            field.get("multiline").is_none_or(Value::is_boolean)
                && field.get("choices").is_none_or(|choices| {
                    field["multiline"] != true
                        && choices.as_array().is_some_and(|a| {
                            (1..=64).contains(&a.len())
                                && a.iter().all(|choice| {
                                    keys(choice, &["value", "label"])
                                        && short_string(&choice["value"])
                                        && seen.insert(&choice["value"])
                                        && choice["label"].as_str().is_some_and(|s| {
                                            !s.trim().is_empty() && s.chars().count() <= 64
                                        })
                                })
                        })
                })
        }
        "table" if !column => {
            let mut seen = HashSet::new();
            field["columns"].as_array().is_some_and(|cols| {
                (1..=8).contains(&cols.len())
                    && cols.iter().all(|col| {
                        keys(
                            col,
                            &["key", "title", "type", "min", "max", "unit", "choices"],
                        ) && title(col)
                            && col["key"]
                                .as_str()
                                .is_some_and(|k| k.len() <= 64 && identifier(k) && seen.insert(k))
                            && valid_type(col, true)
                    })
            })
        }
        "array" | "secret" => !column,
        _ => false,
    }
}

fn accepts(field: &Value, v: &Value) -> bool {
    match field["type"].as_str().unwrap_or_default() {
        "boolean" => v.is_boolean(),
        "integer" | "number" => {
            number(v, field["type"] == "integer")
                && v.as_f64().is_some_and(|n| {
                    field["min"].as_f64().is_none_or(|lo| lo <= n)
                        && field["max"].as_f64().is_none_or(|hi| hi >= n)
                })
        }
        "string" => {
            short_string(v)
                && field["choices"]
                    .as_array()
                    .is_none_or(|a| a.iter().any(|c| c["value"] == *v))
        }
        "array" => v
            .as_array()
            .is_some_and(|a| a.len() <= 64 && a.iter().all(short_string)),
        "table" => field["columns"].as_array().is_some_and(|cols| {
            v.as_array().is_some_and(|rows| {
                rows.len() <= 64
                    && rows.iter().all(|row| {
                        row.as_object().is_some_and(|obj| {
                            obj.len() == cols.len()
                                && cols.iter().all(|col| {
                                    col["key"]
                                        .as_str()
                                        .and_then(|key| obj.get(key))
                                        .is_some_and(|cell| accepts(col, cell))
                                })
                        })
                    })
            })
        }),
        "secret" => short_string(v) && v.as_str().is_some_and(|s| !s.trim().is_empty()),
        _ => false,
    }
}

fn valid_field(f: &Value) -> bool {
    if !keys(
        f,
        &[
            "path",
            "title",
            "description",
            "type",
            "min",
            "max",
            "unit",
            "choices",
            "multiline",
            "value",
            "active_value",
            "default",
            "configured",
            "reload",
            "read_only",
            "columns",
            "show_if",
        ],
    ) || !title(f)
        || !valid_type(f, false)
        || !matches!(f["reload"].as_str(), Some("hot" | "reconnect" | "restart"))
        || !f.get("read_only").is_none_or(Value::is_boolean)
    {
        return false;
    }
    if f["type"] == "secret" {
        f["configured"].is_boolean()
            && ["value", "default", "active_value"]
                .iter()
                .all(|k| f.get(k).is_none())
    } else {
        f.get("configured").is_none()
            && accepts(f, &f["value"])
            && ["default", "active_value"]
                .iter()
                .all(|k| f.get(k).is_none_or(|v| accepts(f, v)))
    }
}

pub(super) fn revision(v: &Value) -> Option<&str> {
    v["revision"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
}

pub(super) struct Fields<'a>(HashMap<&'a str, &'a Value>);

impl<'a> Fields<'a> {
    pub fn parse(snapshot: &'a Value) -> Option<Self> {
        revision(snapshot)?;
        let groups = snapshot["groups"].as_array()?;
        if !keys(snapshot, &["revision", "groups"]) || !(1..=16).contains(&groups.len()) {
            return None;
        }
        let mut ids = HashSet::new();
        let mut fields = HashMap::new();
        for group in groups {
            let id = group["id"].as_str()?;
            if !identifier(id)
                || id.len() > 128
                || !ids.insert(id)
                || !title(group)
                || !keys(group, &["id", "title", "description", "fields"])
            {
                return None;
            }
            for f in group["fields"].as_array()? {
                let path = f["path"].as_str()?;
                if path.len() > 128
                    || !path.split('.').all(identifier)
                    || !valid_field(f)
                    || fields.insert(path, f).is_some()
                    || fields.len() > 128
                {
                    return None;
                }
            }
        }
        for f in fields.values() {
            if let Some(cond) = f.get("show_if") {
                let source = fields.get(cond["path"].as_str()?)?;
                if !keys(cond, &["path", "equals"])
                    || source.get("show_if").is_some()
                    || !matches!(
                        source["type"].as_str(),
                        Some("boolean" | "string" | "integer")
                    )
                    || !accepts(source, &cond["equals"])
                {
                    return None;
                }
            }
        }
        Some(Self(fields))
    }

    pub fn check(&self, changes: &Value) -> bool {
        changes.as_object().is_some_and(|patch| {
            !patch.is_empty()
                && patch.iter().all(|(k, v)| {
                    let Some(f) = self.0.get(k.as_str()) else {
                        return false;
                    };
                    f["read_only"] != true
                        && (f["type"] != "secret" || patch.len() == 1)
                        && accepts(f, v)
                        && f.get("show_if").is_none_or(|cond| {
                            cond["path"].as_str().is_some_and(|key| {
                                patch
                                    .get(key)
                                    .or_else(|| self.0.get(key).map(|field| &field["value"]))
                                    .is_some_and(|actual| {
                                        actual == &cond["equals"]
                                            || actual
                                                .as_f64()
                                                .zip(cond["equals"].as_f64())
                                                .is_some_and(|(a, b)| a == b)
                                    })
                            })
                        })
                })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample() -> Value {
        json!({"revision":"r0","groups":[{"id":"basic","title":"配置","fields":[
            {"path":"enabled","type":"boolean","title":"开启","value":false,"reload":"hot"},
            {"path":"interval","type":"integer","title":"间隔","value":3,"min":1,"max":8,
             "show_if":{"path":"enabled","equals":true},"reload":"hot"},
            {"path":"token","type":"secret","title":"令牌","configured":true,"reload":"restart"},
            {"path":"source","type":"string","value":"env","read_only":true,"title":"来源","reload":"hot"},
            {"path":"roles","type":"table","value":[],"title":"角色","reload":"reconnect",
              "columns":[{"key":"user","title":"用户","type":"string"},
                         {"key":"role","title":"角色","type":"string","choices":[{"label":"用户","value":"user"}]}]}
        ]}]})
    }

    #[test]
    fn enforces_declared_fields_types_conditions_and_separate_secret_updates() {
        let data = sample();
        let fields = Fields::parse(&data).unwrap();
        for good in [
            json!({"enabled":true,"interval":5}),
            json!({"token":"replace"}),
            json!({"roles":[{"user":"01","role":"user"}]}),
        ] {
            assert!(fields.check(&good));
        }
        for bad in [
            json!({}),
            json!({"token":""}),
            json!({"enabled":true,"token":"mixed"}),
            json!({"enabled":"true"}),
            json!({"enabled":true,"interval":10}),
            json!({"interval":7}),
            json!({"source":"override"}),
            json!({"unknown":1}),
            json!({"roles":[{"user":"x","role":"admin"}]}),
            json!({"roles":[{"user":"x","role":"user","extra":1}]}),
        ] {
            assert!(!fields.check(&bad));
        }
    }

    #[test]
    fn rejects_leaked_secrets_ambiguous_paths_and_invalid_metadata() {
        for (idx, key, value) in [
            (2, "value", json!("must-not-leak")),
            (2, "active_value", json!("secret")),
            (2, "default", json!("secret")),
            (1, "path", json!("enabled")),
            (0, "path", json!("constructor.x")),
            (0, "path", json!("__proto__")),
            (0, "type", json!("html")),
            (1, "min", json!(6)),
            (1, "show_if", json!({"path":"token","equals":"guess"})),
            (1, "show_if", json!({"path":"interval","equals":3})),
        ] {
            let mut data = sample();
            data["groups"][0]["fields"][idx as usize][key] = value;
            assert!(Fields::parse(&data).is_none());
        }
    }

    #[test]
    fn accepts_typed_kira_protocol_config_snapshot() {
        use kira_protocol::{
            ConfigColumn, ConfigField, ConfigFieldType, ConfigGetResult, ConfigGroup,
            ConfigReload, ConfigSnapshot,
        };

        let snapshot = ConfigSnapshot {
            revision: "rev-1".into(),
            groups: vec![ConfigGroup {
                id: "general".into(),
                title: "General".into(),
                description: None,
                fields: vec![
                    ConfigField {
                        path: "enabled".into(),
                        field_type: ConfigFieldType::Boolean,
                        title: "Enabled".into(),
                        description: None,
                        value: Some(json!(true)),
                        active_value: None,
                        default: Some(json!(true)),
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
                    },
                    ConfigField {
                        path: "interval".into(),
                        field_type: ConfigFieldType::Integer,
                        title: "Interval".into(),
                        description: Some("Polling interval".into()),
                        value: Some(json!(30)),
                        active_value: Some(json!(30)),
                        default: Some(json!(15)),
                        configured: None,
                        read_only: None,
                        reload: ConfigReload::Hot,
                        min: Some(5.0),
                        max: Some(300.0),
                        unit: Some("s".into()),
                        multiline: None,
                        choices: None,
                        columns: None,
                        show_if: Some(json!({"path": "enabled", "equals": true})),
                    },
                    ConfigField {
                        path: "token".into(),
                        field_type: ConfigFieldType::Secret,
                        title: "Token".into(),
                        description: None,
                        value: None,
                        active_value: None,
                        default: None,
                        configured: Some(true),
                        read_only: None,
                        reload: ConfigReload::Restart,
                        min: None,
                        max: None,
                        unit: None,
                        multiline: None,
                        choices: None,
                        columns: None,
                        show_if: None,
                    },
                    ConfigField {
                        path: "roles".into(),
                        field_type: ConfigFieldType::Table,
                        title: "Roles".into(),
                        description: None,
                        value: Some(json!([{"user": "u1"}])),
                        active_value: None,
                        default: None,
                        configured: None,
                        read_only: None,
                        reload: ConfigReload::Hot,
                        min: None,
                        max: None,
                        unit: None,
                        multiline: None,
                        choices: None,
                        columns: Some(vec![ConfigColumn {
                            key: "user".into(),
                            title: "User".into(),
                            field_type: ConfigFieldType::String,
                            min: None,
                            max: None,
                            unit: None,
                            choices: None,
                        }]),
                        show_if: None,
                    },
                ],
            }],
        };
        let wire = serde_json::to_value(ConfigGetResult::ok(snapshot)).unwrap();
        let parsed = Fields::parse(&wire["snapshot"]).expect("typed snapshot must pass schema");
        assert!(parsed.check(&json!({"enabled": true, "interval": 60})));
        assert!(!parsed.check(&json!({"enabled": false, "interval": 60})));
    }
}
