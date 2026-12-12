use super::{AdminState, ApiError, ApiResponse, now_ms, record_mutation};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, patch},
};
use chat_core::inbox::{
    AdminCatalogFilter, AdminMemoryChange, AdminMemoryError, AdminMemoryFilter,
    AdminRelationshipChange, AdminRelationshipCreate,
};
use serde_json::json;

pub(super) fn router() -> Router<AdminState> {
    Router::new()
        .route("/admin/v1/memory/scopes", get(scopes))
        .route("/admin/v1/memory/catalog", get(catalog))
        .route(
            "/admin/v1/memory/catalog/recent/{id}/uses",
            get(recent_uses),
        )
        .route("/admin/v1/memory/library", get(library))
        .route("/admin/v1/memory/library/{id}", patch(edit_memory))
        .route(
            "/admin/v1/memory/relationships",
            get(relationships).post(add_relationship),
        )
        .route(
            "/admin/v1/memory/relationships/{id}",
            patch(edit_relationship),
        )
}

async fn catalog(
    State(state): State<AdminState>,
    Query(filter): Query<AdminCatalogFilter>,
) -> ApiResponse {
    if !filter.valid() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid_filter"));
    }
    let _permit = state
        .report_reads
        .acquire()
        .await
        .map_err(ApiError::internal)?;
    state
        .inbox
        .admin_memory_catalog(&filter)
        .await
        .map(Json)
        .map_err(ApiError::internal)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct UseCursor {
    cursor: Option<i64>,
}

async fn recent_uses(
    State(state): State<AdminState>,
    Path(id): Path<i64>,
    Query(page): Query<UseCursor>,
) -> ApiResponse {
    let _permit = state
        .report_reads
        .acquire()
        .await
        .map_err(ApiError::internal)?;
    state
        .inbox
        .admin_recent_memory_uses(id, page.cursor)
        .await
        .map(Json)
        .map_err(ApiError::internal)
}

fn edit_error(error: AdminMemoryError) -> ApiError {
    match error {
        AdminMemoryError::Invalid => {
            ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid_memory")
        }
        AdminMemoryError::NotFound => ApiError::not_found(),
        AdminMemoryError::Conflict => ApiError::new(StatusCode::CONFLICT, "memory_conflict"),
        AdminMemoryError::Storage(error) => ApiError::internal(error),
    }
}

async fn scopes(State(state): State<AdminState>, Query(page): Query<UseCursor>) -> ApiResponse {
    let _permit = state
        .report_reads
        .acquire()
        .await
        .map_err(ApiError::internal)?;
    state
        .inbox
        .admin_memory_scopes_page(page.cursor)
        .await
        .map(Json)
        .map_err(ApiError::internal)
}

async fn library(
    State(state): State<AdminState>,
    Query(filter): Query<AdminMemoryFilter>,
) -> ApiResponse {
    if !filter.valid() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid_filter"));
    }
    let _permit = state
        .report_reads
        .acquire()
        .await
        .map_err(ApiError::internal)?;
    state
        .inbox
        .admin_memory_library(&filter)
        .await
        .map(Json)
        .map_err(ApiError::internal)
}

async fn edit_memory(
    State(state): State<AdminState>,
    Path(id): Path<i64>,
    Json(change): Json<AdminMemoryChange>,
) -> ApiResponse {
    let revision = state
        .inbox
        .edit_admin_memory(id, &change)
        .await
        .map_err(edit_error)?;
    record_mutation(&state.inbox, "edit_memory", Some(id), true).await;
    Ok(Json(
        json!({"id":id,"revision":revision,"updated_ms":now_ms()}),
    ))
}

async fn relationships(
    State(state): State<AdminState>,
    Query(filter): Query<AdminMemoryFilter>,
) -> ApiResponse {
    if !filter.valid() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid_filter"));
    }
    let _permit = state
        .report_reads
        .acquire()
        .await
        .map_err(ApiError::internal)?;
    state
        .inbox
        .admin_relationships(&filter)
        .await
        .map(Json)
        .map_err(ApiError::internal)
}

async fn add_relationship(
    State(state): State<AdminState>,
    Json(change): Json<AdminRelationshipCreate>,
) -> ApiResponse {
    let id = state
        .inbox
        .add_admin_relationship(&change)
        .await
        .map_err(edit_error)?;
    record_mutation(&state.inbox, "add_relationship", Some(id), true).await;
    Ok(Json(json!({"id":id,"revision":1})))
}

async fn edit_relationship(
    State(state): State<AdminState>,
    Path(id): Path<i64>,
    Json(change): Json<AdminRelationshipChange>,
) -> ApiResponse {
    let revision = state
        .inbox
        .edit_admin_relationship(id, &change)
        .await
        .map_err(edit_error)?;
    record_mutation(
        &state.inbox,
        if change.retire {
            "retire_relationship"
        } else {
            "edit_relationship"
        },
        Some(id),
        true,
    )
    .await;
    Ok(Json(json!({"id":id,"revision":revision})))
}
