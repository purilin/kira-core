//! Bounded, resumable management notifications backed by the in-memory event bus.
use super::{AdminState, ApiError};
use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::VecDeque, convert::Infallible};
use tokio::sync::broadcast::error::RecvError;

#[derive(Deserialize)]
pub(super) struct Cursor {
    after: Option<i64>,
}

pub(super) async fn observe(
    State(state): State<AdminState>,
    headers: HeaderMap,
    Query(cursor): Query<Cursor>,
) -> Result<Response, ApiError> {
    let last = headers
        .get("last-event-id")
        .map(|value| {
            value
                .to_str()
                .ok()
                .and_then(|value| value.parse().ok())
                .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "invalid_cursor"))
        })
        .transpose()?;
    let after = cursor.after.or(last).unwrap_or(0);
    if after < 0 {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid_cursor"));
    }
    let permit = state
        .streams
        .try_acquire_owned()
        .map_err(|_| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "too_many_streams"))?;
    let rx = state.inbox.subscribe_admin_events();
    let stream = futures_util::stream::unfold(
        (state.inbox, rx, after, VecDeque::<Value>::new(), permit),
        |(inbox, mut rx, mut after, mut queued, permit)| async move {
            loop {
                if let Some(item) = queued.pop_front() {
                    after = item["id"].as_i64().unwrap_or(after);
                    let kind = item["type"].as_str().unwrap_or("change");
                    let event = Event::default()
                        .id(after.to_string())
                        .event(kind)
                        .data(item.to_string());
                    return Some((
                        Ok::<_, Infallible>(event),
                        (inbox, rx, after, queued, permit),
                    ));
                }
                match inbox.admin_changes(after).await {
                    Ok((Some(latest), _)) => {
                        let event = Event::default().id(latest.to_string()).event("reset").data(
                            json!({"id":latest,"type":"reset","reason":"cursor_expired"})
                                .to_string(),
                        );
                        return Some((Ok(event), (inbox, rx, latest, queued, permit)));
                    }
                    Ok((None, changes)) if !changes.is_empty() => queued.extend(changes),
                    Ok(_) => match rx.recv().await {
                        Ok(_) | Err(RecvError::Lagged(_)) => continue,
                        Err(RecvError::Closed) => return None,
                    },
                    Err(_) => return None,
                }
            }
        },
    );
    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response())
}
