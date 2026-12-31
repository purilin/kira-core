pub use chat_core::digest;
mod auth_cache;
pub mod clients;
pub mod commands;
pub mod platforms;
pub mod plugins;
use crate::commands::{CommandContext, CommandHandler};
use crate::platforms::authorization::Decision;
pub mod files;
pub mod replies;

use crate::platforms::{
    Dispatch, FILE_UPLOAD, PlatformSessions, Session, Transfer,
    media::{MAX_ATTACHMENT_BYTES, MAX_CHUNK_BYTES, MediaDispatch, Upload},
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
    catalog::{Scope, matches_schema},
    config::Config,
    event::{Delivery, Event, Hint},
    inbox::Inbox,
    media::{ImageStatus, MAX_IMAGE_BYTES},
    plugin::PluginRegistry,
    turn::ActionStatus,
};
use kira_protocol::{
    AUTHORIZATION_VERSION, ActionFrame, AuthorizationAck, Check, ClientFrame, CommandError,
    CommandResultFrame, CommandSpec, ErrorFrame, Hello, HelloAck, MAX_COMMAND_ARGS_BYTES,
    MAX_COMMANDS, MEDIA_VERSION, MediaAck, MessageSendCapabilities, PROTOCOL_VERSION, Role,
    ServerFrame, TOOL_MEDIA_FETCH, TOOL_MESSAGE_SEND, decode_media_chunk,
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{Mutex, mpsc, oneshot};
use uuid::Uuid;

#[derive(Clone)]
pub struct Gateway {
    pub inbox: Inbox,
    pub platforms: PlatformSessions,
    registrations: Arc<Mutex<()>>,
    plugins: Arc<PluginRegistry>,
    downloads: files::Downloads,
    auth_cache: Arc<auth_cache::AuthCache>,
    settings: tokio::sync::watch::Receiver<Config>,
    commands: Option<Arc<dyn CommandHandler>>,
}

// Reserved local identity, never usable as the SHA-256 digest of a bearer token.
pub const WEB_CLIENT: &str = "kira-web";
const WEB_DIGEST: &str = "internal:kira-web";

impl Gateway {
    pub fn new(
        inbox: Inbox,
        platforms: PlatformSessions,
        plugins: Arc<PluginRegistry>,
        settings: tokio::sync::watch::Receiver<Config>,
    ) -> Self {
        Self {
            inbox,
            platforms,
            registrations: Arc::default(),
            plugins,
            downloads: files::Downloads::default(),
            auth_cache: Arc::default(),
            settings,
            commands: None,
        }
    }
    pub fn with_commands(mut self, handler: Arc<dyn CommandHandler>) -> Self {
        self.commands = Some(handler);
        self
    }
    pub fn router(self) -> Router {
        Router::new()
            .route("/v1/connect", get(connect))
            .route("/v1/files/{id}", get(files::download))
            .with_state(self)
    }
    /// Serialize changes with final authentication, including delayed hello frames.
    pub async fn change_client_token(
        &self,
        id: Uuid,
        token: Option<&str>,
    ) -> Result<bool, ()> {
        let id = id.to_string();
        let hash = token.map(digest);
        let _guard = self.registrations.lock().await;
        let changed = self
            .inbox
            .change_client_token(&id, hash.as_deref())
            .await
            .map_err(|_| ())?;
        self.auth_cache.invalidate(&id);
        if changed {
            self.platforms.disconnect(&id).await;
        }
        Ok(changed)
    }

    pub async fn web_connect(self, upgrade: WebSocketUpgrade) -> Response {
        let _lock = self.registrations.lock().await;
        match self.inbox.authenticate(WEB_DIGEST).await {
            Ok(Some(id)) if id == WEB_CLIENT => {}
            Ok(None)
                if self
                    .inbox
                    .issue(WEB_CLIENT, crate::clients::WEB_LABEL, WEB_DIGEST)
                    .await
                    .is_ok() => {}
            _ => return StatusCode::CONFLICT.into_response(),
        }
        drop(_lock);
        upgrade
            .protocols(["kira.chat.v1"])
            .max_message_size(1024 * 1024)
            .on_upgrade(move |socket| {
                connection(socket, self, WEB_CLIENT.into(), WEB_DIGEST.into())
            })
    }
    /// Fast-path client authentication with short-TTL in-memory caching.
    pub(crate) async fn verify_client(&self, client: &str, digest: &str) -> bool {
        if self.auth_cache.is_fresh(client, digest) {
            return true;
        }
        if self.inbox.authenticates_client(client, digest).await {
            self.auth_cache.record_valid(client, digest);
            true
        } else {
            self.auth_cache.invalidate(client);
            false
        }
    }

    pub async fn web_file(&self, id: Uuid) -> Response {
        files::serve(self, id, WEB_CLIENT).await
    }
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

async fn send_frame(socket: &mut WebSocket, frame: &ServerFrame) -> bool {
    let Ok(text) = serde_json::to_string(frame) else {
        return false;
    };
    write_frame(socket, Message::Text(text.into())).await
}

async fn send(socket: &mut WebSocket, payload: Value) -> bool {
    write_frame(socket, Message::Text(payload.to_string().into())).await
}

async fn write_frame(socket: &mut WebSocket, frame: Message) -> bool {
    matches!(
        tokio::time::timeout(Duration::from_secs(5), socket.send(frame)).await,
        Ok(Ok(()))
    )
}

struct PendingResult {
    sender: oneshot::Sender<ActionStatus>,
    schema: Option<Value>,
    sent_message: Option<Value>,
    _ticket: Option<files::Ticket>,
}

async fn connection(mut socket: WebSocket, gateway: Gateway, client: String, digest: String) {
    let hello = tokio::time::timeout(Duration::from_secs(10), socket.recv()).await;
    let Ok(Some(Ok(Message::Text(text)))) = hello else {
        return;
    };
    let Ok(ClientFrame::Hello(Hello {
        version: PROTOCOL_VERSION,
        accounts,
        actor_scope,
        tools,
        capabilities,
        media,
        mut message_send,
        processing,
        turn_status,
        conversation_guidance,
        adapter_config,
        authorization,
    })) = serde_json::from_str(&text)
    else {
        send_frame(&mut socket, &ServerFrame::Error(ErrorFrame::new("invalid_hello"))).await;
        return;
    };
    if let Some(field) = conversation_guidance.oversized_field() {
        send_frame(
            &mut socket,
            &ServerFrame::Error(ErrorFrame::with_field("invalid_conversation_guidance", field)),
        )
        .await;
        return;
    }
    let valid_revision = |revision: &str| !revision.is_empty() && revision.len() <= 128;
    let roles = authorization.is_some();
    if client == WEB_CLIENT
        && (accounts.len() != 1
            || !accounts.contains("kira")
            || !authorization.as_ref().is_some_and(|a| a.routes.is_empty()))
    {
        send_frame(
            &mut socket,
            &ServerFrame::Error(ErrorFrame::new("invalid_web_session")),
        )
        .await;
        return;
    }
    let pinned = gateway.inbox.adapter_roles_required(&client).await;
    if !matches!(pinned, Ok(false)) && !roles
        || authorization.as_ref().is_some_and(|auth| {
            auth.routes.len() > 8
                || auth.conversation_results.len() > 64
                || auth.version != AUTHORIZATION_VERSION
                || !valid_revision(&auth.revision)
                || auth.standard.keys().any(|tool| {
                    !matches!(
                        tool.as_str(),
                        TOOL_MESSAGE_SEND | FILE_UPLOAD | TOOL_MEDIA_FETCH
                    )
                })
                || capabilities.iter().any(|spec| spec.min_role.is_none())
        })
    {
        send_frame(
            &mut socket,
            &ServerFrame::Error(ErrorFrame::new("invalid_authorization")),
        )
        .await;
        return;
    }
    let mut available = HashMap::new();
    if capabilities.len() > 64
        || capabilities.iter().any(|spec| {
            !spec.is_valid()
                || matches!(spec.id.as_str(), TOOL_MESSAGE_SEND | FILE_UPLOAD | kira_protocol::TOOL_MEDIA_FETCH)
                || available.insert(spec.id.clone(), spec.clone()).is_some()
        })
    {
        send_frame(
            &mut socket,
            &ServerFrame::Error(ErrorFrame::new("invalid_capabilities")),
        )
        .await;
        return;
    }
    let Ok(Some(label)) = gateway.inbox.client_label(&client).await else {
        return;
    };
    let (signal_tx, mut signal_rx) = mpsc::channel(16);
    let (authorization_tx, mut authorization_rx) = mpsc::channel(16);
    let mut checks = HashMap::<Uuid, oneshot::Sender<Decision>>::new();
    let session = Uuid::new_v4();
    let (config, mut config_rx) = crate::platforms::config::Link::negotiate(
        if client == WEB_CLIENT {
            &Value::Null
        } else {
            &adapter_config
        },
        session,
    );
    let config_ack = config.as_ref().map(|link| link.declaration_typed(None));
    let mut config_results = HashMap::<Uuid, oneshot::Sender<Value>>::new();
    let (sender, mut replaced) = oneshot::channel();
    let (actions, mut pending_actions) = mpsc::channel::<Dispatch>(8);
    const MAX_CONCURRENT_MEDIA_UPLOADS: usize = 8;
    let (media_requests, mut pending_media) = mpsc::channel::<MediaDispatch>(MAX_CONCURRENT_MEDIA_UPLOADS);
    let mut uploads = HashMap::<Uuid, Upload>::new();
    let mut results = HashMap::<i64, PendingResult>::new();
    // Apply the durable declaration in the same order as session replacement.
    let registration = gateway.registrations.lock().await;
    // A token can be rotated after the HTTP upgrade but before hello.
    if !gateway.inbox.authenticates_client(&client, &digest).await
        || (roles && gateway.inbox.require_adapter_roles(&client).await.is_err())
    {
        gateway.auth_cache.invalidate(&client);
        return;
    }
    gateway.auth_cache.record_valid(&client, &digest);
    if let Err(error) = gateway
        .inbox
        .set_actor_scope(&client, &accounts, actor_scope)
        .await
    {
        drop(registration);
        tracing::warn!(event = "adapter.actor_scope_failed", client_id = %client, %error);
        send_frame(
            &mut socket,
            &ServerFrame::Error(ErrorFrame::new("storage_unavailable")),
        )
        .await;
        return;
    }
    gateway
        .platforms
        .register(
            client.clone(),
            Session {
                actor_scope,
                turn_status: turn_status.then(|| signal_tx.clone()),
                processing: processing.then_some(signal_tx),
                message_send: tools.contains(kira_protocol::TOOL_MESSAGE_SEND),
                reply_media: chat_core::turn::ReplyCapabilities {
                    stickers: message_send.stickers,
                    voice: message_send.voice,
                    ..Default::default()
                },
                id: session,
                replaced: sender,
                actions,
                media,
                media_requests,
                file_upload: tools.contains(FILE_UPLOAD),
                label,
                config,
                conversation_guidance,
                accounts: accounts.clone(),
                capabilities: available.clone(),
                authorization: authorization.map(|auth| (auth, authorization_tx)),
            },
        )
        .await;
    drop(registration);
    if !tools.contains(TOOL_MESSAGE_SEND) {
        message_send = MessageSendCapabilities::default();
    }
    let command_specs: Vec<CommandSpec> = gateway
        .commands
        .as_ref()
        .map(|h| h.specs().into_iter().take(MAX_COMMANDS).collect())
        .unwrap_or_default();
    let ack = ServerFrame::HelloAck(HelloAck {
        version: PROTOCOL_VERSION,
        client_id: client.clone(),
        actor_scope,
        adapter_config: config_ack.clone(),
        turn_status,
        processing,
        message_send: message_send.any().then_some(message_send),
        media: media.enabled().then_some(MediaAck {
            version: MEDIA_VERSION,
            max_chunk_bytes: MAX_CHUNK_BYTES,
            max_image_bytes: media.fetch.then_some(MAX_IMAGE_BYTES),
            attachments: media.attachments,
            max_attachment_bytes: media.attachments.then_some(MAX_ATTACHMENT_BYTES),
        }),
        authorization: roles.then_some(AuthorizationAck {
            version: AUTHORIZATION_VERSION,
        }),
        commands: command_specs.clone(),
    });
    if send_frame(&mut socket, &ack).await {
        tracing::info!(event = "adapter.connected", client_id = %client, media_fetch = media.fetch, attachment_fetch = media.attachments);
        let mut timer = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(15),
            Duration::from_secs(15),
        );
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let (cmd_reply_tx, mut cmd_reply_rx) = mpsc::channel::<ServerFrame>(16);
        let cmd_semaphore = Arc::new(tokio::sync::Semaphore::new(4));
        let mut last_rx = tokio::time::Instant::now();
        loop {
            config_results.retain(|_, tx| !tx.is_closed());
            checks.retain(|_, sender| !sender.is_closed());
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
                    if last_rx.elapsed() >= Duration::from_secs(60)
                        || !gateway.verify_client(&client, &digest).await
                        || !write_frame(&mut socket,Message::Ping(Default::default())).await {
                        break;
                    }
                }
                Some(frame)=signal_rx.recv(), if processing || turn_status => {
                    if !send(&mut socket,frame).await {break;}
                }
                Some(frame) = cmd_reply_rx.recv() => {
                    if !send_frame(&mut socket, &frame).await { break; }
                }
                Some(query) = config_rx.recv(), if config_ack.is_some() => {
                    if query.response.is_closed() {continue;}
                    if !gateway.verify_client(&client, &digest).await
                        || gateway.platforms.current(&client,session).await.is_none() {break;}
                    if query.response.is_closed() {continue;}
                    if !send_frame(&mut socket, &query.frame).await {break;}
                    config_results.insert(query.id,query.response);
                }
                request = authorization_rx.recv(), if roles => {
                    if let Some(query) = request {
                        checks.retain(|_, sender| !sender.is_closed());
                        if query.reply.is_closed() || checks.len() >= 32 { continue; }
                        if !send_frame(
                            &mut socket,
                            &ServerFrame::AuthzCheck {
                                request_id: query.id,
                                check: query.check,
                            },
                        )
                        .await
                        {
                            break;
                        }
                        checks.insert(query.id, query.reply);
                    }
                }
                outbound = pending_actions.recv() => {
                    let Some(Dispatch { action, completion, upload, deadline }) = outbound else { break };
                    if completion.is_closed() { continue; }
                    if !accounts.contains(&action.account)
                        || !gateway.verify_client(&client, &digest).await
                        || gateway.platforms.current(&client, session).await.is_none() {
                        let _ = completion.send(ActionStatus::Rejected);
                        continue;
                    }
                    let mut ticket = None;
                    let mut sent_message = None;
                    let (tool, arguments, result_schema) = if let Some(Transfer::File(upload)) = upload {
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
                        if action.operation_ref.as_ref().is_some_and(|reference|
                            *reference != chat_core::platform_api::operation_ref(origin, &target, spec)) {
                            let _ = completion.send(ActionStatus::RejectedWith(json!({"code":"stale_operation"})));
                            continue;
                        }
                        let allowed = if roles {
                            true
                        } else {
                            match gateway.inbox.can_call_tool(origin, &target, tool, spec.effect).await {
                                Ok(allowed) => allowed,
                                Err(error) => {
                                    tracing::warn!(event = "gateway.can_call_tool_failed", tool, %error);
                                    false
                                }
                            }
                        };
                        if Some(spec.effect) != action.effect || !matches_schema(&arguments, &spec.input_schema) || !allowed {
                            let _ = completion.send(ActionStatus::Rejected);
                            continue;
                        }
                        (tool, arguments, Some(spec.output_schema.clone()))
                    } else {
                        if !tools.contains(kira_protocol::TOOL_MESSAGE_SEND) {
                            let _ = completion.send(ActionStatus::Rejected);
                            continue;
                        }
                        let Ok(mut message) = replies::prepare(&gateway.inbox, &action, &message_send, upload).await else {
                            let _ = completion.send(ActionStatus::RejectedWith(json!({"code":"media_unavailable"})));
                            continue;
                        };
                        sent_message = Some(message.receipt);
                        if let Some((kind, bytes)) = message.media {
                            let issued = gateway.downloads.issue(client.clone(), session, deadline, bytes);
                            message.arguments[kind]["download_path"] = json!(issued.path());
                            ticket = Some(issued);
                        }
                        let arguments = message.arguments;
                        (kira_protocol::TOOL_MESSAGE_SEND, arguments, None)
                    };
                    let id = action.action_id;
                    if completion.is_closed() { continue; }
                    let superseded = match gateway.inbox.message_superseded(id).await {
                        Ok(superseded) => superseded,
                        Err(error) => {
                            tracing::warn!(event = "gateway.message_superseded_failed", action_id = id, %error);
                            true
                        }
                    };
                    if superseded {
                        let _ = completion.send(ActionStatus::Rejected);
                        continue;
                    }
                    let authorization = if roles {
                        let Some(authority) = action.authority else {
                            let _ = completion.send(ActionStatus::Rejected);
                            continue;
                        };
                        let target = Scope { client_id:client.clone(), account:action.account.clone(), conversation:action.conversation.clone() };
                        if gateway.platforms.role_revision(&target).await.as_deref() != Some(&authority.revision) {
                            let _ = completion.send(ActionStatus::RejectedWith(json!({"code":"permission_changed"})));
                            continue;
                        }
                        Some(authority)
                    } else {
                        None
                    };
                    let frame = ServerFrame::Action(ActionFrame {
                        tool: tool.to_owned(),
                        action_id: id,
                        account: action.account,
                        conversation: action.conversation,
                        arguments,
                        authorization,
                    });
                    if completion.is_closed() || deadline <= tokio::time::Instant::now() { continue; }
                    if !matches!(tokio::time::timeout_at(deadline, send_frame(&mut socket, &frame)).await, Ok(true)) {
                        break;
                    }
                    tracing::info!(event = "action.dispatched", action_id = id, tool);
                    results.insert(id, PendingResult { sender: completion, schema: result_schema, sent_message, _ticket: ticket });
                }
                outbound = pending_media.recv(), if media.enabled() => {
                    let Some(dispatch) = outbound else { break };
                    if dispatch.completion.is_closed() || dispatch.deadline <= tokio::time::Instant::now() {
                        continue;
                    }
                    uploads.retain(|_, upload| !upload.completion.is_closed());
                    if uploads.len() >= MAX_CONCURRENT_MEDIA_UPLOADS
                        || !accounts.contains(&dispatch.request.scope.account)
                        || !gateway.verify_client(&client, &digest).await
                        || gateway.platforms.current(&client, session).await.is_none_or(|current| {
                            dispatch.authority.as_ref().is_some_and(|auth| !current.accepts_media_authority(&dispatch.request.scope, auth))
                        })
                    {
                        let _ = dispatch.completion.send(Err(ImageStatus::Unavailable));
                        continue;
                    }
                    let request_id = Uuid::new_v4();
                    let frame = dispatch.frame(request_id);
                    match tokio::time::timeout_at(dispatch.deadline, send_frame(&mut socket, &frame)).await {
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
                frame = socket.recv() => { last_rx=tokio::time::Instant::now(); match frame {
                    Some(Ok(Message::Text(text))) => {
                        match serde_json::from_str(&text) {
                            Ok(ClientFrame::Result { action_id, ok, data, error }) => {
                                if let Some(PendingResult { sender: result, schema, sent_message, _ticket }) = results.remove(&action_id) {
                                    drop(_ticket);
                                    if gateway.platforms.current(&client, session).await.is_none() {
                                        let _ = result.send(ActionStatus::Unknown);
                                        continue;
                                    }
                                    let status = if ok && let Some(sent) = sent_message {
                                        replies::receipt(sent, data.as_ref())
                                    } else {
                                        decode_result(ok, data, error, schema.as_ref())
                                    };
                                    let _ = result.send(status);
                                }
                            }
                            Ok(ClientFrame::ConfigResult {request_id,result}) if config_ack.is_some() => {
                                if let Some(tx)=config_results.remove(&request_id) {
                                    let _=tx.send(if text.len()<=crate::platforms::config::LIMIT {result} else {Value::Null});
                                }
                            }
                            Ok(ClientFrame::AuthResult { request_id, decision }) if roles => {
                                if let Some(reply) = checks.remove(&request_id) {
                                    let _ = reply.send(decision);
                                }
                            }
                            Ok(ClientFrame::AuthChanged { account, revision })
                                if roles && accounts.contains(&account) && valid_revision(&revision) => {
                                gateway.platforms.role_changed(&client, session, revision).await;
                            }
                            Ok(ClientFrame::Event(mut event)) => {
                                if !roles { event.conversation_options.authz = None; }
                                let response = handle_event(&gateway, &client, &digest, session, &accounts, &event).await;
                                if !send_frame(&mut socket, &response).await { break; }
                            }
                            Ok(ClientFrame::MediaBegin { request_id, mime, size_bytes }) if media.enabled() => {
                                if let Some(upload) = uploads.get_mut(&request_id) {
                                    let result = size_bytes.as_u64()
                                        .filter(|_| mime.is_string() || mime.is_null())
                                        .ok_or(ImageStatus::Invalid)
                                        .and_then(|size| upload.begin(mime.as_str(), size));
                                    if let Err(reason) = result {
                                        fail_upload(&mut uploads, request_id, reason);
                                    }
                                }
                            }
                            Ok(ClientFrame::MediaEnd { request_id }) if media.enabled() => {
                                if let Some(upload) = uploads.remove(&request_id) {
                                    let active = gateway.platforms.current(&client, session).await;
                                    if active.is_some() && gateway.verify_client(&client, &digest).await {
                                        upload.end();
                                    } else {
                                        upload.fail(ImageStatus::Unavailable);
                                    }
                                }
                            }
                            Ok(ClientFrame::MediaError { request_id, code }) if media.enabled() => {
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
                            Ok(ClientFrame::CommandInvoke {
                                request_id,
                                command,
                                account,
                                conversation,
                                actor,
                                args,
                            }) => {
                                let Some(handler) = gateway.commands.clone() else {
                                    let err = ServerFrame::CommandResult(CommandResultFrame::err(
                                        request_id,
                                        command,
                                        CommandError::new("commands_disabled"),
                                    ));
                                    if !send_frame(&mut socket, &err).await { break; }
                                    continue;
                                };
                                let Some(spec) = command_specs.iter().find(|s| s.name == command).cloned() else {
                                    let err = ServerFrame::CommandResult(CommandResultFrame::err(
                                        request_id,
                                        command,
                                        CommandError::new("unknown_command"),
                                    ));
                                    if !send_frame(&mut socket, &err).await { break; }
                                    continue;
                                };
                                let normalized_args = if args.is_null() { json!({}) } else { args };
                                let args_bytes = serde_json::to_vec(&normalized_args).map(|b| b.len()).unwrap_or(usize::MAX);
                                if args_bytes > MAX_COMMAND_ARGS_BYTES
                                    || spec.args_schema.as_ref().is_some_and(|s| !matches_schema(&normalized_args, s))
                                {
                                    let err = ServerFrame::CommandResult(CommandResultFrame::err(
                                        request_id,
                                        command,
                                        CommandError::new("invalid_arguments"),
                                    ));
                                    if !send_frame(&mut socket, &err).await { break; }
                                    continue;
                                }
                                if let Some(ref acct) = account
                                    && !accounts.contains(acct)
                                {
                                    let err = ServerFrame::CommandResult(CommandResultFrame::err(
                                        request_id,
                                        command,
                                        CommandError::new("invalid_account"),
                                    ));
                                    if !send_frame(&mut socket, &err).await { break; }
                                    continue;
                                }
                                if client == WEB_CLIENT
                                    && let Some(ref conv) = conversation
                                    && !matches!(conv.as_str(), "direct" | "group")
                                {
                                    let err = ServerFrame::CommandResult(CommandResultFrame::err(
                                        request_id,
                                        command,
                                        CommandError::new("invalid_conversation"),
                                    ));
                                    if !send_frame(&mut socket, &err).await { break; }
                                    continue;
                                }
                                let Ok(permit) = cmd_semaphore.clone().try_acquire_owned() else {
                                    let err = ServerFrame::CommandResult(CommandResultFrame::err(
                                        request_id,
                                        command,
                                        CommandError::new("busy"),
                                    ));
                                    if !send_frame(&mut socket, &err).await { break; }
                                    continue;
                                };
                                let gw = gateway.clone();
                                let client_id = client.clone();
                                let client_digest = digest.clone();
                                let reply_tx = cmd_reply_tx.clone();
                                tokio::spawn(async move {
                                    let _permit = permit;
                                    if gw.platforms.current(&client_id, session).await.is_none()
                                        || !gw.verify_client(&client_id, &client_digest).await
                                    {
                                        return;
                                    }
                                    let min_role = spec.min_role.unwrap_or(Role::Guest);
                                    let resolved_role = if min_role <= Role::Guest {
                                        None
                                    } else if !roles {
                                        let _ = reply_tx
                                            .send(ServerFrame::CommandResult(CommandResultFrame::err(
                                                request_id,
                                                command,
                                                CommandError::with_message(
                                                    "forbidden",
                                                    "adapter authorization is required for this command",
                                                ),
                                            )))
                                            .await;
                                        return;
                                    } else {
                                        let (Some(acct), Some(conv), Some(act)) = (
                                            account.as_deref().filter(|s| !s.is_empty()),
                                            conversation.as_deref().filter(|s| !s.is_empty()),
                                            actor.as_deref().filter(|s| !s.is_empty()),
                                        ) else {
                                            let _ = reply_tx
                                                .send(ServerFrame::CommandResult(CommandResultFrame::err(
                                                    request_id,
                                                    command,
                                                    CommandError::with_message(
                                                        "unauthorized",
                                                        "account, conversation, and actor are required for role check",
                                                    ),
                                                )))
                                                .await;
                                            return;
                                        };
                                        let scope = Scope {
                                            client_id: client_id.clone(),
                                            account: acct.to_owned(),
                                            conversation: conv.to_owned(),
                                        };
                                        let check = Check {
                                            origin: scope.clone(),
                                            actors: vec![act.to_owned()],
                                            target: scope.clone(),
                                            operation: format!("command.{}", spec.name),
                                            arguments: None,
                                            action_id: None,
                                        };
                                        match gw.platforms.check(&scope, check).await {
                                            Some(decision) if decision.allowed && decision.role >= min_role => {
                                                Some(decision.role)
                                            }
                                            Some(_) => {
                                                let _ = reply_tx
                                                    .send(ServerFrame::CommandResult(CommandResultFrame::err(
                                                        request_id,
                                                        command,
                                                        CommandError::new("forbidden"),
                                                    )))
                                                    .await;
                                                return;
                                            }
                                            None => {
                                                let _ = reply_tx
                                                    .send(ServerFrame::CommandResult(CommandResultFrame::err(
                                                        request_id,
                                                        command,
                                                        CommandError::new("authz_unavailable"),
                                                    )))
                                                    .await;
                                                return;
                                            }
                                        }
                                    };
                                    let ctx = CommandContext {
                                        client_id: client_id.clone(),
                                        account,
                                        conversation,
                                        actor,
                                        role: resolved_role,
                                    };
                                    let result_frame = match tokio::time::timeout(
                                        Duration::from_secs(5),
                                        handler.execute(ctx, &command, normalized_args),
                                    )
                                    .await
                                    {
                                        Ok(Ok(output)) => ServerFrame::CommandResult(
                                            CommandResultFrame::ok(request_id, command, output.summary, output.data),
                                        ),
                                        Ok(Err(err)) => ServerFrame::CommandResult(
                                            CommandResultFrame::err(request_id, command, err),
                                        ),
                                        Err(_) => ServerFrame::CommandResult(CommandResultFrame::err(
                                            request_id,
                                            command,
                                            CommandError::new("timeout"),
                                        )),
                                    };
                                    if gw.platforms.current(&client_id, session).await.is_some()
                                        && gw.verify_client(&client_id, &client_digest).await
                                    {
                                        let _ = reply_tx.send(result_frame).await;
                                    }
                                });
                            }
                            Ok(ClientFrame::Hello(_)) => {
                                if !send_frame(&mut socket, &event_error("unsupported_frame", None)).await { break; }
                            }
                            Ok(ClientFrame::AuthChanged { .. }) => {
                                let code = if roles { "invalid_auth_changed" } else { "capability_disabled" };
                                if !send_frame(&mut socket, &event_error(code, None)).await { break; }
                            }
                            Ok(
                                ClientFrame::ConfigResult { .. }
                                | ClientFrame::AuthResult { .. }
                                | ClientFrame::MediaBegin { .. }
                                | ClientFrame::MediaEnd { .. }
                                | ClientFrame::MediaError { .. },
                            ) => {
                                if !send_frame(&mut socket, &event_error("capability_disabled", None)).await { break; }
                            }
                            Err(_) => {
                                let event = serde_json::from_str::<Value>(&text).ok();
                                let id = event.as_ref().filter(|frame| frame["type"] == "event")
                                    .and_then(|frame| frame["external_event_id"].as_str());
                                if !send_frame(&mut socket, &event_error("invalid_event", id)).await { break; }
                            }
                        }
                    }
                    Some(Ok(Message::Binary(bytes))) if media.enabled() => {
                        receive_media_chunk(&mut uploads, &bytes);
                    }
                    None | Some(Ok(Message::Close(_))) | Some(Err(_)) => break,
                    _ => {}
                }},
            }
        }
    }
    if gateway.platforms.remove_if_current(&client, session).await {
        gateway.auth_cache.invalidate(&client);
    }
}

fn fail_upload(uploads: &mut HashMap<Uuid, Upload>, request_id: Uuid, reason: ImageStatus) {
    if let Some(upload) = uploads.remove(&request_id) {
        upload.fail(reason);
    }
}

fn receive_media_chunk(uploads: &mut HashMap<Uuid, Upload>, frame: &[u8]) {
    let Some((request_id, chunk)) = decode_media_chunk(frame) else {
        return;
    };
    let Some(upload) = uploads.get_mut(&request_id) else {
        return;
    };
    let result = match chunk {
        Some((number, bytes)) => upload.push(number, bytes),
        None => Err(ImageStatus::Invalid),
    };
    if let Err(reason) = result {
        fail_upload(uploads, request_id, reason);
    }
}

async fn outgoing_arguments(
    inbox: &Inbox,
    action: &chat_core::turn::Action,
    capabilities: &MessageSendCapabilities,
) -> (Value, Vec<&'static str>) {
    let mut arguments = json!({"text":action.text});
    let mut degradation = Vec::new();
    let scope = action.target();
    if !action.parts.is_empty() {
        use chat_core::turn::MessagePart;
        let mut display_text = String::new();
        let mut parts = Vec::new();
        let mut names = HashMap::new();
        for part in &action.parts {
            match part {
                MessagePart::Text { text } => {
                    display_text.push_str(text);
                    parts.push(json!(part));
                }
                MessagePart::Mention { actor } => {
                    if !names.contains_key(actor) {
                        let name = inbox
                            .actor_display_name(&scope, actor)
                            .await
                            .ok()
                            .flatten()
                            .filter(|name| {
                                !name.trim().is_empty()
                                    && name.len() <= 256
                                    && !name.chars().any(char::is_control)
                            });
                        names.insert(actor, name);
                    }
                    let name = names.get(actor).and_then(|name| name.as_deref());
                    display_text.push('@');
                    display_text.push_str(name.unwrap_or(actor));
                    parts.push(match name {
                        Some(name) => json!({"type":"mention","actor":actor,"name":name}),
                        None => json!(part),
                    });
                }
            }
        }
        if display_text.len() <= 16 * 1024 {
            arguments["text"] = json!(display_text);
        }
        if capabilities.parts {
            arguments["parts"] = json!(parts);
        } else {
            degradation.push("parts_unsupported");
        }
    }
    if let Some(reply) = action.reply_to.as_deref() {
        if !capabilities.reply {
            degradation.push("reply_unsupported");
        } else if matches!(inbox.can_quote(&scope, reply).await, Ok(true)) {
            arguments["reply_to"] = json!(reply);
        } else {
            degradation.push("reply_unavailable");
        }
    }
    (arguments, degradation)
}

fn valid_event_id(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)
}

fn event_error(code: &str, id: Option<&str>) -> ServerFrame {
    ServerFrame::Error(ErrorFrame::for_event(
        code,
        id.filter(|id| valid_event_id(id)).map(str::to_owned),
    ))
}

async fn handle_event(
    gateway: &Gateway,
    client: &str,
    digest: &str,
    session: Uuid,
    accounts: &HashSet<String>,
    event: &Event,
) -> ServerFrame {
    let Some(_active_session) = gateway.platforms.current(client, session).await else {
        return event_error("forbidden", Some(&event.external_event_id));
    };
    if !accounts.contains(&event.account) {
        return event_error("forbidden", Some(&event.external_event_id));
    }
    if client == WEB_CLIENT && !matches!(event.conversation.as_str(), "direct" | "group") {
        return event_error("forbidden", Some(&event.external_event_id));
    }
    if event.account.is_empty()
        || event.conversation.is_empty()
        || event.external_event_id.is_empty()
        || event.kind.is_empty()
        || event.actor.is_empty()
        || event
            .conversation_options
            .actor_name
            .as_ref()
            .is_some_and(|name| name.len() > 256)
        || event
            .conversation_options
            .conversation_title
            .as_ref()
            .is_some_and(|name| name.len() > 256)
    {
        return event_error("invalid_event", Some(&event.external_event_id));
    }
    let mut adjusted;
    let keyword_wake =
        event.matches_wake_keyword(&gateway.settings.borrow().attention.wake_keywords);
    let hint = if keyword_wake {
        Some(Hint::Wake)
    } else if gateway.plugins.iter().next().is_none() {
        None
    } else {
        // Only installed plugins see events before the atomic inbox check.
        if !gateway.verify_client(client, digest).await {
            return event_error("forbidden", Some(&event.external_event_id));
        }
        gateway.plugins.attention_hint(event)
    };
    let event = if let Some(hint) = hint {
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
    match gateway
        .inbox
        .publish_authenticated(client, digest, event)
        .await
    {
        Ok(None) => event_error("forbidden", Some(&event.external_event_id)),
        Ok(Some(receipt)) => {
            ServerFrame::Receipt { seq: receipt.seq, external_event_id: event.external_event_id.clone() }
        }
        Err(error) => {
            tracing::warn!(event="gateway.publish_failed",client_id=%client,%error);
            event_error("storage_unavailable", Some(&event.external_event_id))
        }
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

#[cfg(test)]
mod structured_tests {
    use super::*;
    use chat_core::turn::Action;

    #[tokio::test]
    async fn quoted_mention_keeps_receipt_payload_and_supports_legacy_text() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = Inbox::open(&dir.path().join("test.db")).await.unwrap();
        let fixture: Vec<Value> =
            include_str!("../../../examples/adapter/fixtures/structured-message-v1.jsonl")
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
        let event: Event = serde_json::from_value(fixture[2].clone()).unwrap();
        inbox.publish("client", &event).await.unwrap();
        let mut action: Action = serde_json::from_value(json!({
            "action_id":73,"client_id":"client","account":"bot","conversation":"room",
            "text":"@u1 这是陶杯吗？","reply_to":"m42","parts":[
                {"type":"mention","actor":"u1"},{"type":"text","text":" 这是陶杯吗？"}
            ],
        }))
        .unwrap();
        let rich = MessageSendCapabilities {
            stickers: false,
            voice: false,
            parts: true,
            reply: true,
        };
        let (args, reasons) = outgoing_arguments(&inbox, &action, &rich).await;
        assert!(reasons.is_empty());
        assert_eq!(args, fixture[4]["arguments"]);
        let (args, reasons) =
            outgoing_arguments(&inbox, &action, &MessageSendCapabilities::default()).await;
        assert_eq!(args, json!({"text":"@小雨 这是陶杯吗？"}));
        assert_eq!(reasons, ["parts_unsupported", "reply_unsupported"]);
        action.conversation = "other".into();
        let (args, reasons) = outgoing_arguments(&inbox, &action, &rich).await;
        assert_eq!(args["text"], "@u1 这是陶杯吗？");
        assert!(args["reply_to"].is_null());
        assert_eq!(reasons, ["reply_unavailable"]);
        let mut retract = event;
        retract.kind = "message.retract".into();
        retract.external_event_id = "m43".into();
        retract.conversation_options.relates_to = Some("m42".into());
        inbox.publish("client", &retract).await.unwrap();
        action.conversation = "room".into();
        let (_, reasons) = outgoing_arguments(&inbox, &action, &rich).await;
        assert_eq!(reasons, ["reply_unavailable"]);
    }
}
