//! A management-only entry to the normal platform gateway. Browsers cannot
//! set a bearer header on a WS upgrade. Exchange it for a short single-use
//! protocol token, never put either credential in the URL or in chat events.
use super::{AdminAccess, AdminState, ApiError, ApiResponse, same_origin};
use axum::{
    Extension, Json,
    extract::{Path, Query, State, WebSocketUpgrade},
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
use chat_core::{catalog::Scope, inbox::HistoryQuery};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Tickets(Mutex<HashMap<Uuid, Instant>>);

pub(super) async fn ticket(State(state): State<AdminState>) -> ApiResponse {
    let mut tickets = state
        .chat_tickets
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    tickets.retain(|_, expires| *expires > now);
    if tickets.len() >= 16 {
        return Err(ApiError::new(StatusCode::TOO_MANY_REQUESTS, "chat_busy"));
    }
    let id = Uuid::new_v4();
    tickets.insert(id, now + Duration::from_secs(20));
    Ok(Json(json!({"ticket":id})))
}

pub(super) async fn connect(
    State(state): State<AdminState>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Result<Response, StatusCode> {
    if !same_origin(&headers) {
        return Err(StatusCode::FORBIDDEN);
    }
    let protocols = headers
        .get(header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|h| h.to_str().ok())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let mut parts = protocols.split(',').map(str::trim);
    if parts.next() != Some("kira.chat.v1") {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let id = parts
        .next()
        .and_then(|p| p.strip_prefix("ticket-"))
        .and_then(|s| Uuid::parse_str(s).ok())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let expires = state
        .chat_tickets
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&id);
    if !expires.is_some_and(|until| until > Instant::now()) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(state.gateway.web_connect(upgrade).await)
}

#[derive(Deserialize)]
pub(super) struct History {
    room: String,
    before: Option<String>,
}

pub(super) async fn history(
    State(state): State<AdminState>,
    Extension(access): Extension<AdminAccess>,
    Query(params): Query<History>,
) -> ApiResponse {
    if !access.can_write {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "read_only"));
    }
    if !matches!(params.room.as_str(), "direct" | "group")
        || params.before.as_ref().is_some_and(|s| {
            s.len() > 48
                || !s.split_once(':').is_some_and(|(a, b)| {
                    a.parse::<i64>().is_ok_and(|n| n > 0) && b.parse::<i64>().is_ok_and(|n| n >= 0)
                })
        })
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_chat_history",
        ));
    }
    let scope = Scope {
        client_id: crate::gateway::WEB_CLIENT.into(),
        account: "kira".into(),
        conversation: params.room,
    };
    let query = HistoryQuery {
        limit: Some(20),
        before: params.before,
        ..Default::default()
    };
    let timezone = state.active.borrow().0.social_contact.timezone.clone();
    let mut data = state
        .inbox
        .search_history_in_timezone(&scope, &query, &timezone)
        .await
        .map_err(ApiError::internal)?;
    let ids: Vec<i64> = data["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e["id"].as_str()?.strip_prefix("event_")?.parse().ok())
        .collect();
    data["turns"] = Value::Array(
        state
            .inbox
            .turn_statuses(&scope, &ids)
            .await
            .map_err(ApiError::internal)?,
    );
    Ok(Json(data))
}

pub(super) async fn file(
    State(state): State<AdminState>,
    Extension(access): Extension<AdminAccess>,
    Path(id): Path<Uuid>,
) -> Result<Response, StatusCode> {
    if !access.can_write {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(state.gateway.web_file(id).await)
}
