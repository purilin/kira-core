use super::{AdminState, ApiError, ApiResponse};
use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use chat_core::config::Config;
use serde_json::{Map, Value, json};
use std::io::Write;
use toml_edit::{DocumentMut, Item, Table};

#[derive(Clone, Copy)]
enum ValueType {
    Bool,
    Integer,
    Text,
}

struct Field {
    path: &'static str,
    kind: ValueType,
    get: fn(&Config) -> Value,
}

const FIELDS: &[Field] = &[
    Field {
        path: "timezone",
        kind: ValueType::Text,
        get: |c| json!(c.timezone),
    },
    Field {
        path: "model.name",
        kind: ValueType::Text,
        get: |c| json!(c.model.name),
    },
    Field {
        path: "model.max_output_tokens",
        kind: ValueType::Integer,
        get: |c| json!(c.model.max_output_tokens),
    },
    Field {
        path: "persona.system_prompt",
        kind: ValueType::Text,
        get: |c| json!(c.persona.system_prompt),
    },
    Field {
        path: "budget.total_cloud_calls_per_day",
        kind: ValueType::Integer,
        get: |c| json!(c.budget.total_cloud_calls_per_day),
    },
    Field {
        path: "budget.proactive_cloud_calls_per_day",
        kind: ValueType::Integer,
        get: |c| json!(c.budget.proactive_cloud_calls_per_day),
    },
    Field {
        path: "attention.pace_replies",
        kind: ValueType::Bool,
        get: |c| json!(c.attention.pace_replies),
    },
    Field {
        path: "attention.direct_quiet_ms",
        kind: ValueType::Integer,
        get: |c| json!(c.attention.direct_quiet_ms),
    },
    Field {
        path: "attention.group_quiet_ms",
        kind: ValueType::Integer,
        get: |c| json!(c.attention.group_quiet_ms),
    },
    Field {
        path: "attention.max_batch_wait_ms",
        kind: ValueType::Integer,
        get: |c| json!(c.attention.max_batch_wait_ms),
    },
    Field {
        path: "turn.history_items",
        kind: ValueType::Integer,
        get: |c| json!(c.turn.history_items),
    },
    Field {
        path: "turn.history_bytes",
        kind: ValueType::Integer,
        get: |c| json!(c.turn.history_bytes),
    },
    Field {
        path: "memory.cross_conversation_search",
        kind: ValueType::Bool,
        get: |c| json!(c.memory.cross_conversation_search),
    },
    Field {
        path: "memory.semantic_calls_per_day",
        kind: ValueType::Integer,
        get: |c| json!(c.memory.semantic_calls_per_day),
    },
    Field {
        path: "logging.level",
        kind: ValueType::Text,
        get: |c| json!(c.logging.level),
    },
];

fn values(config: &Config) -> Map<String, Value> {
    FIELDS
        .iter()
        .filter(|f| f.path != "persona.system_prompt")
        .map(|field| (field.path.to_owned(), (field.get)(config)))
        .collect()
}

fn view_response(body: Value, revision: &str) -> Response {
    let mut response = Json(body).into_response();
    response
        .headers_mut()
        .insert(header::ETAG, format!("\"{revision}\"").parse().unwrap());
    response
}

pub(super) async fn view(State(state): State<AdminState>) -> ApiResponseWithEtag {
    let source = std::fs::read_to_string(&state.config_path).map_err(ApiError::internal)?;
    let revision = crate::digest(&source);
    let parsed = Config::parse(&source).ok();
    let (active, active_revision) = &*state.active.borrow();
    Ok(view_response(
        json!({
            "revision":revision, "active_revision":active_revision,
            "configured":parsed.as_ref().map(values),"effective":values(active),
            "timezone_effective":active.social_contact.timezone,
            "pending_reload":revision != *active_revision,
            "pending_restart":parsed.as_ref().is_some_and(|candidate| crate::requires_restart(active,candidate)),
            "redacted":["persona.system_prompt","model.base_url","environment_credentials"],
        }),
        &revision,
    ))
}

pub(super) async fn schema() -> ApiResponse {
    let defaults = Config::default();
    let items: Vec<_> = FIELDS.iter().map(|field| {
        let secret = field.path == "persona.system_prompt";
        json!({
            "path":field.path,
            "type":match field.kind { ValueType::Bool=>"boolean",ValueType::Integer=>"integer",ValueType::Text=>"string" },
            "default":if secret { Value::Null } else {(field.get)(&defaults)},
            "redacted":secret,"reload":"hot"
        })
    }).collect();
    Ok(Json(json!({"items":items,"next_cursor":null})))
}

type ApiResponseWithEtag = Result<Response, ApiError>;

fn apply(document: &mut DocumentMut, changes: &Map<String, Value>) -> Result<(), ApiError> {
    for (key, value) in changes {
        let invalid_field = || ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid_field");
        let field = FIELDS
            .iter()
            .find(|field| field.path == key)
            .ok_or_else(invalid_field)?;
        let (table, name) = match key.split_once('.') {
            Some((section, name)) => {
                let entry = document.entry(section).or_insert(Item::Table(Table::new()));
                (entry.as_table_like_mut().ok_or_else(invalid_field)?, name)
            }
            None => (
                document.as_table_mut() as &mut dyn toml_edit::TableLike,
                key.as_str(),
            ),
        };
        if value.is_null() {
            table.remove(name);
            continue;
        }
        let data = match field.kind {
            ValueType::Bool => value.as_bool().map(toml_edit::value),
            ValueType::Integer => value.as_i64().map(toml_edit::value),
            ValueType::Text => value.as_str().map(toml_edit::value),
        }
        .ok_or_else(invalid_field)?;
        if let Some(original) = table.get_mut(name) {
            *original = data;
        } else {
            table.insert(name, data);
        }
    }
    Ok(())
}

pub(super) async fn update(
    State(state): State<AdminState>,
    headers: HeaderMap,
    body: Result<Json<Map<String, Value>>, JsonRejection>,
) -> ApiResponseWithEtag {
    let Json(changes) = body.map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "invalid_json"))?;
    let expected = headers
        .get(header::IF_MATCH)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| ApiError::new(StatusCode::PRECONDITION_REQUIRED, "revision_required"))?;
    let stale = || ApiError::new(StatusCode::PRECONDITION_FAILED, "stale_config");
    let _guard = state.patch_lock.lock().await;
    let path = &state.config_path;
    let metadata = std::fs::symlink_metadata(path).map_err(ApiError::internal)?;
    if !metadata.is_file() {
        return Err(ApiError::new(StatusCode::CONFLICT, "config_not_regular"));
    }
    let source = std::fs::read_to_string(path).map_err(ApiError::internal)?;
    let initial_revision = crate::digest(&source);
    if expected != format!("\"{initial_revision}\"") {
        return Err(stale());
    }
    let mut document = source
        .parse::<DocumentMut>()
        .map_err(|_| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid_config"))?;
    apply(&mut document, &changes)?;
    let candidate = document.to_string();
    let parsed = Config::parse(&candidate)
        .map_err(|_| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid_config"))?;
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().expect("resolved config path"))
        .map_err(ApiError::internal)?;
    temp.write_all(candidate.as_bytes())
        .map_err(ApiError::internal)?;
    temp.as_file().sync_all().map_err(ApiError::internal)?;
    if std::fs::read_to_string(path).map_err(ApiError::internal)? != source {
        return Err(stale());
    }
    temp.persist(path).map_err(ApiError::internal)?;
    let revision = crate::digest(&candidate);
    super::record_mutation(
        &state.inbox,
        "patch_config",
        None,
        revision != initial_revision,
    )
    .await;
    let (active, active_revision) = &*state.active.borrow();
    let fields: Vec<_> = changes.keys().collect();
    tracing::info!(event = "admin.config.patch", %revision, ?fields);
    Ok(view_response(
        json!({
            "revision":revision, "active_revision":active_revision,
            "pending_reload":revision != *active_revision,
            "pending_restart":crate::requires_restart(active, &parsed),
        }),
        &revision,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_preserves_disallowed_fields_and_plaintext_comments() {
        let original = "# comments\n[model]\nname='before'\nbase_url='https://example.org'\n";
        let mut doc: DocumentMut = original.parse().unwrap();
        let change = json!({"model.name":"after"});
        apply(&mut doc, change.as_object().unwrap()).unwrap();
        assert!(doc.to_string().starts_with("# comments\n"));
        let config = Config::parse(&doc.to_string()).unwrap();
        assert_eq!(config.model.name, "after");
        assert_eq!(
            config.model.base_url.as_deref(),
            Some("https://example.org")
        );
        let bad = json!({"model.base_url":"http://localhost"});
        assert!(apply(&mut doc, bad.as_object().unwrap()).is_err());
    }
}
