use super::{AdminAccess, AdminState, ApiError, ApiResponse};
use axum::{
    Extension, Json,
    extract::{State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use chat_core::config::Config;
use serde_json::{Map, Value, json};
use std::io::Write;
use toml_edit::{DocumentMut, Item, Table};

const PERSONA: &str = "persona.system_prompt";
const PROMPTS_FILE: &str = "persona.prompts_file";
const TTS_ENDPOINT: &str = "tts.base_url";
const IMAGE_ENDPOINT: &str = "image_generation.base_url";

#[derive(Clone, Copy)]
enum ValueType {
    Bool,
    Integer,
    Number,
    StringList,
    RoleMap,
    Text,
}

struct Field {
    path: &'static str,
    kind: ValueType,
    get: fn(&Config) -> Value,
}

const ROLE_MAP: &str = "permissions.internal.min_role";
const CEILINGS: &str = "permissions.internal.trusted_role_ceiling";
const FIELDS: &[Field] = &[
    Field {
        path: "tools.transcription_enabled",
        kind: ValueType::Bool,
        get: |c| json!(c.tools.transcription_enabled),
    },
    Field {
        path: "tools.transcription_url",
        kind: ValueType::Text,
        get: |c| json!(c.tools.transcription_url),
    },
    Field {
        path: "tools.transcription_model",
        kind: ValueType::Text,
        get: |c| json!(c.tools.transcription_model),
    },
    Field {
        path: "tools.transcription_daily_limit",
        kind: ValueType::Integer,
        get: |c| json!(c.tools.transcription_daily_limit),
    },
    Field {
        path: "tools.mcp_url",
        kind: ValueType::Text,
        get: |c| json!(c.tools.mcp_url),
    },
    Field {
        path: "tools.mcp_tools",
        kind: ValueType::StringList,
        get: |c| json!(c.tools.mcp_tools),
    },
    Field {
        path: "permissions.internal.mode",
        kind: ValueType::Text,
        get: |c| json!(c.permissions.internal.mode),
    },
    Field {
        path: ROLE_MAP,
        kind: ValueType::RoleMap,
        get: |c| json!(c.permissions.internal.min_role),
    },
    Field {
        path: CEILINGS,
        kind: ValueType::RoleMap,
        get: |c| json!(c.permissions.internal.trusted_role_ceiling),
    },
    Field {
        path: "tools.background_tasks",
        kind: ValueType::Bool,
        get: |c| json!(c.tools.background_tasks),
    },
    Field {
        path: "tools.background_min_role",
        kind: ValueType::Text,
        get: |c| json!(c.tools.background_min_role),
    },
    Field {
        path: "tools.web_browse",
        kind: ValueType::Bool,
        get: |c| json!(c.tools.web_browse),
    },
    Field {
        path: "tts.enabled",
        kind: ValueType::Bool,
        get: |c| json!(c.tts.enabled),
    },
    Field {
        path: "tts.provider",
        kind: ValueType::Text,
        get: |c| json!(c.tts.provider),
    },
    Field {
        path: "tts.automatic",
        kind: ValueType::Bool,
        get: |c| json!(c.tts.automatic),
    },
    Field {
        path: "tts.voice",
        kind: ValueType::Text,
        get: |c| json!(c.tts.voice),
    },
    Field {
        path: "tts.model",
        kind: ValueType::Text,
        get: |c| json!(c.tts.model),
    },
    Field {
        path: "tts.base_url",
        kind: ValueType::Text,
        get: |c| json!(c.tts.base_url),
    },
    Field {
        path: "tts.daily_limit",
        kind: ValueType::Integer,
        get: |c| json!(c.tts.daily_limit),
    },
    Field {
        path: "tts.min_role",
        kind: ValueType::Text,
        get: |c| json!(c.tts.min_role),
    },
    Field {
        path: "tts.speed",
        kind: ValueType::Number,
        get: |c| json!(c.tts.speed),
    },
    Field {
        path: "tts.timeout_secs",
        kind: ValueType::Integer,
        get: |c| json!(c.tts.timeout_secs),
    },
    Field {
        path: "turn.parallel_conversations",
        kind: ValueType::Integer,
        get: |c| json!(c.turn.parallel_conversations),
    },
    Field {
        path: "tools.web_search_enabled",
        kind: ValueType::Bool,
        get: |c| json!(c.tools.web_search_enabled),
    },
    Field {
        path: "tools.web_fetch_enabled",
        kind: ValueType::Bool,
        get: |c| json!(c.tools.web_fetch_enabled),
    },
    Field {
        path: "tools.web_fetch_min_role",
        kind: ValueType::Text,
        get: |c| {
            json!(
                if c.permissions.internal.mode == chat_core::permissions::Mode::Roles {
                    c.permissions
                        .internal
                        .required_role("web_fetch")
                        .unwrap_or(c.tools.web_fetch_min_role)
                } else {
                    c.tools.web_fetch_min_role
                }
            )
        },
    },
    Field {
        path: "tools.web_download_max_mb",
        kind: ValueType::Integer,
        get: |c| json!(c.tools.web_download_max_mb),
    },
    Field {
        path: "tools.web_download_ttl_hours",
        kind: ValueType::Integer,
        get: |c| json!(c.tools.web_download_ttl_hours),
    },
    Field {
        path: "tools.web_download_allowed_extensions",
        kind: ValueType::StringList,
        get: |c| json!(c.tools.web_download_allowed_extensions),
    },
    Field {
        path: "tools.workspace_min_role",
        kind: ValueType::Text,
        get: |c| json!(c.tools.workspace_min_role),
    },
    Field {
        path: "tools.workspace_overwrite",
        kind: ValueType::Bool,
        get: |c| json!(c.tools.workspace_overwrite),
    },
    Field {
        path: "workspace.enabled",
        kind: ValueType::Bool,
        get: |c| json!(c.workspace.enabled),
    },
    Field {
        path: "image_generation.enabled",
        kind: ValueType::Bool,
        get: |c| json!(c.image_generation.enabled),
    },
    Field {
        path: "image_generation.provider",
        kind: ValueType::Text,
        get: |c| json!(c.image_generation.provider),
    },
    Field {
        path: "image_generation.daily_limit",
        kind: ValueType::Integer,
        get: |c| json!(c.image_generation.daily_limit),
    },
    Field {
        path: "image_generation.min_role",
        kind: ValueType::Text,
        get: |c| json!(c.image_generation.min_role),
    },
    Field {
        path: "image_generation.model",
        kind: ValueType::Text,
        get: |c| json!(c.image_generation.model),
    },
    Field {
        path: "image_generation.agy_model",
        kind: ValueType::Text,
        get: |c| json!(c.image_generation.agy_model),
    },
    Field {
        path: IMAGE_ENDPOINT,
        kind: ValueType::Text,
        get: |c| json!(c.image_generation.base_url),
    },
    Field {
        path: "image_generation.timeout_secs",
        kind: ValueType::Integer,
        get: |c| json!(c.image_generation.timeout_secs),
    },
    Field {
        path: "turn.max_visible_tools",
        kind: ValueType::Integer,
        get: |c| json!(c.turn.max_visible_tools),
    },
    Field {
        path: "turn.max_tool_calls",
        kind: ValueType::Integer,
        get: |c| json!(c.turn.max_tool_calls),
    },
    Field {
        path: "turn.max_model_calls",
        kind: ValueType::Integer,
        get: |c| json!(c.turn.max_model_calls),
    },
    Field {
        path: "attention.background_check_interval_secs",
        kind: ValueType::Integer,
        get: |c| json!(c.attention.background_check_interval_secs),
    },
    Field {
        path: "server.write_action_timeout_secs",
        kind: ValueType::Integer,
        get: |c| json!(c.server.write_action_timeout_secs),
    },
    Field {
        path: "model.frequency_penalty",
        kind: ValueType::Number,
        get: |c| json!(c.model.frequency_penalty),
    },
    Field {
        path: "model.presence_penalty",
        kind: ValueType::Number,
        get: |c| json!(c.model.presence_penalty),
    },
    Field {
        path: "model.top_p",
        kind: ValueType::Number,
        get: |c| json!(c.model.top_p),
    },
    Field {
        path: "model.temperature",
        kind: ValueType::Number,
        get: |c| json!(c.model.temperature),
    },
    Field {
        path: "model.image_read_mode",
        kind: ValueType::Text,
        get: |c| {
            json!(
                if c.model.image_read_mode == chat_core::config::ImageReadMode::Inline {
                    "inline"
                } else {
                    "on_demand"
                }
            )
        },
    },
    Field {
        path: "model.input_modalities",
        kind: ValueType::StringList,
        get: |c| json!(c.model.input_modalities),
    },
    Field {
        path: "timezone",
        kind: ValueType::Text,
        get: |c| json!(c.timezone),
    },
    Field {
        path: "model.provider",
        kind: ValueType::Text,
        get: |c| json!(c.model.provider),
    },
    Field {
        path: "model.name",
        kind: ValueType::Text,
        get: |c| json!(c.model.name),
    },
    Field {
        path: "model.acp_reuse_process",
        kind: ValueType::Bool,
        get: |c| json!(c.model.acp_reuse_process),
    },
    Field {
        path: "model.acp_thinking_level",
        kind: ValueType::Text,
        get: |c| json!(c.model.acp_thinking_level),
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
        path: PROMPTS_FILE,
        kind: ValueType::Text,
        get: |c| json!(c.persona.prompts_file),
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
        path: "social_contact.pace",
        kind: ValueType::Text,
        get: |c| json!(c.social_contact.pace),
    },
    Field {
        path: "social_contact.quiet_start_hour",
        kind: ValueType::Integer,
        get: |c| json!(c.social_contact.quiet_start_hour),
    },
    Field {
        path: "social_contact.quiet_end_hour",
        kind: ValueType::Integer,
        get: |c| json!(c.social_contact.quiet_end_hour),
    },
    Field {
        path: "social_contact.relationship_mode",
        kind: ValueType::Bool,
        get: |c| json!(c.social_contact.relationship_mode),
    },
    Field {
        path: "attention.continuation_enabled",
        kind: ValueType::Bool,
        get: |c| json!(c.attention.continuation_enabled),
    },
    Field {
        path: "attention.wait_minutes",
        kind: ValueType::Integer,
        get: |c| json!(c.attention.wait_minutes),
    },
    Field {
        path: "attention.max_checks",
        kind: ValueType::Integer,
        get: |c| json!(c.attention.max_checks),
    },
    Field {
        path: "attention.pace_replies",
        kind: ValueType::Bool,
        get: |c| json!(c.attention.pace_replies),
    },
    Field {
        path: "attention.legacy_message_delivery",
        kind: ValueType::Text,
        get: |c| json!(c.attention.legacy_message_delivery),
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
        path: "attention.group_observation_calls_per_day",
        kind: ValueType::Integer,
        get: |c| json!(c.attention.group_observation_calls_per_day),
    },
    Field {
        path: "attention.group_sleep_minutes",
        kind: ValueType::Integer,
        get: |c| json!(c.attention.group_sleep_minutes),
    },
    Field {
        path: "attention.wake_keywords",
        kind: ValueType::StringList,
        get: |c| json!(c.attention.wake_keywords),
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

fn values(config: &Config, can_write: bool) -> Map<String, Value> {
    FIELDS
        .iter()
        .filter(|f| can_write || !is_readonly_redacted(f.path))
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

const READONLY_REDACTED: [&str; 7] = [
    PERSONA,
    PROMPTS_FILE,
    IMAGE_ENDPOINT,
    TTS_ENDPOINT,
    "tools.transcription_url",
    "tools.mcp_url",
    "tools.mcp_tools",
];

fn is_readonly_redacted(path: &str) -> bool {
    READONLY_REDACTED.contains(&path)
}

fn configured_paths(source: &str) -> Vec<&'static str> {
    let Ok(document) = source.parse::<DocumentMut>() else {
        return Vec::new();
    };
    FIELDS
        .iter()
        .filter(|field| {
            field
                .path
                .split('.')
                .try_fold(document.as_item(), |v, k| v.get(k))
                .is_some()
        })
        .map(|field| field.path)
        .collect()
}

pub(super) async fn view(
    State(state): State<AdminState>,
    Extension(access): Extension<AdminAccess>,
) -> ApiResponseWithEtag {
    let config_path = state.config_path.clone();
    let source = tokio::task::spawn_blocking(move || std::fs::read_to_string(&config_path))
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::internal)?;
    let revision = crate::digest(&source);
    let parsed = Config::parse(&source).ok();
    let adapter_guidance = if access.can_write {
        Some(state.platforms.admin_prompt_guidance().await)
    } else {
        None
    };
    let day = chat_core::clock::utc_today();
    let image_used = state
        .inbox
        .image_generation_used(&day)
        .await
        .map_err(ApiError::internal)?;
    let adapters = state.platforms.admin_adapters(false).await;
    let (active, active_revision) = &*state.active.borrow();
    let mut redacted = vec!["model.base_url", "environment_credentials"];
    if !access.can_write {
        redacted.extend(READONLY_REDACTED);
        redacted.push("prompt_layers");
    }
    Ok(view_response(
        json!({
            "revision":revision, "active_revision":active_revision,
            "configured":parsed.as_ref().map(|config| values(config, access.can_write)),
            "effective":values(active, access.can_write),
            "tool_status":{"workspace_enabled":active.workspace.enabled,"adapters":adapters,
                "legacy_drawing_rule":source.parse::<DocumentMut>().ok().and_then(|d|
                    d.get("permissions")?.get("internal")?.get("min_role")?.get("image_generate")?.as_str().map(str::to_owned)),
                "search_key_configured":state.models.search().is_some(),
                "permissions":match active.permissions.internal.mode {
                    chat_core::permissions::Mode::Roles=>"roles", _=>"legacy"
                }},
            "prompt_layers":access.can_write.then(kira_capabilities::ai::chat_prompt_layers),
            "image_generation_usage":{"utc_day":day,"used":image_used,"workspace_enabled":active.workspace.enabled},
            "adapter_guidance":adapter_guidance,
            "configured_paths":configured_paths(&source),
            "can_write":access.can_write,
            "timezone_effective":active.social_contact.timezone,
            "relationship_mode_effective":active.social_contact.uses_relationships(),
            "custom_endpoint_configured":parsed.as_ref().map(|c|c.model.base_url.is_some()),
            "custom_endpoint_effective":active.model.base_url.is_some(),
            "pending_reload":revision != *active_revision,
            "pending_restart":parsed.as_ref().is_some_and(|candidate| crate::requires_restart(active,candidate)),
            "redacted":redacted,
        }),
        &revision,
    ))
}

fn field_requires_restart(path: &str) -> bool {
    path.starts_with("workspace.")
        || path.starts_with("admin.")
        || path.starts_with("plugins.")
        || matches!(
            path,
            "server.listen" | "storage.path" | "logging.directory" | "logging.keep_daily_files"
        )
}

pub(super) async fn schema(Extension(access): Extension<AdminAccess>) -> ApiResponse {
    let defaults = Config::default();
    let items: Vec<_> = FIELDS.iter().map(|field| {
        let secret = is_readonly_redacted(field.path) && !access.can_write;
        json!({
            "path":field.path,
            "type":match field.kind { ValueType::Bool=>"boolean",ValueType::Integer=>"integer",ValueType::Number=>"number",ValueType::StringList=>"array", ValueType::RoleMap=>"object",ValueType::Text=>"string" },
            "default":if secret { Value::Null } else {(field.get)(&defaults)},
            "redacted":secret,"multiline":field.path == PERSONA,"reload":if field_requires_restart(field.path) {"restart"} else {"hot"}
        })
    }).collect();
    Ok(Json(json!({"items":items,"next_cursor":null})))
}

type ApiResponseWithEtag = Result<Response, ApiError>;

fn apply(document: &mut DocumentMut, changes: &Map<String, Value>) -> Result<(), ApiError> {
    let old_drawing = document
        .get("permissions")
        .and_then(|v| v.get("internal"))
        .and_then(|v| v.get("min_role"))
        .and_then(|v| v.get("image_generate"))
        .cloned();
    for (key, value) in changes {
        let field = FIELDS
            .iter()
            .find(|field| field.path == key)
            .ok_or_else(|| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid_field"))?;
        let invalid_field = || {
            ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid_field").with_field(field.path)
        };
        let mut path = key.split('.').peekable();
        let mut table: &mut dyn toml_edit::TableLike = document.as_table_mut();
        let name = loop {
            let segment = path.next().ok_or_else(invalid_field)?;
            if path.peek().is_none() {
                break segment;
            }
            if !table.contains_key(segment) {
                table.insert(segment, Item::Table(Table::new()));
            }
            table = table
                .get_mut(segment)
                .and_then(Item::as_table_like_mut)
                .ok_or_else(invalid_field)?;
        };
        if value.is_null() {
            if key == ROLE_MAP
                && let Some(old) = old_drawing.clone()
            {
                let mut roles = Table::new();
                roles.insert("image_generate", old);
                table.insert(name, Item::Table(roles));
                continue;
            }
            table.remove(name);
            continue;
        }
        let data = match field.kind {
            ValueType::RoleMap => {
                let entries = value.as_object().ok_or_else(invalid_field)?;
                if entries.len() > 512 {
                    return Err(invalid_field());
                }
                let mut roles = Table::new();
                for (id, role) in entries {
                    let Some(role_str) = role
                        .as_str()
                        .filter(|v| matches!(*v, "guest" | "user" | "admin"))
                    else {
                        return Err(invalid_field());
                    };
                    if id.is_empty() || id.len() > 256 || id.chars().any(char::is_control) {
                        return Err(invalid_field());
                    }
                    if key == ROLE_MAP
                        && id.contains('*')
                        && id != "*"
                        && !id
                            .strip_suffix(".*")
                            .or_else(|| id.strip_suffix("_*"))
                            .is_some_and(|p| !p.is_empty() && !p.contains(['.', '_', '*']))
                    {
                        return Err(invalid_field());
                    }
                    roles.insert(id, toml_edit::value(role_str));
                }
                if key == ROLE_MAP {
                    if let Some(old) = old_drawing.clone() {
                        roles.insert("image_generate", old);
                    } else if roles.contains_key("image_generate") {
                        return Err(invalid_field());
                    }
                }
                Some(Item::Table(roles))
            }
            ValueType::Bool => value.as_bool().map(toml_edit::value),
            ValueType::Integer => value.as_i64().map(toml_edit::value),
            ValueType::Number => value.as_f64().map(toml_edit::value),
            ValueType::StringList => value.as_array().and_then(|items| {
                items
                    .iter()
                    .map(Value::as_str)
                    .collect::<Option<toml_edit::Array>>()
                    .map(toml_edit::value)
            }),
            ValueType::Text => value.as_str().map(toml_edit::value),
        }
        .ok_or_else(invalid_field)?;
        if let Some(original) = table.get_mut(name) {
            let mut data = data;
            if let (Some(old), Some(new)) = (original.as_value(), data.as_value_mut()) {
                *new.decor_mut() = old.decor().clone();
            }
            *original = data;
        } else {
            table.insert(name, data);
        }
    }
    // A single web-reading selector controls both pre-existing floors.
    // Never grant a missing strict allowlist entry implicitly.
    if let Some(role) = changes.get("tools.web_fetch_min_role")
        && let Some(internal) = document
            .get_mut("permissions")
            .and_then(|v| v.get_mut("internal"))
        && internal.get("mode").and_then(Item::as_str) == Some("roles")
        && let Some(rules) = internal
            .get_mut("min_role")
            .and_then(Item::as_table_like_mut)
        && (rules.contains_key("web_fetch")
            || rules.contains_key("web.*")
            || rules.contains_key("web_*")
            || rules.contains_key("*"))
    {
        rules.insert(
            "web_fetch",
            toml_edit::value(role.as_str().unwrap_or("user")),
        );
    }
    // Only an explicit change of the drawing threshold may remove the old
    // floor. Editing unrelated tools must not silently grant drawing access.
    if changes.contains_key("image_generation.min_role")
        && let Some(rules) = document
            .get_mut("permissions")
            .and_then(|v| v.get_mut("internal"))
            .and_then(|v| v.get_mut("min_role"))
            .and_then(Item::as_table_like_mut)
    {
        rules.remove("image_generate");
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
        .map(str::to_owned)
        .ok_or_else(|| ApiError::new(StatusCode::PRECONDITION_REQUIRED, "revision_required"))?;
    let fields: Vec<String> = changes.keys().cloned().collect();
    let _guard = state.patch_lock.lock().await;
    let path = state.config_path.clone();
    let (initial_revision, revision, parsed) = tokio::task::spawn_blocking(move || {
        let stale = || ApiError::new(StatusCode::PRECONDITION_FAILED, "stale_config");
        let metadata = std::fs::symlink_metadata(&path).map_err(ApiError::internal)?;
        if !metadata.is_file() {
            return Err(ApiError::new(StatusCode::CONFLICT, "config_not_regular"));
        }
        let source = std::fs::read_to_string(&path).map_err(ApiError::internal)?;
        let initial_revision = crate::digest(&source);
        if expected != format!("\"{initial_revision}\"") {
            return Err(stale());
        }
        let mut document = source
            .parse::<DocumentMut>()
            .map_err(|_| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid_config"))?;
        apply(&mut document, &changes)?;
        let candidate = document.to_string();
        let parsed = Config::parse(&candidate).map_err(|message| {
            let error = ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid_config");
            let path = message.split_once(':').map(|(path, _)| path);
            match FIELDS.iter().find(|field| Some(field.path) == path) {
                Some(field) => error.with_field(field.path),
                None => error,
            }
        })?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(std::path::Path::new("."));
        let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(ApiError::internal)?;
        temp.write_all(candidate.as_bytes())
            .map_err(ApiError::internal)?;
        if let Err(error) = temp.as_file().set_permissions(metadata.permissions()) {
            tracing::warn!(event = "config.permissions_preserve_failed", path = %path.display(), %error);
        }
        temp.as_file().sync_all().map_err(ApiError::internal)?;
        if std::fs::read_to_string(&path).map_err(ApiError::internal)? != source {
            return Err(stale());
        }
        temp.persist(&path).map_err(ApiError::internal)?;
        let revision = crate::digest(&candidate);
        Ok((initial_revision, revision, parsed))
    })
    .await
    .map_err(ApiError::internal)??;
    super::record_mutation(
        &state.inbox,
        "patch_config",
        None,
        revision != initial_revision,
    )
    .await;
    let (active, active_revision) = &*state.active.borrow();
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
    fn permission_patch_preserves_legacy_floor_until_explicit_edit() {
        let mut doc = "[permissions.internal]\nmode='roles'\n[permissions.internal.min_role]\nimage_generate='admin'\n[image_generation]\nmin_role='guest'\n".parse::<DocumentMut>().unwrap();
        let read = |doc: &DocumentMut| Config::parse(&doc.to_string()).unwrap();
        assert_eq!(json!(read(&doc).image_generation.min_role), "admin");
        apply(&mut doc,json!({"permissions.internal.min_role":{"workspace.read":"user"},"permissions.internal.trusted_role_ceiling":{"app.a":"admin"}}).as_object().unwrap()).unwrap();
        assert_eq!(json!(read(&doc).image_generation.min_role), "admin");
        apply(
            &mut doc,
            json!({"image_generation.min_role":"guest"})
                .as_object()
                .unwrap(),
        )
        .unwrap();
        let config = read(&doc);
        assert_eq!(json!(config.image_generation.min_role), "guest");
        assert!(!doc.to_string().contains("image_generate"));
        assert!(
            config
                .permissions
                .internal
                .min_role
                .contains_key("workspace.read")
        );
        assert!(
            config
                .permissions
                .internal
                .trusted_role_ceiling
                .contains_key("app.a")
        );
        assert!(
            apply(
                &mut doc,
                json!({"permissions.internal.min_role":{"workspace.read":"wrong"}})
                    .as_object()
                    .unwrap()
            )
            .is_err()
        );
    }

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

    #[test]
    fn provider_patch_preserves_openai_settings_without_exposing_the_endpoint() {
        let source =
            "[model]\nname='deepseek-chat'\nbase_url='https://example.org'\ntemperature=0.7\n";
        let mut doc: DocumentMut = source.parse().unwrap();
        let switch = json!({"model.provider":"google_acp","model.name":"flash"});
        apply(&mut doc, switch.as_object().unwrap()).unwrap();
        let config = Config::parse(&doc.to_string()).unwrap();
        let visible = values(&config, true);
        assert_eq!(visible["model.provider"], "google_acp");
        assert_eq!(visible["model.name"], "flash");
        assert!(!visible.contains_key("model.base_url"));

        let switch = json!({"model.provider":"openai","model.name":"deepseek-chat"});
        apply(&mut doc, switch.as_object().unwrap()).unwrap();
        let config = Config::parse(&doc.to_string()).unwrap();
        assert_eq!(
            config.model.base_url.as_deref(),
            Some("https://example.org")
        );
        assert_eq!(config.model.temperature, Some(0.7));
    }
}
