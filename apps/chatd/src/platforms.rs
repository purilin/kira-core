//! Online platform capabilities and the channel to each active client session.

pub(crate) mod authorization;
pub(crate) mod image_cache;
pub(crate) mod media;

use chat_core::{
    catalog::{Scope, ToolSpec},
    media::{IMAGE_TIMEOUT, ImageRequest, ImageStatus},
    turn::{Action, ActionStatus},
};
use media::{MediaDispatch, validate_image};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{MappedMutexGuard, Mutex, MutexGuard, mpsc, oneshot};
use tokio::time::Instant;
use uuid::Uuid;

pub(crate) struct UploadFile {
    pub(crate) name: String,
    pub(crate) bytes: axum::body::Bytes,
}

pub(crate) const FILE_UPLOAD: &str = "file.upload";
pub(crate) const UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);

pub(crate) struct Dispatch {
    pub(crate) upload: Option<UploadFile>,
    pub(crate) deadline: Instant,
    pub(crate) action: Action,
    pub(crate) completion: oneshot::Sender<ActionStatus>,
}

pub(crate) struct Session {
    pub(crate) id: Uuid,
    pub(crate) replaced: oneshot::Sender<()>,
    pub(crate) actions: mpsc::Sender<Dispatch>,
    pub(crate) media: Option<mpsc::Sender<MediaDispatch>>,
    pub(crate) file_upload: bool,
    pub(crate) message_send: bool,
    pub(crate) label: String,
    pub(crate) accounts: HashSet<String>,
    pub(crate) capabilities: HashMap<String, ToolSpec>,
    pub(crate) authorization: Option<(
        authorization::Authorization,
        mpsc::Sender<authorization::Query>,
    )>,
}

pub(crate) struct PlatformCapability {
    pub(crate) platform: String,
    pub(crate) target: Scope,
    pub(crate) spec: ToolSpec,
}

#[derive(Clone, Default)]
pub(crate) struct PlatformSessions {
    sessions: Arc<Mutex<HashMap<String, Session>>>,
}

impl PlatformSessions {
    pub(crate) async fn admin_adapters(&self) -> Vec<serde_json::Value> {
        let sessions = self.sessions.lock().await;
        let mut entries: Vec<_> = sessions
            .iter()
            .map(|(id, session)| {
                let mut tools: Vec<_> = session.capabilities.keys().collect();
                tools.sort_unstable();
                (
                    id,
                    serde_json::json!({
                        "id":id,"label":session.label,"account_count":session.accounts.len(),
                        "message_send":session.message_send,"media_fetch":session.media.is_some(),
                        "file_upload":session.file_upload,"capabilities":tools,
                    }),
                )
            })
            .collect();
        entries.sort_unstable_by_key(|(id, _)| *id);
        entries.into_iter().map(|(_, value)| value).collect()
    }

    pub(crate) async fn register(&self, client: String, session: Session) {
        if let Some(previous) = self.sessions.lock().await.insert(client, session) {
            let _ = previous.replaced.send(());
        }
    }

    /// Hold this guard across an incoming event's database write to serialize it with replacement.
    pub(crate) async fn current(
        &self,
        client: &str,
        id: Uuid,
    ) -> Option<MappedMutexGuard<'_, Session>> {
        MutexGuard::try_map(self.sessions.lock().await, |sessions| {
            sessions.get_mut(client).filter(|session| session.id == id)
        })
        .ok()
    }

    pub(crate) async fn remove_if_current(&self, client: &str, id: Uuid) {
        let mut sessions = self.sessions.lock().await;
        if sessions.get(client).is_some_and(|session| session.id == id) {
            sessions.remove(client);
        }
    }

    pub(crate) async fn available(
        &self,
        grants: Vec<(Scope, String)>,
        origin: &Scope,
        local_reads: Vec<String>,
    ) -> (Vec<String>, Vec<PlatformCapability>) {
        let sessions = self.sessions.lock().await;
        let mut platforms: Vec<_> = sessions
            .values()
            .map(|session| session.label.clone())
            .collect();
        platforms.sort();
        platforms.truncate(64);
        let local = local_reads
            .into_iter()
            .filter_map(|id| {
                let spec = sessions.get(&origin.client_id)?.capabilities.get(&id)?;
                (spec.effect == chat_core::catalog::EffectKind::Read
                    && !grants.contains(&(origin.clone(), id.clone())))
                .then_some((origin.clone(), id))
            })
            .collect::<Vec<_>>();
        let managed_local = sessions
            .get(&origin.client_id)
            .into_iter()
            .filter(|session| session.authorization.is_some())
            .flat_map(|session| session.capabilities.keys())
            .map(|id| (origin.clone(), id.clone()));
        let routed = sessions
            .get(&origin.client_id)
            .and_then(|session| session.authorization.as_ref())
            .into_iter()
            .flat_map(|(auth, _)| &auth.routes)
            .filter_map(|target| {
                let session = sessions.get(&target.client_id)?;
                session.authorization.as_ref()?;
                session
                    .accounts
                    .contains(&target.account)
                    .then_some((target, session))
            })
            .flat_map(|(target, session)| {
                session
                    .capabilities
                    .keys()
                    .map(move |id| (target.clone(), id.clone()))
            });
        let mut seen = HashSet::new();
        let tools = grants
            .into_iter()
            .chain(local)
            .chain(managed_local)
            .chain(routed)
            .filter(|(target, id)| {
                seen.insert((
                    target.client_id.clone(),
                    target.account.clone(),
                    target.conversation.clone(),
                    id.clone(),
                ))
            })
            .filter_map(|(target, id)| {
                let session = sessions.get(&target.client_id)?;
                if !session.accounts.contains(&target.account) {
                    return None;
                }
                let spec = session.capabilities.get(&id)?.clone();
                Some(PlatformCapability {
                    platform: session.label.clone(),
                    target,
                    spec,
                })
            })
            .collect();
        (platforms, tools)
    }

    pub(crate) async fn route_is_open(&self, origin: &Scope, target: &Scope) -> bool {
        self.sessions
            .lock()
            .await
            .get(&origin.client_id)
            .and_then(|session| session.authorization.as_ref())
            .is_some_and(|(auth, _)| auth.routes.contains(target))
    }

    pub(crate) async fn conversation_result(&self, scope: &Scope, operation: &str) -> bool {
        self.sessions
            .lock()
            .await
            .get(&scope.client_id)
            .and_then(|session| session.authorization.as_ref())
            .is_some_and(|(auth, _)| auth.conversation_results.iter().any(|id| id == operation))
    }

    pub(crate) async fn role_revision(&self, scope: &Scope) -> Option<String> {
        let sessions = self.sessions.lock().await;
        let session = sessions.get(&scope.client_id)?;
        session.accounts.contains(&scope.account).then_some(())?;
        Some(session.authorization.as_ref()?.0.revision.clone())
    }

    pub(crate) async fn role_changed(&self, client: &str, id: Uuid, revision: String) {
        if let Some(session) = self.sessions.lock().await.get_mut(client)
            && session.id == id
            && let Some((auth, _)) = &mut session.authorization
        {
            auth.revision = revision;
        }
    }

    pub(crate) async fn minimum(
        &self,
        scope: &Scope,
        tool: &str,
    ) -> Option<chat_core::permissions::Role> {
        let sessions = self.sessions.lock().await;
        let session = sessions.get(&scope.client_id)?;
        let auth = &session.authorization.as_ref()?.0;
        session
            .capabilities
            .get(tool)
            .and_then(|spec| spec.min_role)
            .or_else(|| auth.standard.get(tool).copied())
    }

    pub(crate) async fn check(
        &self,
        evaluator: &Scope,
        check: authorization::Check,
    ) -> Option<authorization::Decision> {
        let (id, revision, queue) = {
            let sessions = self.sessions.lock().await;
            let session = sessions.get(&evaluator.client_id)?;
            if !session.accounts.contains(&evaluator.account) {
                return None;
            }
            let (auth, queue) = session.authorization.as_ref()?;
            (session.id, auth.revision.clone(), queue.clone())
        };
        let (reply, result) = oneshot::channel();
        queue
            .try_send(authorization::Query {
                id: Uuid::new_v4(),
                check,
                reply,
            })
            .ok()?;
        let decision = tokio::time::timeout(Duration::from_secs(1), result)
            .await
            .ok()?
            .ok()?;
        let session = self.current(&evaluator.client_id, id).await?;
        let auth = &session.authorization.as_ref()?.0;
        (decision.revision == revision && auth.revision == revision).then_some(decision)
    }

    pub(crate) async fn can_send_message(&self, scope: &Scope) -> bool {
        self.sessions
            .lock()
            .await
            .get(&scope.client_id)
            .is_some_and(|s| s.message_send && s.accounts.contains(&scope.account))
    }

    pub(crate) async fn supports_upload(&self, scope: &Scope) -> bool {
        self.sessions
            .lock()
            .await
            .get(&scope.client_id)
            .is_some_and(|session| session.file_upload && session.accounts.contains(&scope.account))
    }

    pub(crate) async fn dispatch(
        &self,
        action: Action,
        upload: Option<UploadFile>,
    ) -> ActionStatus {
        let timeout = if upload.is_some() {
            UPLOAD_TIMEOUT
        } else if action.effect == Some(chat_core::catalog::EffectKind::Read) {
            Duration::from_secs(10)
        } else {
            Duration::from_secs(5)
        };
        let deadline = Instant::now() + timeout;
        let sessions = self.sessions.lock().await;
        let Some(session) = sessions.get(&action.client_id) else {
            return ActionStatus::Rejected;
        };
        let (completion, result) = oneshot::channel();
        if session
            .actions
            .try_send(Dispatch {
                action,
                upload,
                completion,
                deadline,
            })
            .is_err()
        {
            return ActionStatus::Rejected;
        }
        drop(sessions);
        match tokio::time::timeout_at(deadline, result).await {
            Ok(Ok(status)) => status,
            _ => ActionStatus::Unknown,
        }
    }

    pub(crate) async fn fetch_image(&self, request: &ImageRequest) -> Result<Vec<u8>, ImageStatus> {
        let deadline = Instant::now() + IMAGE_TIMEOUT;
        tokio::time::timeout_at(deadline, async {
            let (completion, result) = oneshot::channel();
            {
                let sessions = self.sessions.lock().await;
                let channel = sessions
                    .get(&request.scope.client_id)
                    .filter(|session| session.accounts.contains(&request.scope.account))
                    .and_then(|session| session.media.as_ref())
                    .ok_or(ImageStatus::Unavailable)?;
                channel
                    .try_send(MediaDispatch {
                        request: request.clone(),
                        completion,
                        deadline,
                    })
                    .map_err(|_| ImageStatus::Unavailable)?;
            }
            let bytes = result.await.map_err(|_| ImageStatus::Unavailable)??;
            validate_image(bytes, request.mime).await
        })
        .await
        .map_err(|_| ImageStatus::Timeout)?
    }
}
