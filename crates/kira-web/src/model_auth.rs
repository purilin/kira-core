use super::{AdminAccess, AdminState, ApiError, ApiResponse};
use crate::credentials;
use axum::{
    Extension, Json,
    extract::{Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::json;

pub(super) async fn status(State(state): State<AdminState>) -> ApiResponse {
    Ok(Json(json!({"source": state.models.google_auth_source()})))
}

#[derive(Deserialize)]
pub(super) struct Update {
    api_key: String,
}

pub(super) async fn update(
    State(state): State<AdminState>,
    Json(input): Json<Update>,
) -> ApiResponse {
    let key = input.api_key.trim();
    if !credentials::valid_key(key) {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid_api_key"));
    }
    state
        .models
        .save(key.into())
        .await
        .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "api_key_save_failed"))?;
    tracing::info!(event = "model.credentials_updated", provider = "google_acp");
    Ok(Json(json!({"source":"stored_key"})))
}

#[derive(Deserialize)]
pub(super) struct ImageEndpoint {
    base_url: Option<String>,
}

impl ImageEndpoint {
    fn check(&self, state: &AdminState) -> Result<chat_core::config::ImageGeneration, ApiError> {
        let config = state.active.borrow().0.image_generation.clone();
        if self
            .base_url
            .as_deref()
            .is_some_and(|v| v.trim_end_matches('/') != config.endpoint())
        {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "image_endpoint_changed",
            ));
        }
        Ok(config)
    }
}

pub(super) async fn image_status(
    State(state): State<AdminState>,
    Extension(access): Extension<AdminAccess>,
    Query(endpoint): Query<ImageEndpoint>,
) -> ApiResponse {
    let config = if access.can_write {
        endpoint.check(&state)?
    } else {
        state.active.borrow().0.image_generation.clone()
    };
    Ok(Json(
        json!({"source":state.models.image_credentials(&config).1}),
    ))
}

pub(super) async fn image_update(
    State(state): State<AdminState>,
    Query(endpoint): Query<ImageEndpoint>,
    Json(input): Json<Update>,
) -> ApiResponse {
    let key = input.api_key.trim();
    if !credentials::valid_key(key) {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid_api_key"));
    }
    let config = endpoint.check(&state)?;
    state
        .models
        .save_image_key(&config, key)
        .await
        .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "api_key_save_failed"))?;
    Ok(Json(json!({"source":"stored_key"})))
}

pub(super) async fn image_remove(
    State(state): State<AdminState>,
    Query(endpoint): Query<ImageEndpoint>,
) -> ApiResponse {
    let config = endpoint.check(&state)?;
    state
        .models
        .save_image_key(&config, "")
        .await
        .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "api_key_save_failed"))?;
    Ok(Json(
        json!({"source":state.models.image_credentials(&config).1}),
    ))
}
