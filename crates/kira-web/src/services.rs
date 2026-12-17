//! Separate secrets per integration and endpoint. Never return the secret itself.
use super::*;
use crate::tool_runtime::integrations::Service;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Input {
    binding: String,
    api_key: String,
}

impl Input {
    fn key(&self) -> Result<&str, ApiError> {
        let key = self.api_key.trim();
        // Only the explicit empty string is a deletion. Pasted whitespace is an error.
        if !self.api_key.is_empty() && !crate::model_credentials::valid_key(key) {
            return Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid_api_key"));
        }
        Ok(key)
    }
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
    if matches!(kind, "web-search" | "openai") {
        return provider(s, kind, input).await;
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
        let key = input.key()?;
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

/// The browser never selects the recipient or supplies a filesystem key.
async fn provider(s: &AdminState, kind: &str, input: Option<Input>) -> ApiResponse {
    let search = kind == "web-search";
    let model = s.active.borrow().0.model.clone();
    let (binding, endpoint, env) = if search {
        (
            ModelCredentials::search_binding(),
            crate::web_search::ENDPOINT.to_owned(),
            "BRAVE_SEARCH_API_KEY",
        )
    } else {
        (
            ModelCredentials::openai_binding(&model),
            kira_capabilities::ai::openai_endpoint(&model),
            "OPENAI_API_KEY",
        )
    };
    let url = url::Url::parse(&endpoint)
        .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "invalid_service_url"))?;
    let secure = url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && (url.scheme() == "https"
            || (url.scheme() == "http"
                && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))));
    if let Some(input) = input {
        if input.binding != binding {
            return Err(ApiError::new(StatusCode::CONFLICT, "stale_config"));
        }
        let key = input.key()?;
        if !key.is_empty() && !secure {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "invalid_service_url",
            ));
        }
        if search {
            s.models.save_search_key(key).await
        } else {
            s.models.save_openai_key(&model, key).await
        }
        .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "api_key_save_failed"))?;
    }
    let environment =
        std::env::var(env).is_ok_and(|k| crate::model_credentials::valid_key(k.trim()));
    let (saved, last_check) = if search {
        let client = s.models.search();
        let check = client
            .as_ref()
            .and_then(|c| *c.last_check.lock().unwrap_or_else(|e| e.into_inner()));
        (
            client.is_some_and(|c| c.stored),
            check.map(|(at, result)| json!({"at":at,"result":result})),
        )
    } else {
        (
            s.models
                .service_key(&binding)
                .map_err(ApiError::internal)?
                .is_some(),
            None,
        )
    };
    let source = if saved {
        "stored_key"
    } else if environment {
        "environment_key"
    } else {
        "missing"
    };
    Ok(Json(
        json!({"binding":binding,"origin":url.origin().ascii_serialization(),"secure":secure,
        "saved":saved,"source":source,"environment":environment,"last_check":last_check}),
    ))
}
