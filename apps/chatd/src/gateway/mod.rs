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
    catalog::{Catalog, CatalogTool, PlatformActivity, Scope, ToolSpec, matches_schema},
    context::HistoryItem,
    inbox::{Delivery, Event, Inbox},
    plugin::PluginRegistry,
    turn::{Action, ActionStatus, CatalogProvider, TurnOutcome},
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
    label: String,
    accounts: HashSet<String>,
    capabilities: HashMap<String, ToolSpec>,
}

#[derive(Clone)]
pub struct Gateway {
    inbox: Inbox,
    sessions: Arc<Mutex<HashMap<String, Session>>>,
    plugins: Arc<PluginRegistry>,
}

impl Gateway {
    pub fn new(inbox: Inbox, plugins: PluginRegistry) -> Self {
        Self {
            inbox,
            sessions: Default::default(),
            plugins: Arc::new(plugins),
        }
    }

    pub fn router(self) -> Router {
        Router::new()
            .route("/v1/connect", get(connect))
            .with_state(self)
    }

    pub async fn dispatch(&self, action: Action) -> ActionStatus {
        if !self
            .plugins
            .iter()
            .all(|plugin| plugin.before_tool(&action))
        {
            ActionStatus::Rejected
        } else if let Some(plugin_id) = action.client_id.strip_prefix("plugin:") {
            self.call_plugin(plugin_id, &action)
        } else {
            self.dispatch_platform(action).await
        }
    }

    fn call_plugin(&self, id: &str, action: &Action) -> ActionStatus {
        let result = (|| {
            let plugin = self.plugins.iter().find(|plugin| plugin.id() == id)?;
            let spec = plugin
                .tools()
                .into_iter()
                .find(|spec| Some(spec.id.as_str()) == action.tool.as_deref())?;
            let args = action.arguments.as_ref()?;
            if Some(spec.effect) != action.effect || !matches_schema(args, &spec.input_schema) {
                return None;
            }
            match plugin.tool(&spec.id, args)? {
                ActionStatus::SucceededWith(data) => Some(decode_result(
                    true,
                    Some(data),
                    None,
                    Some(&spec.output_schema),
                )),
                result => Some(result),
            }
        })();
        result.unwrap_or(ActionStatus::Rejected)
    }

    async fn dispatch_platform(&self, action: Action) -> ActionStatus {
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

impl CatalogProvider for Gateway {
    async fn for_scope(&self, scope: &Scope) -> Result<Catalog, String> {
        let grants = self
            .inbox
            .tool_grants(scope)
            .await
            .map_err(|error| error.to_string())?;
        let sessions = self.sessions.lock().await;
        let mut platforms: Vec<_> = sessions
            .values()
            .map(|session| session.label.clone())
            .collect();
        platforms.sort();
        platforms.truncate(64);
        let mut tools: Vec<_> = grants
            .into_iter()
            .filter_map(|(target, id)| {
                let session = sessions.get(&target.client_id)?;
                if !session.accounts.contains(&target.account) {
                    return None;
                }
                let spec = session.capabilities.get(&id)?.clone();
                Some((session.label.clone(), target, spec))
            })
            .map(|(platform, target, spec)| CatalogTool {
                model_name: tool_name("platform", &target, &spec.id),
                platform,
                target,
                spec,
            })
            .collect();
        drop(sessions);
        for plugin in self.plugins.iter() {
            for spec in plugin.tools() {
                let target = Scope {
                    client_id: format!("plugin:{}", plugin.id()),
                    ..scope.clone()
                };
                tools.push(CatalogTool {
                    model_name: tool_name("local", &target, &spec.id),
                    platform: plugin.id().to_owned(),
                    target,
                    spec,
                });
            }
        }
        tools.retain(|tool| {
            self.plugins
                .iter()
                .all(|plugin| plugin.tools_filter(scope, tool))
        });
        let mut targets = Vec::new();
        for tool in &tools {
            if tool.target.client_id != scope.client_id
                && !tool.target.client_id.starts_with("plugin:")
                && !targets
                    .iter()
                    .any(|seen: &CatalogTool| seen.target == tool.target)
            {
                targets.push(tool.clone());
            }
        }
        let mut activity = Vec::new();
        for tool in targets.into_iter().take(8) {
            let unread = self
                .inbox
                .unread_count(&tool.target)
                .await
                .map_err(|error| error.to_string())?;
            activity.push(PlatformActivity {
                platform: tool.platform,
                account: tool.target.account,
                conversation: tool.target.conversation,
                unread,
            });
        }
        Ok(Catalog {
            platforms,
            tools,
            activity,
        })
    }

    fn extend_context(&self, scope: &Scope) -> Vec<HistoryItem> {
        self.plugins
            .iter()
            .flat_map(|plugin| plugin.context_extend(scope))
            .map(|item| HistoryItem {
                role: "plugin",
                content: item.content,
            })
            .collect()
    }

    fn after_tool(&self, id: i64, result: &ActionStatus) {
        for plugin in self.plugins.iter() {
            self.plugins
                .observe(plugin, || plugin.after_tool(id, result));
        }
    }

    fn finished(&self, scope: &Scope, turn_id: i64, outcome: &TurnOutcome) {
        for plugin in self.plugins.iter() {
            self.plugins
                .observe(plugin, || plugin.turn_finished(scope, turn_id, outcome));
        }
    }
}

fn tool_name(namespace: &str, scope: &Scope, id: &str) -> String {
    let key = json!([scope.client_id, scope.account, scope.conversation, id]).to_string();
    format!("{namespace}_{}", &digest(&key)[..24])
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
    if let Some(previous) = gateway.sessions.lock().await.insert(
        client.clone(),
        Session {
            id: session,
            replaced: sender,
            actions,
            label,
            accounts: accounts.clone(),
            capabilities: available.clone(),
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
                    if !accounts.contains(&action.account)
                        || !matches!(gateway.inbox.authenticate(&digest).await, Ok(Some(_)))
                        || !gateway.sessions.lock().await.get(&client).is_some_and(|current| current.id == session) {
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
                                    let valid_session = gateway.sessions.lock().await.get(&client)
                                        .is_some_and(|current| current.id == session);
                                    if !valid_session {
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
    const RESULT_LIMIT: usize = 16 * 1024;
    if !ok {
        return match error.filter(|error| error.to_string().len() <= RESULT_LIMIT) {
            Some(error) if schema.is_some() => ActionStatus::RejectedWith(error),
            _ => ActionStatus::Rejected,
        };
    }
    if let Some(schema) = schema {
        let data = data.unwrap_or(Value::Null);
        if data.to_string().len() > RESULT_LIMIT || !matches_schema(&data, schema) {
            return ActionStatus::RejectedWith(json!({"code":"invalid_result"}));
        }
        return ActionStatus::SucceededWith(data);
    }
    ActionStatus::Succeeded
}
