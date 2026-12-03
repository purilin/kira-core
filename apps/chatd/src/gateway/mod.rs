mod files;

use crate::{
    digest,
    platforms::{
        Dispatch, FILE_UPLOAD, PlatformSessions, Session,
        media::{MAX_CHUNK_BYTES, MediaDispatch, Upload},
    },
};
use axum::{
    Router,
    extract::{
        State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use chat_core::{
    catalog::{Scope, ToolSpec, matches_schema},
    event::{Delivery, Event},
    inbox::Inbox,
    media::{ImageStatus, MAX_IMAGE_BYTES, MAX_IMAGES_PER_TURN},
    plugin::PluginRegistry,
    turn::ActionStatus,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

#[derive(Clone)]
struct Gateway {
    inbox: Inbox,
    platforms: PlatformSessions,
    plugins: Arc<PluginRegistry>,
    downloads: files::Downloads,
}

pub(crate) fn router(
    inbox: Inbox,
    platforms: PlatformSessions,
    plugins: Arc<PluginRegistry>,
) -> Router {
    Router::new()
        .route("/v1/connect", get(connect))
        .route("/v1/files/{id}", get(files::download))
        .with_state(Gateway {
            inbox,
            platforms,
            plugins,
            downloads: files::Downloads::default(),
        })
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Frame {
    Hello {
        version: u32,
        accounts: HashSet<String>,
        #[serde(default)]
        tools: HashSet<String>,
        #[serde(default)]
        capabilities: Vec<ToolSpec>,
        #[serde(default)]
        media: MediaCapabilities,
    },
    Event(Event),
    Result {
        action_id: i64,
        ok: bool,
        #[serde(default)]
        data: Option<Value>,
        #[serde(default)]
        error: Option<Value>,
    },
    #[serde(rename = "media.begin")]
    MediaBegin {
        request_id: Uuid,
        #[serde(default)]
        mime: Value,
        #[serde(default)]
        size_bytes: Value,
    },
    #[serde(rename = "media.end")]
    MediaEnd {
        request_id: Uuid,
    },
    #[serde(rename = "media.error")]
    MediaError {
        request_id: Uuid,
        #[serde(default)]
        code: Value,
    },
}

#[derive(Default, Deserialize)]
struct MediaCapabilities {
    #[serde(default)]
    fetch: bool,
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("authorization")?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

async fn connect(
    State(gateway): State<Gateway>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let Some(token) = bearer(&headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let digest = digest(token);
    match gateway.inbox.authenticate(&digest).await {
        Ok(Some(client)) => upgrade
            .max_message_size(1024 * 1024)
            .on_upgrade(move |socket| connection(socket, gateway, client, digest)),
        Ok(None) => StatusCode::UNAUTHORIZED.into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

async fn send(socket: &mut WebSocket, payload: Value) -> bool {
    socket
        .send(Message::Text(payload.to_string().into()))
        .await
        .is_ok()
}

struct PendingResult {
    sender: oneshot::Sender<ActionStatus>,
    schema: Option<Value>,
    _ticket: Option<files::Ticket>,
}

async fn connection(mut socket: WebSocket, gateway: Gateway, client: String, digest: String) {
    let hello = tokio::time::timeout(Duration::from_secs(10), socket.recv()).await;
    let Ok(Some(Ok(Message::Text(text)))) = hello else {
        return;
    };
    let Ok(Frame::Hello {
        version: 1,
        accounts,
        tools,
        capabilities,
        media,
    }) = serde_json::from_str(&text)
    else {
        send(&mut socket, json!({"type":"error","code":"invalid_hello"})).await;
        return;
    };
    let mut available = HashMap::new();
    if capabilities.len() > 64
        || capabilities.iter().any(|spec| {
            !spec.is_valid()
                || matches!(spec.id.as_str(), "message.send" | FILE_UPLOAD)
                || available.insert(spec.id.clone(), spec.clone()).is_some()
        })
    {
        send(
            &mut socket,
            json!({"type":"error","code":"invalid_capabilities"}),
        )
        .await;
        return;
    }
    let Ok(Some(label)) = gateway.inbox.client_label(&client).await else {
        return;
    };
    let session = Uuid::new_v4();
    let (sender, mut replaced) = oneshot::channel();
    let (actions, mut pending_actions) = mpsc::channel::<Dispatch>(8);
    let (media_requests, mut pending_media) = mpsc::channel::<MediaDispatch>(MAX_IMAGES_PER_TURN);
    let mut uploads = HashMap::<Uuid, Upload>::new();
    let mut results = HashMap::<i64, PendingResult>::new();
    gateway
        .platforms
        .register(
            client.clone(),
            Session {
                message_send: tools.contains("message.send"),
                id: session,
                replaced: sender,
                actions,
                media: media.fetch.then_some(media_requests),
                file_upload: tools.contains(FILE_UPLOAD),
                label,
                accounts: accounts.clone(),
                capabilities: available.clone(),
            },
        )
        .await;
    let mut ack = json!({"type":"hello_ack","version":1,"client_id":client});
    if media.fetch {
        ack["media"] = json!({
            "version": 1,
            "max_chunk_bytes": MAX_CHUNK_BYTES,
            "max_image_bytes": MAX_IMAGE_BYTES
        });
    }
    if send(&mut socket, ack).await {
        tracing::info!(event = "adapter.connected", client_id = %client, media_fetch = media.fetch);
        let mut timer = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(15),
            Duration::from_secs(15),
        );
        loop {
            results.retain(|_, result| !result.sender.is_closed());
            uploads.retain(|_, upload| !upload.completion.is_closed());
            let next_deadline = uploads.values().map(|upload| upload.deadline).min();
            tokio::select! {
                biased;
                _ = &mut replaced => break,
                _ = tokio::time::sleep_until(next_deadline.unwrap_or_else(tokio::time::Instant::now)), if next_deadline.is_some() => {
                    let now = tokio::time::Instant::now();
                    while let Some(id) = uploads.iter()
                        .find_map(|(id, upload)| (upload.deadline <= now).then_some(*id))
                    {
                        fail_upload(&mut uploads, id, ImageStatus::Timeout);
                    }
                }
                _ = timer.tick() => {
                    if !matches!(gateway.inbox.authenticate(&digest).await, Ok(Some(_)))
                        || socket.send(Message::Ping(Default::default())).await.is_err() {
                        break;
                    }
                }
                outbound = pending_actions.recv() => {
                    let Some(Dispatch { action, completion, upload, deadline }) = outbound else { break };
                    if completion.is_closed() { continue; }
                    if !accounts.contains(&action.account)
                        || !matches!(gateway.inbox.authenticate(&digest).await, Ok(Some(_)))
                        || gateway.platforms.current(&client, session).await.is_none() {
                        let _ = completion.send(ActionStatus::Rejected);
                        continue;
                    }
                    let mut ticket = None;
                    let (tool, arguments, result_schema) = if let Some(upload) = upload {
                        if !tools.contains(FILE_UPLOAD) || action.origin.as_ref() != Some(&action.target()) {
                            let _ = completion.send(ActionStatus::Rejected);
                            continue;
                        }
                        let length = upload.bytes.len();
                        let issued = gateway.downloads.issue(client.clone(), session, deadline, upload.bytes);
                        let arguments = json!({"filename":upload.name,"size_bytes":length,"download_path":issued.path()});
                        ticket = Some(issued);
                        (FILE_UPLOAD, arguments, None)
                    } else if let Some(tool) = action.tool.as_deref() {
                        let Some((spec, origin, arguments)) = available.get(tool)
                            .zip(action.origin.as_ref()).zip(action.arguments)
                            .map(|((spec, origin), args)| (spec, origin, args)) else {
                            let _ = completion.send(ActionStatus::Rejected);
                            continue;
                        };
                        let target = Scope { client_id: action.client_id, account: action.account.clone(), conversation: action.conversation.clone() };
                        if Some(spec.effect) != action.effect || !matches_schema(&arguments, &spec.input_schema)
                            || !matches!(gateway.inbox.tool_allowed(origin, &target, tool).await, Ok(true)) {
                            let _ = completion.send(ActionStatus::Rejected);
                            continue;
                        }
                        (tool, arguments, Some(spec.output_schema.clone()))
                    } else {
                        if !tools.contains("message.send")
                            || !matches!(gateway.inbox.message_superseded(action.action_id).await, Ok(false)) {
                            let _ = completion.send(ActionStatus::Rejected);
                            continue;
                        }
                        ("message.send", json!({"text":action.text}), None)
                    };
                    let id = action.action_id;
                    if completion.is_closed() { continue; }
                    if !send(&mut socket, json!({"type":"action", "tool":tool, "action_id":id,
                       "account":action.account, "conversation":action.conversation, "arguments":arguments})).await {
                        break;
                    }
                    tracing::info!(event = "action.dispatched", action_id = id, tool);
                    results.insert(id, PendingResult { sender: completion, schema: result_schema, _ticket: ticket });
                }
                outbound = pending_media.recv(), if media.fetch => {
                    let Some(dispatch) = outbound else { break };
                    if dispatch.completion.is_closed() || dispatch.deadline <= tokio::time::Instant::now() {
                        continue;
                    }
                    if uploads.len() >= MAX_IMAGES_PER_TURN
                        || !accounts.contains(&dispatch.request.scope.account)
                        || !matches!(gateway.inbox.authenticate(&digest).await, Ok(Some(_)))
                        || gateway.platforms.current(&client, session).await.is_none()
                    {
                        let _ = dispatch.completion.send(Err(ImageStatus::Unavailable));
                        continue;
                    }
                    let request_id = Uuid::new_v4();
                    let frame = dispatch.frame(request_id);
                    match tokio::time::timeout_at(dispatch.deadline, send(&mut socket, frame)).await {
                        Ok(true) => {
                            tracing::info!(event = "media.requested", request_id = %request_id, client_id = %client);
                            uploads.insert(request_id, Upload::new(dispatch));
                        }
                        Ok(false) => break,
                        Err(_) => {
                            let _ = dispatch.completion.send(Err(ImageStatus::Timeout));
                            break;
                        }
                    }
                }
                frame = socket.recv() => match frame {
                    Some(Ok(Message::Text(text))) => {
                        match serde_json::from_str(&text) {
                            Ok(Frame::Result { action_id, ok, data, error }) => {
                                if let Some(PendingResult { sender: result, schema, _ticket }) = results.remove(&action_id) {
                                    drop(_ticket);
                                    if gateway.platforms.current(&client, session).await.is_none() {
                                        let _ = result.send(ActionStatus::Unknown);
                                        continue;
                                    }
                                    let _ = result.send(decode_result(ok, data, error, schema.as_ref()));
                                }
                            }
                            Ok(Frame::Event(event)) => {
                                let response = handle_event(&gateway, &client, &digest, session, &accounts, &event).await;
                                if !send(&mut socket, response).await { break; }
                            }
                            Ok(Frame::MediaBegin { request_id, mime, size_bytes }) if media.fetch => {
                                if let Some(upload) = uploads.get_mut(&request_id) {
                                    let result = match (mime.as_str(), size_bytes.as_u64()) {
                                        (Some(mime), Some(size)) => upload.begin(mime, size),
                                        _ => Err(ImageStatus::Invalid),
                                    };
                                    if let Err(reason) = result {
                                        fail_upload(&mut uploads, request_id, reason);
                                    }
                                }
                            }
                            Ok(Frame::MediaEnd { request_id }) if media.fetch => {
                                if let Some(upload) = uploads.remove(&request_id) {
                                    let active = gateway.platforms.current(&client, session).await;
                                    if active.is_some() && matches!(
                                        gateway.inbox.authenticate(&digest).await,
                                        Ok(Some(_))
                                    ) {
                                        upload.end();
                                    } else {
                                        upload.fail(ImageStatus::Unavailable);
                                    }
                                }
                            }
                            Ok(Frame::MediaError { request_id, code }) if media.fetch => {
                                let reason = match code.as_str().unwrap_or("invalid") {
                                    "expired" => ImageStatus::Expired,
                                    "too_large" => ImageStatus::TooLarge,
                                    "invalid" => ImageStatus::Invalid,
                                    "unsupported" => ImageStatus::Unsupported,
                                    "timeout" => ImageStatus::Timeout,
                                    _ => ImageStatus::Unavailable,
                                };
                                fail_upload(&mut uploads, request_id, reason);
                            }
                            _ => if !send(&mut socket, json!({"type":"error","code":"invalid_event"})).await { break; },
                        }
                    }
                    Some(Ok(Message::Binary(bytes))) if media.fetch => {
                        receive_media_chunk(&mut uploads, &bytes);
                    }
                    None | Some(Ok(Message::Close(_))) | Some(Err(_)) => break,
                    _ => {}
                },
            }
        }
    }
    gateway.platforms.remove_if_current(&client, session).await;
}

fn fail_upload(uploads: &mut HashMap<Uuid, Upload>, request_id: Uuid, reason: ImageStatus) {
    if let Some(upload) = uploads.remove(&request_id) {
        upload.fail(reason);
    }
}

fn receive_media_chunk(uploads: &mut HashMap<Uuid, Upload>, frame: &[u8]) {
    let Some((id, payload)) = frame.split_first_chunk::<16>() else {
        return;
    };
    let request_id = Uuid::from_bytes(*id);
    let Some(upload) = uploads.get_mut(&request_id) else {
        return;
    };
    let result = match payload.split_first_chunk::<4>() {
        Some((number, bytes)) => upload.push(u32::from_be_bytes(*number), bytes),
        None => Err(ImageStatus::Invalid),
    };
    if let Err(reason) = result {
        fail_upload(uploads, request_id, reason);
    }
}

async fn handle_event(
    gateway: &Gateway,
    client: &str,
    digest: &str,
    session: Uuid,
    accounts: &HashSet<String>,
    event: &Event,
) -> Value {
    let Some(_active_session) = gateway.platforms.current(client, session).await else {
        return json!({"type":"error","code":"forbidden"});
    };
    if !matches!(gateway.inbox.authenticate(digest).await, Ok(Some(_)))
        || !accounts.contains(&event.account)
    {
        return json!({"type":"error","code":"forbidden"});
    }
    if event.account.is_empty()
        || event.conversation.is_empty()
        || event.external_event_id.is_empty()
        || event.kind.is_empty()
        || event.actor.is_empty()
    {
        return json!({"type":"error","code":"invalid_event"});
    }
    let mut adjusted;
    let event = if let Some(hint) = gateway.plugins.attention_hint(event) {
        adjusted = event.clone();
        adjusted.hint = hint;
        adjusted
            .conversation_options
            .delivery
            .get_or_insert(Delivery::Conversational);
        &adjusted
    } else {
        event
    };
    match gateway.inbox.publish(client, event).await {
        Ok(receipt) => {
            json!({"type":"receipt","seq":receipt.seq,"external_event_id":event.external_event_id})
        }
        Err(_) => json!({"type":"error","code":"storage_unavailable"}),
    }
}

fn decode_result(
    ok: bool,
    data: Option<Value>,
    error: Option<Value>,
    schema: Option<&Value>,
) -> ActionStatus {
    if !ok {
        return match error.filter(|error| error.to_string().len() <= ActionStatus::MAX_RESULT_BYTES)
        {
            Some(error) if schema.is_some() => ActionStatus::RejectedWith(error),
            _ => ActionStatus::Rejected,
        };
    }
    if let Some(schema) = schema {
        return ActionStatus::checked_output(data.unwrap_or(Value::Null), schema);
    }
    ActionStatus::Succeeded
}
