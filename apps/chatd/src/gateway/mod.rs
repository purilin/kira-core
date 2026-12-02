use crate::{
    digest,
    platforms::{Dispatch, PlatformSessions, Session},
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
}

pub(crate) fn router(
    inbox: Inbox,
    platforms: PlatformSessions,
    plugins: Arc<PluginRegistry>,
) -> Router {
    Router::new()
        .route("/v1/connect", get(connect))
        .with_state(Gateway {
            inbox,
            platforms,
            plugins,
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
}

async fn connect(
    State(gateway): State<Gateway>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let Some(token) = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
    else {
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
    }) = serde_json::from_str(&text)
    else {
        send(&mut socket, json!({"type":"error","code":"invalid_hello"})).await;
        return;
    };
    let mut available = HashMap::new();
    if capabilities.len() > 64
        || capabilities.iter().any(|spec| {
            !spec.is_valid()
                || spec.id == "message.send"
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
    let mut results: HashMap<i64, (oneshot::Sender<ActionStatus>, Option<Value>)> = HashMap::new();
    gateway
        .platforms
        .register(
            client.clone(),
            Session {
                id: session,
                replaced: sender,
                actions,
                label,
                accounts: accounts.clone(),
                capabilities: available.clone(),
            },
        )
        .await;
    if send(
        &mut socket,
        json!({"type":"hello_ack","version":1,"client_id":client}),
    )
    .await
    {
        let mut timer = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(15),
            Duration::from_secs(15),
        );
        loop {
            tokio::select! {
                biased;
                _ = &mut replaced => break,
                _ = timer.tick() => {
                    if !matches!(gateway.inbox.authenticate(&digest).await, Ok(Some(_)))
                        || socket.send(Message::Ping(Default::default())).await.is_err() {
                        break;
                    }
                }
                outbound = pending_actions.recv() => {
                    let Some(Dispatch { action, completion }) = outbound else { break };
                    if completion.is_closed() { continue; }
                    if !accounts.contains(&action.account)
                        || !matches!(gateway.inbox.authenticate(&digest).await, Ok(Some(_)))
                        || gateway.platforms.current(&client, session).await.is_none() {
                        let _ = completion.send(ActionStatus::Rejected);
                        continue;
                    }
                    let (tool, arguments, result_schema) = if let Some(tool) = action.tool.as_deref() {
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
                        if !tools.contains("message.send") {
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
                    results.retain(|_, (sender, _)| !sender.is_closed());
                    results.insert(id, (completion, result_schema));
                }
                frame = socket.recv() => match frame {
                    Some(Ok(Message::Text(text))) => {
                        match serde_json::from_str(&text) {
                            Ok(Frame::Result { action_id, ok, data, error }) => {
                                if let Some((result, schema)) = results.remove(&action_id) {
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
                            _ => if !send(&mut socket, json!({"type":"error","code":"invalid_event"})).await { break; },
                        }
                    }
                    None | Some(Ok(Message::Close(_))) | Some(Err(_)) => break,
                    _ => {}
                },
            }
        }
    }
    gateway.platforms.remove_if_current(&client, session).await;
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
