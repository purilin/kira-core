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
    inbox::{Event, Inbox},
    turn::{Action, ActionStatus},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{Mutex, mpsc, oneshot};
use uuid::Uuid;

struct Dispatch {
    action: Action,
    completion: oneshot::Sender<ActionStatus>,
}

struct Session {
    id: Uuid,
    replaced: oneshot::Sender<()>,
    actions: mpsc::Sender<Dispatch>,
}

#[derive(Clone)]
pub struct Gateway {
    inbox: Inbox,
    sessions: Arc<Mutex<HashMap<String, Session>>>,
}

impl Gateway {
    pub fn new(inbox: Inbox) -> Self {
        Self {
            inbox,
            sessions: Default::default(),
        }
    }

    pub fn router(self) -> Router {
        Router::new()
            .route("/v1/connect", get(connect))
            .with_state(self)
    }

    pub async fn dispatch(&self, action: Action) -> ActionStatus {
        let sessions = self.sessions.lock().await;
        let Some(session) = sessions.get(&action.client_id) else {
            return ActionStatus::Rejected;
        };
        let (completion, result) = oneshot::channel();
        if session
            .actions
            .try_send(Dispatch { action, completion })
            .is_err()
        {
            return ActionStatus::Rejected;
        }
        drop(sessions);
        match tokio::time::timeout(Duration::from_secs(5), result).await {
            Ok(Ok(status)) => status,
            _ => ActionStatus::Unknown,
        }
    }
}

pub fn digest(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Frame {
    Hello {
        version: u32,
        accounts: HashSet<String>,
        #[serde(default)]
        tools: HashSet<String>,
    },
    Event(Event),
    Result {
        action_id: i64,
        ok: bool,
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
    }) = serde_json::from_str(&text)
    else {
        send(&mut socket, json!({"type":"error","code":"invalid_hello"})).await;
        return;
    };
    let session = Uuid::new_v4();
    let (sender, mut replaced) = oneshot::channel();
    let (actions, mut pending_actions) = mpsc::channel::<Dispatch>(8);
    let mut results: HashMap<i64, oneshot::Sender<ActionStatus>> = HashMap::new();
    if let Some(previous) = gateway.sessions.lock().await.insert(
        client.clone(),
        Session {
            id: session,
            replaced: sender,
            actions,
        },
    ) {
        let _ = previous.replaced.send(());
    }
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
                    if !tools.contains("message.send") || !accounts.contains(&action.account)
                        || !matches!(gateway.inbox.authenticate(&digest).await, Ok(Some(_))) {
                        let _ = completion.send(ActionStatus::Rejected);
                        continue;
                    }
                    let id = action.action_id;
                    if !send(&mut socket, json!({"type":"action", "tool":"message.send", "action_id":id,
                       "account":action.account, "conversation":action.conversation, "arguments":{"text":action.text}})).await {
                        break;
                    }
                    results.retain(|_, sender| !sender.is_closed());
                    results.insert(id, completion);
                }
                frame = socket.recv() => match frame {
                    Some(Ok(Message::Text(text))) => {
                        match serde_json::from_str(&text) {
                            Ok(Frame::Result { action_id, ok }) => {
                                if let Some(result) = results.remove(&action_id) {
                                    let _ = result.send(if ok { ActionStatus::Succeeded } else { ActionStatus::Rejected });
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
    let mut sessions = gateway.sessions.lock().await;
    if sessions
        .get(&client)
        .is_some_and(|active| active.id == session)
    {
        sessions.remove(&client);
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
    let sessions = gateway.sessions.lock().await;
    if !sessions
        .get(client)
        .is_some_and(|active| active.id == session)
        || !matches!(gateway.inbox.authenticate(digest).await, Ok(Some(_)))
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
    match gateway.inbox.publish(client, event).await {
        Ok(receipt) => {
            json!({"type":"receipt","seq":receipt.seq,"external_event_id":event.external_event_id})
        }
        Err(_) => json!({"type":"error","code":"storage_unavailable"}),
    }
}
