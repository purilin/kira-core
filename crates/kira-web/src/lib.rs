pub(crate) use chat_core::digest;
pub(crate) use kira_capabilities::{
    ai::{credentials as model_credentials, speech},
    tools::{self as tool_runtime, web_search},
    workspace::{self, stickers},
};
pub(crate) use kira_gateway::{self as gateway, platforms};

pub(crate) fn requires_restart(old: &chat_core::config::Config, new: &chat_core::config::Config) -> bool {
    old.requires_restart(new)
}
mod adapter_config;
mod chat;
mod clients;
mod configuration;
mod events;
mod expression;
mod google_login;
mod library;
mod life;
mod memory_library;
mod model_auth;
mod observability;
mod services;
mod ui;

use crate::{model_credentials::ModelCredentials, platforms::PlatformSessions};
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
};
use chat_core::{
    config::Config,
    inbox::{GuidanceError, GuidanceUpdate, Inbox, LabelMerge, MemoryIdentity, MemoryLabel},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{path::PathBuf, sync::Arc};
use subtle::ConstantTimeEq;
use tokio::sync::watch;

#[derive(Clone)]
struct Credentials {
    read: [u8; 32],
    write: Option<[u8; 32]>,
}

impl Credentials {
    fn load() -> Result<Self, &'static str> {
        fn token(name: &str) -> Result<Option<[u8; 32]>, &'static str> {
            let Ok(value) = std::env::var(name) else {
                return Ok(None);
            };
            if value.len() < 32 || !value.bytes().all(|byte| byte.is_ascii_graphic()) {
                return Err("admin token must contain at least 32 visible ASCII characters");
            }
            Ok(Some(Sha256::digest(value).into()))
        }

        if let Some(key) = token("CHATD_ADMIN_TOKEN")? {
            return Ok(Self {
                read: key,
                write: Some(key),
            });
        }
        let read = token("CHATD_ADMIN_READ_TOKEN")?;
        let write = token("CHATD_ADMIN_WRITE_TOKEN")?;
        if let (Some(read), Some(write)) = (read, write)
            && bool::from(write.ct_eq(&read))
        {
            return Err("admin read and write tokens must be distinct");
        }
        let read = read.or(write).ok_or("CHATD_ADMIN_TOKEN is required")?;
        Ok(Self { read, write })
    }
}

#[derive(Clone)]
pub struct AdminState {
    gateway: crate::gateway::Gateway,
    adapter_address: std::net::SocketAddr,
    workspace: Option<Arc<crate::workspace::Workspace>>,
    chat_tickets: Arc<chat::Tickets>,
    inbox: Inbox,
    platforms: PlatformSessions,
    config_path: PathBuf,
    active: watch::Receiver<(Config, String)>,
    patch_lock: Arc<tokio::sync::Mutex<()>>,
    streams: Arc<tokio::sync::Semaphore>,
    log_path: PathBuf,
    // Keep costly dashboard reads from occupying the entire SQLx pool.
    report_reads: Arc<tokio::sync::Semaphore>,
    logs_read: Arc<tokio::sync::Semaphore>,
    model_probe: Arc<tokio::sync::Semaphore>,
    models: Arc<ModelCredentials>,
    google_login: Arc<google_login::GoogleLogin>,
}

pub fn router(
    gateway: crate::gateway::Gateway,
    adapter_address: std::net::SocketAddr,
    workspace: Option<Arc<crate::workspace::Workspace>>,
    config_path: PathBuf,
    log_path: PathBuf,
    models: Arc<ModelCredentials>,
    active: watch::Receiver<(Config, String)>,
) -> Result<Router, &'static str> {
    let credentials = Credentials::load()?;
    let state = AdminState {
        inbox: gateway.inbox.clone(),
        platforms: gateway.platforms.clone(),
        gateway,
        adapter_address,
        workspace,
        chat_tickets: Default::default(),
        config_path,
        log_path,
        models,
        google_login: Default::default(),
        report_reads: Arc::new(tokio::sync::Semaphore::new(2)),
        logs_read: Arc::new(tokio::sync::Semaphore::new(2)),
        model_probe: Arc::new(tokio::sync::Semaphore::new(1)),
        active,
        patch_lock: Default::default(),
        streams: Arc::new(tokio::sync::Semaphore::new(16)),
    };
    Ok(Router::new()
        .route("/admin/v1/chat/ticket", post(chat::ticket))
        .route("/admin/v1/chat/history", get(chat::history))
        .route("/admin/v1/chat/files/{id}", get(chat::file))
        .route(
            "/admin/v1/behavior",
            get(life::behavior)
                .post(life::manage)
                .patch(life::preference),
        )
        .route(
            "/admin/v1/services/{kind}",
            get(services::status).put(services::save),
        )
        .route("/admin/v1/library", get(library::browse).put(library::edit))
        .route("/admin/v1/status", get(status))
        .route("/admin/v1/activity", get(observability::activity))
        .route("/admin/v1/logs", get(observability::logs))
        .route("/admin/v1/models/google-acp", get(observability::models))
        .route(
            "/admin/v1/models/google-acp/thinking-levels",
            get(observability::thinking_levels),
        )
        .route(
            "/admin/v1/models/google-acp/credentials",
            get(model_auth::status).put(model_auth::update),
        )
        .route(
            "/admin/v1/images/credentials",
            get(model_auth::image_status)
                .put(model_auth::image_update)
                .delete(model_auth::image_remove),
        )
        .route(
            "/admin/v1/models/google-acp/login",
            post(google_login::start).delete(google_login::cancel),
        )
        .route(
            "/admin/v1/models/google-acp/login/complete",
            post(google_login::complete),
        )
        .route("/admin/v1/adapters", get(adapters))
        .route(
            "/admin/v1/adapters/{id}/config",
            get(adapter_config::read).patch(adapter_config::write),
        )
        .route(
            "/admin/v1/life",
            get(life::get).put(life::save).patch(life::change),
        )
        .route("/admin/v1/clients", get(clients::list).post(clients::issue))
        .route("/admin/v1/clients/{id}/rotate", post(clients::rotate))
        .route(
            "/admin/v1/clients/{id}",
            axum::routing::delete(clients::revoke),
        )
        .route(
            "/admin/v1/conversations/block",
            axum::routing::put(set_conversation_block),
        )
        .route("/admin/v1/budget", get(budget))
        .route("/admin/v1/turns", get(turns))
        .route("/admin/v1/turns/{id}", get(turn))
        .route("/admin/v1/actions/{id}", get(action))
        .route("/admin/v1/events/{id}", get(event))
        .route("/admin/v1/events", get(events::observe))
        .route(
            "/admin/v1/config",
            get(configuration::view).merge(patch(configuration::update)),
        )
        .route("/admin/v1/config/schema", get(configuration::schema))
        .route("/admin/v1/memories", get(memories))
        .route(
            "/admin/v1/memory/guidance",
            get(guidance).put(update_guidance),
        )
        .route("/admin/v1/memory/labels", get(labels).put(update_label))
        .route("/admin/v1/memory/labels/merge", post(merge_labels))
        .route("/admin/v1/memories/{id}/forget", post(forget))
        .route("/admin/v1/identities/link", post(link_identity))
        .route("/admin/v1/identities/unlink", post(unlink_identity))
        .route("/admin/v1/jobs", get(jobs))
        .route("/admin/v1/jobs/{id}/retry", post(retry))
        .merge(expression::router())
        .merge(memory_library::router())
        .layer(DefaultBodyLimit::max(64 * 1024))
        .layer(middleware::from_fn_with_state(credentials, authorize))
        .route("/admin/chat/socket", get(chat::connect))
        .merge(ui::router())
        .with_state(state))
}

#[derive(Clone, Copy)]
struct AdminAccess {
    can_write: bool,
}

async fn authorize(State(keys): State<Credentials>, mut request: Request, next: Next) -> Response {
    let key = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|header| header.to_str().ok())
        .and_then(|header| header.strip_prefix("Bearer "))
        .map(|token| <[u8; 32]>::from(Sha256::digest(token)));
    let Some(key) = key else {
        return ApiError::new(StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    };
    let write = keys
        .write
        .is_some_and(|candidate| bool::from(candidate.ct_eq(&key)));
    if !write && !bool::from(keys.read.ct_eq(&key)) {
        return ApiError::new(StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        if !write {
            return ApiError::new(StatusCode::FORBIDDEN, "read_only").into_response();
        }
        if request.headers().contains_key(header::ORIGIN) && !same_origin(request.headers()) {
            return ApiError::new(StatusCode::FORBIDDEN, "origin_rejected").into_response();
        }
    }
    request
        .extensions_mut()
        .insert(AdminAccess { can_write: write });
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
}

fn same_origin(headers: &axum::http::HeaderMap) -> bool {
    if headers.get_all(header::ORIGIN).iter().count() != 1
        || headers.get_all(header::HOST).iter().count() != 1
    {
        return false;
    }
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<axum::http::Uri>().ok());
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    origin.zip(host).is_some_and(|(origin, host)| {
        matches!(origin.scheme_str(), Some("http" | "https"))
            && !host.contains('@')
            && origin.path() == "/"
            && origin.query().is_none()
            && origin
                .authority()
                .is_some_and(|authority| authority.as_str().eq_ignore_ascii_case(host))
    })
}

#[test]
fn reverse_proxy_origin_still_requires_same_authority() {
    let mut h = axum::http::HeaderMap::new();
    h.insert(header::HOST, "Kira.example.org:8443".parse().unwrap());
    for (origin, valid) in [
        ("https://kira.example.org:8443", true),
        ("https://kira.example.org", false),
        ("https://other.example.org:8443", false),
        ("https://kira.example.org:8443/path", false),
        ("null", false),
    ] {
        h.insert(header::ORIGIN, origin.parse().unwrap());
        assert_eq!(same_origin(&h), valid);
    }
}

#[derive(Debug)]
struct ApiError(StatusCode, &'static str, Option<&'static str>);
impl ApiError {
    fn new(status: StatusCode, code: &'static str) -> Self {
        Self(status, code, None)
    }
    fn with_field(mut self, field: &'static str) -> Self {
        self.2 = Some(field);
        self
    }

    fn internal<T>(_: T) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
    }
    fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found")
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut error = json!({"code":self.1,"request_id":uuid::Uuid::new_v4()});
        if let Some(field) = self.2 {
            error["field"] = json!(field);
        }
        (self.0, Json(json!({"error":error}))).into_response()
    }
}

type ApiResponse = Result<Json<Value>, ApiError>;

async fn status(State(state): State<AdminState>) -> ApiResponse {
    let now = time::OffsetDateTime::now_utc();
    let mut metrics = state
        .inbox
        .admin_status(&now.date().to_string())
        .await
        .map_err(ApiError::internal)?;
    let active = state.active.borrow();
    metrics["oldest_pending_age_ms"] = json!(
        metrics["oldest_pending_received_ms"]
            .as_i64()
            .map(|at| now_ms().saturating_sub(at).max(0))
    );
    metrics["version"] = json!(env!("CARGO_PKG_VERSION"));
    metrics["config_revision"] = json!(&active.1);
    metrics["timezone"] = json!(&active.0.social_contact.timezone);
    add_budget_limits(&mut metrics["budget"], &active.0, now);
    Ok(Json(metrics))
}

async fn budget(State(state): State<AdminState>) -> ApiResponse {
    let now = time::OffsetDateTime::now_utc();
    let mut result = state
        .inbox
        .admin_budget(&now.date().to_string())
        .await
        .map_err(ApiError::internal)?;
    add_budget_limits(&mut result, &state.active.borrow().0, now);
    Ok(Json(result))
}

fn add_budget_limits(result: &mut Value, config: &Config, now: time::OffsetDateTime) {
    result["limit"] = json!(config.budget.total_cloud_calls_per_day);
    result["memory_limit"] = json!(config.memory.semantic_calls_per_day);
    result["observation_limit"] = json!(config.attention.group_observation_calls_per_day);
    result["proactive_limit"] = json!(config.budget.proactive_cloud_calls_per_day);
    result["reset_at_ms"] = json!(
        now.date()
            .next_day()
            .unwrap()
            .midnight()
            .assume_utc()
            .unix_timestamp()
            * 1000
    );
}

async fn set_conversation_block(
    State(state): State<AdminState>,
    Json(change): Json<ConversationBlock>,
) -> ApiResponse {
    if !state
        .inbox
        .set_conversation_blocked(&change.scope, change.blocked)
        .await
        .map_err(ApiError::internal)?
    {
        return Err(ApiError::not_found());
    }
    Ok(Json(json!({"blocked":change.blocked})))
}

#[derive(Deserialize)]
struct ConversationBlock {
    scope: chat_core::catalog::Scope,
    blocked: bool,
}

async fn adapters(
    State(state): State<AdminState>,
    Extension(access): Extension<AdminAccess>,
) -> Json<Value> {
    Json(
        json!({"items":state.platforms.admin_adapters(access.can_write).await, "next_cursor":null}),
    )
}

#[derive(Deserialize)]
struct Page {
    cursor: Option<i64>,
    limit: Option<u32>,
}
impl Page {
    fn limit(&self) -> u32 {
        self.limit.unwrap_or(25).clamp(1, 99)
    }
}

#[derive(Deserialize)]
struct TurnPage {
    cursor: Option<i64>,
    limit: Option<u32>,
    platform: Option<String>,
    conversation: Option<String>,
    client_id: Option<String>,
    account: Option<String>,
    room: Option<String>,
    since: Option<i64>,
    until: Option<i64>,
}

async fn turns(State(state): State<AdminState>, Query(query): Query<TurnPage>) -> ApiResponse {
    let platform = query
        .platform
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let conversation = query
        .conversation
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let scope = [
        query.client_id.as_deref(),
        query.account.as_deref(),
        query.room.as_deref(),
    ];
    if [platform, conversation]
        .into_iter()
        .chain(scope)
        .flatten()
        .any(|value| value.len() > 256)
    {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid_filter"));
    }
    Ok(Json(
        state
            .inbox
            .admin_find_turns(
                query.cursor,
                Page {
                    cursor: query.cursor,
                    limit: query.limit,
                }
                .limit(),
                platform,
                conversation,
                scope,
                [query.since, query.until],
            )
            .await
            .map_err(ApiError::internal)?,
    ))
}

async fn turn(State(state): State<AdminState>, Path(id): Path<i64>) -> ApiResponse {
    state
        .inbox
        .admin_turn(id)
        .await
        .map_err(ApiError::internal)?
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

async fn action(State(state): State<AdminState>, Path(id): Path<i64>) -> ApiResponse {
    state
        .inbox
        .admin_action(id)
        .await
        .map_err(ApiError::internal)?
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

async fn event(State(state): State<AdminState>, Path(id): Path<i64>) -> ApiResponse {
    state
        .inbox
        .admin_event(id)
        .await
        .map_err(ApiError::internal)?
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

async fn memories(State(state): State<AdminState>, Query(page): Query<Page>) -> ApiResponse {
    let limit = page.limit() as usize;
    let rows = state
        .inbox
        .list_memories((limit + 1) as u32, page.cursor)
        .await
        .map_err(ApiError::internal)?;
    let next = (rows.len() > limit).then(|| rows[limit - 1].fact_id);
    let items: Vec<_> = rows.into_iter().take(limit).map(|row| json!({
        "id":row.fact_id,"audience":row.audience,"source_seq":row.source_seq,"revision":row.revision,
        "valid_from_ms":row.valid_from_ms,"valid_until_ms":row.valid_until_ms,"ended_ms":row.ended_ms
    })).collect();
    Ok(Json(json!({"items":items,"next_cursor":next})))
}

async fn jobs(State(state): State<AdminState>, Query(page): Query<Page>) -> ApiResponse {
    let limit = page.limit() as usize;
    let rows = state
        .inbox
        .list_memory_jobs((limit + 1) as u32, page.cursor)
        .await
        .map_err(ApiError::internal)?;
    let next = (rows.len() > limit).then(|| rows[limit - 1].job_id);
    Ok(Json(
        json!({"items":rows.into_iter().take(limit).collect::<Vec<_>>(),"next_cursor":next}),
    ))
}

async fn record_mutation(inbox: &Inbox, kind: &str, id: Option<i64>, changed: bool) {
    if let Err(error) = inbox.admin_record_mutation(kind, id, changed).await {
        tracing::warn!(event = "admin.audit_store_failed", kind, %error);
    }
}

fn now_ms() -> i64 {
    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64
}

async fn forget(State(state): State<AdminState>, Path(id): Path<i64>) -> ApiResponse {
    let changed = state
        .inbox
        .forget_memory(id, now_ms())
        .await
        .map_err(ApiError::internal)?;
    record_mutation(&state.inbox, "forget_memory", Some(id), changed).await;
    tracing::info!(event = "admin.memory.forget", id, changed);
    Ok(Json(json!({"changed":changed})))
}

async fn retry(State(state): State<AdminState>, Path(id): Path<i64>) -> ApiResponse {
    let changed = state
        .inbox
        .retry_memory_job(id, now_ms())
        .await
        .map_err(ApiError::internal)?;
    record_mutation(&state.inbox, "retry_job", Some(id), changed).await;
    tracing::info!(event = "admin.job.retry", id, changed);
    Ok(Json(json!({"changed":changed})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkIdentity {
    person_id: String,
    identity: MemoryIdentity,
}

async fn link_identity(
    State(state): State<AdminState>,
    Json(link): Json<LinkIdentity>,
) -> ApiResponse {
    let changed = state
        .inbox
        .link_memory_identity(&link.person_id, &link.identity)
        .await
        .map_err(ApiError::internal)?;
    record_mutation(&state.inbox, "link_identity", None, changed).await;
    tracing::info!(event = "admin.identity.link", changed);
    Ok(Json(json!({"changed":changed})))
}

async fn unlink_identity(
    State(state): State<AdminState>,
    Json(identity): Json<MemoryIdentity>,
) -> ApiResponse {
    let changed = state
        .inbox
        .unlink_memory_identity(&identity)
        .await
        .map_err(ApiError::internal)?;
    record_mutation(&state.inbox, "unlink_identity", None, changed).await;
    tracing::info!(event = "admin.identity.unlink", changed);
    Ok(Json(json!({"changed":changed})))
}

#[derive(Deserialize)]
struct GuidanceQuery {
    client_id: String,
    account: String,
    conversation: String,
    actor: String,
}

async fn guidance(
    State(state): State<AdminState>,
    Query(query): Query<GuidanceQuery>,
) -> ApiResponse {
    let identity = MemoryIdentity {
        scope: chat_core::catalog::Scope {
            client_id: query.client_id,
            account: query.account,
            conversation: query.conversation,
        },
        actor: query.actor,
    };
    let revisions = state
        .inbox
        .guidance_history(&identity)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({"revisions":revisions})))
}

async fn update_guidance(
    State(state): State<AdminState>,
    Json(update): Json<GuidanceUpdate>,
) -> ApiResponse {
    let revision = state
        .inbox
        .update_guidance(&update, now_ms())
        .await
        .map_err(|error| match error {
            GuidanceError::Invalid => ApiError::new(StatusCode::BAD_REQUEST, "invalid_guidance"),
            GuidanceError::Conflict => ApiError::new(StatusCode::CONFLICT, "revision_conflict"),
            GuidanceError::UnknownIdentity => ApiError::not_found(),
            GuidanceError::Storage(error) => ApiError::internal(error),
        })?;
    record_mutation(&state.inbox, "dialogue_guidance", Some(revision.id), true).await;
    Ok(Json(json!(revision)))
}

async fn labels(State(state): State<AdminState>) -> ApiResponse {
    let labels = state
        .inbox
        .memory_labels()
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({"labels":labels})))
}

async fn update_label(
    State(state): State<AdminState>,
    Json(label): Json<MemoryLabel>,
) -> ApiResponse {
    if !state
        .inbox
        .set_memory_label(&label)
        .await
        .map_err(ApiError::internal)?
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_label_or_alias_conflict",
        ));
    }
    record_mutation(&state.inbox, "memory_label", None, true).await;
    Ok(Json(json!({"changed":true})))
}

async fn merge_labels(
    State(state): State<AdminState>,
    Json(merge): Json<LabelMerge>,
) -> ApiResponse {
    if !state
        .inbox
        .merge_memory_labels(&merge)
        .await
        .map_err(ApiError::internal)?
    {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid_merge"));
    }
    record_mutation(&state.inbox, "memory_label_merge", None, true).await;
    Ok(Json(json!({"changed":true})))
}
