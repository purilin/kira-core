use super::{AdminAccess, AdminState, ApiError, ApiResponse};
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use serde::Deserialize;
use serde_json::json;

pub(super) fn router() -> Router<AdminState> {
    Router::new()
        .route("/admin/v1/tts", get(status).put(credentials))
        .route("/admin/v1/tts/preview", post(preview))
        .route("/admin/v1/stickers", get(library).post(import))
        .route("/admin/v1/stickers/{id}", delete(remove))
}
async fn status(
    State(state): State<AdminState>,
    Extension(access): Extension<AdminAccess>,
) -> ApiResponse {
    let c = state.active.borrow().0.tts.clone();
    let day = time::OffsetDateTime::now_utc().date().to_string();
    let used = state
        .inbox
        .speech_used(&day)
        .await
        .map_err(ApiError::internal)?;
    let service = &state.models.speech;
    let binding = access
        .can_write
        .then(|| crate::speech::Speech::binding(&c));
    Ok(Json(
        json!({"source":service.source(&c),"provider":c.provider,"ready":used<c.daily_limit && service.ready(&c),
        "binding":binding,"used":used,"limit":c.daily_limit,"utc_day":day}),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Credential {
    api_key: String,
    binding: String,
}
async fn credentials(
    State(state): State<AdminState>,
    Extension(access): Extension<AdminAccess>,
    Json(input): Json<Credential>,
) -> ApiResponse {
    let c = state.active.borrow().0.tts.clone();
    if crate::speech::Speech::binding(&c) != input.binding {
        return Err(ApiError::new(StatusCode::CONFLICT, "stale_config"));
    }
    let key = input.api_key.trim();
    if (!input.api_key.is_empty() && key.is_empty())
        || (!key.is_empty() && !crate::credentials::valid_key(key))
    {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid_api_key"));
    }
    state
        .models
        .speech
        .save(&c, (!key.is_empty()).then_some(key))
        .await
        .map_err(ApiError::internal)?;
    status(State(state), Extension(access)).await
}

#[derive(Deserialize)]
struct Preview {
    text: String,
    binding: String,
}
async fn preview(
    State(state): State<AdminState>,
    Json(input): Json<Preview>,
) -> Result<Response, ApiError> {
    let c = state.active.borrow().0.tts.clone();
    if crate::speech::Speech::binding(&c) != input.binding {
        return Err(ApiError::new(StatusCode::CONFLICT, "stale_config"));
    }
    let bytes = state
        .models
        .speech
        .synthesize(&state.inbox, &c, &input.text)
        .await
        .map_err(|code| {
            ApiError::new(
                match code {
                    "tts_busy" | "tts_budget_exhausted" => StatusCode::TOO_MANY_REQUESTS,
                    "tts_disabled" | "tts_key_missing" | "tts_invalid_text"
                    | "tts_voice_missing" => StatusCode::BAD_REQUEST,
                    _ => StatusCode::BAD_GATEWAY,
                },
                code,
            )
        })?;
    Ok((
        [
            (header::CONTENT_TYPE, "audio/mpeg"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response())
}
#[derive(Deserialize)]
struct Page {
    before: Option<i64>,
}
async fn library(
    State(state): State<AdminState>,
    Extension(access): Extension<AdminAccess>,
    Query(page): Query<Page>,
) -> ApiResponse {
    if !access.can_write {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "read_only"));
    }
    let items = state
        .inbox
        .sticker_library(page.before.unwrap_or(i64::MAX))
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({"items":items})))
}
#[derive(Deserialize)]
struct Import {
    path: String,
    description: String,
}
async fn import(State(state): State<AdminState>, Json(input): Json<Import>) -> ApiResponse {
    let Some(workspace) = state.workspace else {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "workspace_disabled"));
    };
    let path = input.path.clone();
    let file = tokio::task::spawn_blocking(move || {
        workspace.snapshot_bounded::<{ crate::workspace::stickers::LIMIT }>(&path)
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "file_unavailable"))?;
    let (_, digest, mime) = crate::workspace::stickers::validate(file.bytes.to_vec())
        .await
        .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "invalid_sticker"))?;
    let id = state
        .inbox
        .save_sticker(None, &input.path, &digest, mime, &input.description)
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "invalid_description"))?;
    Ok(Json(json!({"id":id})))
}
async fn remove(State(state): State<AdminState>, Path(id): Path<i64>) -> ApiResponse {
    let changed = state
        .inbox
        .forget_sticker(id)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({"changed":changed})))
}
