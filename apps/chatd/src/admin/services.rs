//! Separate secrets per integration and endpoint. Never return the secret itself.
use super::*;
use crate::tool_runtime::integrations::Service;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Input {
    binding: String,
    api_key: String,
}

pub(super) async fn status(
    State(s): State<AdminState>,
    Extension(access): Extension<AdminAccess>,
    Path(kind): Path<String>,
) -> ApiResponse {
    handle(&s, access, &kind, None).await
}
pub(super) async fn save(
    State(s): State<AdminState>,
    Extension(access): Extension<AdminAccess>,
    Path(kind): Path<String>,
    Json(input): Json<Input>,
) -> ApiResponse {
    handle(&s, access, &kind, Some(input)).await
}
async fn handle(
    s: &AdminState,
    access: AdminAccess,
    kind: &str,
    input: Option<Input>,
) -> ApiResponse {
    if !access.can_write {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "owner_only"));
    }
    let service = match kind {
        "transcription" => Service::Transcription,
        "mcp" => Service::Mcp,
        _ => return Err(ApiError::new(StatusCode::NOT_FOUND, "unknown_service")),
    };
    let tools = s.active.borrow().0.tools.clone();
    let endpoint = service.url(&tools);
    let binding = service.binding(&tools);
    if let Some(input) = input {
        if endpoint.is_empty() || input.binding != binding {
            return Err(ApiError::new(StatusCode::CONFLICT, "stale_config"));
        }
        let key = input.api_key.trim();
        if !key.is_empty() && !crate::model_credentials::valid_key(key) {
            return Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid_api_key"));
        }
        s.models
            .save_service_key(&binding, key)
            .await
            .map_err(ApiError::internal)?;
    }
    let saved = s
        .models
        .service_key(&binding)
        .map_err(ApiError::internal)?
        .is_some();
    let mut data = json!({"binding":binding,"saved":saved,"endpoint":endpoint});
    if matches!(service, Service::Transcription) {
        let day = time::OffsetDateTime::now_utc().date().to_string();
        data["used"] = json!(
            s.inbox
                .speech_used(&format!("stt:{day}"))
                .await
                .map_err(ApiError::internal)?
        );
        data["limit"] = json!(tools.transcription_daily_limit);
    }
    Ok(Json(data))
}
