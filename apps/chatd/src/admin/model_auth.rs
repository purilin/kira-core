use super::{AdminState, ApiError, ApiResponse};
use crate::model_credentials;
use axum::{Json, extract::State, http::StatusCode};
use serde::Deserialize;
use serde_json::json;

pub(super) async fn status(State(state): State<AdminState>) -> ApiResponse {
    let source = if let Some(auth) = state.models.auth() {
        match auth {
            rig_driver::GoogleAuthentication::ApiKey(_) => "stored_key",
            rig_driver::GoogleAuthentication::AccountHome(_) => "stored_account",
        }
    } else if std::env::var_os("GEMINI_API_KEY").is_some_and(|key| !key.is_empty()) {
        "environment_key"
    } else if std::env::var_os("KIRA_GOOGLE_ACP_HOME").is_some_and(|path| !path.is_empty()) {
        "account_directory"
    } else {
        "missing"
    };
    Ok(Json(json!({"source":source})))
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
    if !model_credentials::valid_key(key) {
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

pub(super) async fn image_status(State(state): State<AdminState>) -> ApiResponse {
    Ok(Json(json!({"source":state.models.image_credentials().1})))
}

pub(super) async fn image_update(
    State(state): State<AdminState>,
    Json(input): Json<Update>,
) -> ApiResponse {
    let key = input.api_key.trim();
    if !model_credentials::valid_key(key) {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid_api_key"));
    }
    state
        .models
        .save_image_key(Some(key.into()))
        .await
        .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "api_key_save_failed"))?;
    Ok(Json(json!({"source":"stored_key"})))
}

pub(super) async fn image_remove(State(state): State<AdminState>) -> ApiResponse {
    state
        .models
        .save_image_key(None)
        .await
        .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "api_key_save_failed"))?;
    Ok(Json(json!({"source":state.models.image_credentials().1})))
}
