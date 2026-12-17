//! Adapter enrollment uses the admin listener, never the model tool catalog.
use super::{AdminState, ApiError, ApiResponse};
use crate::{
    gateway::clients::{self, IssueError},
    gateway::WEB_CLIENT,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde_json::json;
use uuid::Uuid;

pub(super) async fn list(
    State(state): State<AdminState>,
    Extension(access): Extension<super::AdminAccess>,
) -> ApiResponse {
    let clients = state.inbox.clients().await.map_err(ApiError::internal)?;
    let counts = state.platforms.client_status(access.can_write).await;
    let items: Vec<_> = clients
        .into_iter()
        .filter(|(id, _)| id != WEB_CLIENT)
        .map(|(id, label)| {
            let accounts = counts.get(&id);
            json!({
                "id": id, "label": label,
                "online": accounts.is_some(), "account_count": accounts.map(|entry|entry.0),
                "adapter_config":accounts.and_then(|entry|entry.1.as_ref())
            })
        })
        .collect();
    let mut address = state.adapter_address;
    if address.ip().is_unspecified() {
        address.set_ip(if address.is_ipv4() {
            std::net::Ipv4Addr::LOCALHOST.into()
        } else {
            std::net::Ipv6Addr::LOCALHOST.into()
        });
    }
    Ok(Json(
        json!({"url":format!("ws://{address}/v1/connect"),"items":items}),
    ))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NewClient {
    label: String,
}

pub(super) async fn issue(
    State(state): State<AdminState>,
    Json(body): Json<NewClient>,
) -> ApiResponse {
    let label = body.label.trim();
    let (id, token) = clients::issue(&state.inbox, label)
        .await
        .map_err(|error| match error {
            IssueError::Duplicate => ApiError::new(StatusCode::CONFLICT, "duplicate_client"),
            IssueError::InvalidLabel => {
                ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid_client_label")
            }
            IssueError::Storage => ApiError::internal(()),
        })?;
    tracing::info!(event="admin.client.issued", client_id=%id);
    Ok(Json(json!({"id":id,"label":label,"token":token})))
}

// External credentials have UUIDs. The internal web client cannot be targeted.
async fn change(state: &AdminState, id: &str, token: Option<&str>) -> Result<(), ApiError> {
    let uuid = Uuid::parse_str(id).map_err(|_| ApiError::not_found())?;
    if !state
        .gateway
        .change_client_token(uuid, token)
        .await
        .map_err(ApiError::internal)?
    {
        return Err(ApiError::not_found());
    }
    Ok(())
}

pub(super) async fn rotate(State(state): State<AdminState>, Path(id): Path<String>) -> ApiResponse {
    let token = clients::token();
    change(&state, &id, Some(&token)).await?;
    tracing::info!(event="admin.client.rotated", client_id=%id);
    Ok(Json(json!({"id":id,"token":token})))
}

pub(super) async fn revoke(State(state): State<AdminState>, Path(id): Path<String>) -> ApiResponse {
    change(&state, &id, None).await?;
    tracing::info!(event="admin.client.revoked", client_id=%id);
    Ok(Json(json!({"id":id,"revoked":true})))
}
