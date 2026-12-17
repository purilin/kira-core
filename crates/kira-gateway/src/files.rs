use axum::{
    body::{Body, Bytes},
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::time::Instant;
use uuid::Uuid;

use super::Gateway;

#[derive(Clone, Default)]
pub(super) struct Downloads(Arc<Mutex<HashMap<Uuid, Snapshot>>>);

struct Snapshot {
    client: String,
    session: Uuid,
    expires: Instant,
    bytes: Bytes,
}

pub(super) struct Ticket(Uuid, Downloads);

impl Drop for Ticket {
    fn drop(&mut self) {
        self.1
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

impl Ticket {
    pub(super) fn path(&self) -> String {
        format!("/v1/files/{}", self.0)
    }
}

impl Downloads {
    pub(super) fn issue(
        &self,
        client: String,
        session: Uuid,
        expires: Instant,
        bytes: Bytes,
    ) -> Ticket {
        let id = Uuid::new_v4();
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
            id,
            Snapshot {
                client,
                session,
                expires,
                bytes,
            },
        );
        Ticket(id, self.clone())
    }
}

pub(super) async fn download(
    State(gateway): State<Gateway>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    let Some(token) = super::bearer(&headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Ok(Some(client)) = gateway.inbox.authenticate(&crate::digest(token)).await else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    serve(&gateway, id, &client).await
}

pub(super) async fn serve(gateway: &Gateway, id: Uuid, client: &str) -> Response {
    let value = gateway
        .downloads
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
        .filter(|snapshot| snapshot.client == client && snapshot.expires > Instant::now())
        .map(|snapshot| (snapshot.session, snapshot.bytes.clone()));
    let Some((session, bytes)) = value else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if gateway.platforms.current(client, session).await.is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::CONTENT_LENGTH, bytes.len())
        .body(Body::from(bytes))
        .expect("valid download headers")
}
