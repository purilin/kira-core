use super::{AdminState, ApiError, ApiResponse};
use axum::{Json, extract::State, http::StatusCode};
use serde::Deserialize;
use serde_json::json;

pub(super) use kira_capabilities::ai::GoogleLogin;

pub(super) async fn start(State(state): State<AdminState>) -> ApiResponse {
    let home = state.models.account_home();
    let models = state.models.clone();
    let (id, url) = state
        .google_login
        .start(home, move || async move {
            models.activate_account().await.map_err(|_| ())
        })
        .await
        .map_err(|code| {
            if code == "agy_login_in_progress" {
                ApiError::new(StatusCode::CONFLICT, code)
            } else {
                login_error(code)
            }
        })?;
    Ok(Json(json!({"id":id.to_string(),"url":url})))
}

#[derive(Deserialize)]
pub(super) struct Cancel {
    id: String,
}

pub(super) async fn cancel(
    State(state): State<AdminState>,
    Json(input): Json<Cancel>,
) -> ApiResponse {
    let id = uuid::Uuid::parse_str(&input.id).map_err(|_| login_error("agy_login_expired"))?;
    Ok(Json(
        json!({"cancelled":state.google_login.cancel(id).await}),
    ))
}

#[derive(Deserialize)]
pub(super) struct Complete {
    id: String,
    code: String,
}

pub(super) async fn complete(
    State(state): State<AdminState>,
    Json(input): Json<Complete>,
) -> ApiResponse {
    let id = uuid::Uuid::parse_str(&input.id).map_err(|_| login_error("agy_login_expired"))?;
    let code = input.code.trim();
    if !crate::model_credentials::valid_key(code) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_agy_login_code",
        ));
    }
    state
        .google_login
        .complete(id, code.to_owned())
        .await
        .map_err(login_error)?;
    tracing::info!(event = "model.credentials_updated", provider = "google_acp");
    Ok(Json(json!({"source":"stored_account"})))
}

fn login_error(code: &'static str) -> ApiError {
    ApiError::new(StatusCode::SERVICE_UNAVAILABLE, code)
}
