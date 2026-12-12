//! Relay admin requests to one authenticated session. Never persist snapshots in Core.
mod schema;

use super::{AdminAccess, AdminState, ApiError, ApiResponse};
use crate::platforms::config::{Failure, Link};
use axum::{
    Extension, Json,
    extract::{Path, Query, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode as Status, header},
    response::{IntoResponse, Response},
};
use schema::{Fields, revision};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Target {
    account: Option<String>,
}

fn unavailable(error: Failure) -> ApiError {
    match error {
        Failure::Offline => ApiError::new(Status::SERVICE_UNAVAILABLE, "adapter_offline"),
        Failure::Unsupported => ApiError::new(Status::CONFLICT, "adapter_config_unsupported"),
        Failure::WrongAccount => ApiError::new(Status::NOT_FOUND, "adapter_account_unknown"),
        Failure::Busy => ApiError::new(Status::TOO_MANY_REQUESTS, "adapter_config_busy"),
        Failure::TooLarge => ApiError::new(Status::PAYLOAD_TOO_LARGE, "adapter_config_large"),
        Failure::Timeout => ApiError::new(Status::GATEWAY_TIMEOUT, "adapter_config_timeout"),
    }
}

fn invalid() -> ApiError {
    ApiError::new(Status::BAD_GATEWAY, "adapter_config_invalid")
}
fn stale() -> ApiError {
    ApiError::new(Status::PRECONDITION_FAILED, "stale_config")
}
fn uncertain() -> ApiError {
    ApiError::new(Status::BAD_GATEWAY, "adapter_save_unknown")
}

struct Editor<'a> {
    state: &'a AdminState,
    id: &'a str,
    account: Option<&'a str>,
    link: Link,
}

impl<'a> Editor<'a> {
    async fn open(
        state: &'a AdminState,
        id: &'a str,
        target: &'a Target,
        access: AdminAccess,
    ) -> Result<Self, ApiError> {
        if !access.can_write {
            return Err(ApiError::new(Status::FORBIDDEN, "read_only"));
        }
        let account = target.account.as_deref();
        if account.is_some_and(|s| s.trim().is_empty()) {
            return Err(unavailable(Failure::WrongAccount));
        }
        let link = state
            .platforms
            .config_link(id, account)
            .await
            .map_err(unavailable)?;
        Ok(Self {
            state,
            id,
            account,
            link,
        })
    }

    async fn send(&self, patch: Option<(&str, Value)>) -> Result<Value, ApiError> {
        let writing = patch.is_some();
        let result = self
            .link
            .request(self.account, patch)
            .await
            .map_err(|error| match error {
                Failure::Timeout if writing => {
                    ApiError::new(Status::GATEWAY_TIMEOUT, "adapter_save_unknown")
                }
                Failure::Offline if writing => uncertain(),
                other => unavailable(other),
            })?;
        if self
            .state
            .platforms
            .current(self.id, self.link.session)
            .await
            .is_none()
        {
            return Err(if writing {
                uncertain()
            } else {
                unavailable(Failure::Offline)
            });
        }
        match result["ok"].as_bool() {
            Some(true) if result.get("error").is_none() => Ok(result),
            Some(false) => Err(match result["error"]["code"].as_str() {
                Some("stale_config") => stale(),
                Some("invalid_value" | "read_only" | "invalid_field") => {
                    ApiError::new(Status::UNPROCESSABLE_ENTITY, "adapter_config_rejected")
                }
                Some("storage_error") => ApiError::new(Status::BAD_GATEWAY, "adapter_save_failed"),
                Some("unsupported") => unavailable(Failure::Unsupported),
                _ if writing => uncertain(),
                _ => invalid(),
            }),
            _ if writing => Err(uncertain()),
            _ => Err(invalid()),
        }
    }

    async fn snapshot(&self) -> Result<(Value, String), ApiError> {
        let mut result = self.send(None).await?;
        let snapshot = result["snapshot"].take();
        // Bind even the field definitions to this form, not just an adapter-supplied revision.
        let binding = serde_json::to_string(&(self.id, self.link.session, self.account, &snapshot))
            .map_err(|_| invalid())?;
        let etag = format!("\"{}\"", crate::digest(&binding));
        Ok((snapshot, etag))
    }
}

pub(super) async fn read(
    State(state): State<AdminState>,
    Extension(access): Extension<AdminAccess>,
    Path(id): Path<String>,
    Query(target): Query<Target>,
) -> Result<Response, ApiError> {
    let editor = Editor::open(&state, &id, &target, access).await?;
    let (snapshot, etag) = editor.snapshot().await?;
    Fields::parse(&snapshot).ok_or_else(invalid)?;
    Ok(([(header::ETAG, etag)], Json(snapshot)).into_response())
}

// Avoid silently overwriting an earlier value when a client repeats a path.
pub(super) struct Changes(Value);
impl<'de> Deserialize<'de> for Changes {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Patch;
        impl<'de> serde::de::Visitor<'de> for Patch {
            type Value = Changes;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a map of unique configuration paths")
            }
            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<Changes, M::Error> {
                let mut changes = serde_json::Map::new();
                while let Some((key, value)) = map.next_entry()? {
                    if changes.insert(key, value).is_some() {
                        return Err(serde::de::Error::custom("duplicate path"));
                    }
                }
                Ok(Changes(Value::Object(changes)))
            }
        }
        deserializer.deserialize_map(Patch)
    }
}

pub(super) async fn write(
    State(state): State<AdminState>,
    Extension(access): Extension<AdminAccess>,
    Path(id): Path<String>,
    Query(target): Query<Target>,
    headers: HeaderMap,
    body: Result<Json<Changes>, JsonRejection>,
) -> ApiResponse {
    let expected = headers
        .get(header::IF_MATCH)
        .ok_or_else(|| ApiError::new(Status::PRECONDITION_REQUIRED, "revision_required"))?;
    let Json(Changes(changes)) = body.map_err(|error| {
        if error.status() == Status::PAYLOAD_TOO_LARGE {
            unavailable(Failure::TooLarge)
        } else {
            ApiError::new(Status::BAD_REQUEST, "invalid_json")
        }
    })?;
    let editor = Editor::open(&state, &id, &target, access).await?;
    // Fresh read avoids retaining credentials or trusting the browser's version of the form.
    let (snapshot, etag) = editor.snapshot().await?;
    if expected.as_bytes() != etag.as_bytes() {
        return Err(stale());
    }
    let fields = Fields::parse(&snapshot).ok_or_else(invalid)?;
    if !fields.check(&changes) {
        return Err(ApiError::new(
            Status::UNPROCESSABLE_ENTITY,
            "adapter_config_rejected",
        ));
    }
    let rev = revision(&snapshot).ok_or_else(invalid)?;
    let result = editor.send(Some((rev, changes))).await;
    tracing::info!(event="admin.adapter_config.patch",client_id=%id,accepted=result.is_ok());
    let response = result?;
    let saved = revision(&response).ok_or_else(uncertain)?;
    Ok(Json(json!({"revision":saved})))
}
