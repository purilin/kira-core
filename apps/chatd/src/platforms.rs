//! Online platform capabilities and the channel to each active client session.

pub(crate) mod authorization;
pub(crate) mod config;
pub(crate) mod image_cache;
pub(crate) mod media;

use chat_core::{
    catalog::{Scope, ToolSpec},
    context::HistoryItem,
    event::ConversationKind,
    media::{AttachmentSource, IMAGE_TIMEOUT, ImageMime, ImageRequest, ImageStatus},
    permissions::ActionAuthorization,
    turn::{Action, ActionStatus},
};
use media::{MediaCapabilities, MediaDispatch, MediaRequest, validate_image};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{MappedMutexGuard, Mutex, MutexGuard, mpsc, oneshot};
use tokio::time::Instant;
use uuid::Uuid;

pub(crate) struct FetchedMedia {
    pub(crate) bytes: Vec<u8>,
    pub(crate) validated_mime: Option<ImageMime>,
}

pub(crate) struct UploadFile {
    pub(crate) name: String,
    pub(crate) bytes: axum::body::Bytes,
}

pub(crate) const FILE_UPLOAD: &str = "file.upload";
pub(crate) const UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);

pub(crate) enum Transfer {
    File(UploadFile),
    Sticker {
        bytes: axum::body::Bytes,
        mime: String,
        id: i64,
    },
    Voice(axum::body::Bytes),
}

pub(crate) struct Dispatch {
    pub(crate) upload: Option<Transfer>,
    pub(crate) deadline: Instant,
    pub(crate) action: Action,
    pub(crate) completion: oneshot::Sender<ActionStatus>,
}

#[derive(Default, serde::Deserialize)]
pub(crate) struct ConversationGuidance {
    common: Option<String>,
    direct: Option<String>,
    group: Option<String>,
}

impl ConversationGuidance {
    pub(crate) fn oversized_field(&self) -> Option<&'static str> {
        [
            ("conversation_guidance.common", &self.common),
            ("conversation_guidance.direct", &self.direct),
            ("conversation_guidance.group", &self.group),
        ]
        .into_iter()
        .find_map(|(field, value)| {
            value
                .as_ref()
                .is_some_and(|text| text.len() > 512)
                .then_some(field)
        })
    }

    fn for_kind(&self, kind: Option<ConversationKind>) -> Vec<&str> {
        let specific = match kind {
            Some(ConversationKind::Direct) => self.direct.as_deref(),
            Some(ConversationKind::Group) => self.group.as_deref(),
            None => None,
        };
        [self.common.as_deref(), specific]
            .into_iter()
            .flatten()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .collect()
    }
}

pub(crate) struct Session {
    pub(crate) actor_scope: chat_core::inbox::ActorScope,
    pub(crate) id: Uuid,
    pub(crate) replaced: oneshot::Sender<()>,
    pub(crate) actions: mpsc::Sender<Dispatch>,
    pub(crate) media: MediaCapabilities,
    pub(crate) media_requests: mpsc::Sender<MediaDispatch>,
    pub(crate) file_upload: bool,
    pub(crate) message_send: bool,
    pub(crate) reply_media: chat_core::turn::ReplyCapabilities,
    pub(crate) processing: Option<mpsc::Sender<serde_json::Value>>,
    pub(crate) turn_status: Option<mpsc::Sender<serde_json::Value>>,
    pub(crate) label: String,
    pub(crate) config: Option<config::Link>,
    pub(crate) conversation_guidance: ConversationGuidance,
    pub(crate) accounts: HashSet<String>,
    pub(crate) capabilities: HashMap<String, ToolSpec>,
    pub(crate) authorization: Option<(
        authorization::Authorization,
        mpsc::Sender<authorization::Query>,
    )>,
}

impl Session {
    pub(crate) fn accepts_media_authority(
        &self,
        scope: &Scope,
        authority: &ActionAuthorization,
    ) -> bool {
        authority.origin == *scope
            && self.authorization.as_ref().is_some_and(|(auth, _)| {
                auth.revision == authority.revision && auth.standard.contains_key("media.fetch")
            })
    }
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
    pub(crate) async fn turn_status_sender(
        &self,
        scope: &Scope,
    ) -> Option<mpsc::Sender<serde_json::Value>> {
        self.sessions
            .lock()
            .await
            .get(&scope.client_id)
            .filter(|session| session.accounts.contains(&scope.account))
            .and_then(|session| session.turn_status.clone())
    }

    pub(crate) async fn processing(&self, scope: &Scope, external_id: &str, active: bool) {
        let sessions = self.sessions.lock().await;
        if let Some(session) = sessions.get(&scope.client_id)
            && session.accounts.contains(&scope.account)
            && let Some(sender) = &session.processing
        {
            let _ = sender.try_send(
                serde_json::json!({"type":"processing","account":scope.account,
                "conversation":scope.conversation,"external_event_id":external_id,"active":active,
                "ttl_ms":if active {45000} else {0}}),
            );
        }
    }

    pub(crate) async fn conversation_guidance(
        &self,
        scope: &Scope,
        kind: Option<ConversationKind>,
    ) -> Option<HistoryItem> {
        let sessions = self.sessions.lock().await;
        let session = sessions.get(&scope.client_id)?;
        if !session.accounts.contains(&scope.account) {
            return None;
        }
        let guidance = session.conversation_guidance.for_kind(kind);
        (!guidance.is_empty()).then(|| HistoryItem {
            role: "platform_guidance",
            content: serde_json::json!({"platform": session.label, "guidance": guidance}),
        })
    }

    pub(crate) async fn admin_prompt_guidance(&self) -> Vec<serde_json::Value> {
        let sessions = self.sessions.lock().await;
        let mut entries: Vec<_> = sessions.iter().filter_map(|(id, session)| {
            let guidance = &session.conversation_guidance;
            let text = |value: Option<&str>| value.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
            let common = text(guidance.common.as_deref());
            let direct = text(guidance.direct.as_deref());
            let group = text(guidance.group.as_deref());
            (common.is_some() || direct.is_some() || group.is_some()).then(|| (id, serde_json::json!({
                "label": session.label, "common": common, "direct": direct, "group": group,
            })))
        }).collect();
        entries.sort_unstable_by_key(|(id, _)| *id);
        entries.into_iter().map(|(_, value)| value).collect()
    }

    pub(crate) async fn config_link(
        &self,
        client: &str,
        account: Option<&str>,
    ) -> Result<config::Link, config::Failure> {
        use config::Failure;
        let sessions = self.sessions.lock().await;
        let session = sessions.get(client).ok_or(Failure::Offline)?;
        let link = session.config.as_ref().ok_or(Failure::Unsupported)?;
        if !link.supports(account) {
            return Err(Failure::Unsupported);
        }
        if account.is_some_and(|id| !session.accounts.contains(id)) {
            return Err(Failure::WrongAccount);
        }
        Ok(link.clone())
    }

    pub(crate) async fn client_status(
        &self,
        can_write: bool,
    ) -> HashMap<String, (usize, Option<serde_json::Value>)> {
        self.sessions
            .lock()
            .await
            .iter()
            .map(|(id, session)| {
                let config = session
                    .config
                    .as_ref()
                    .filter(|_| can_write)
                    .map(|link| link.declaration(Some(&session.accounts)));
                (id.clone(), (session.accounts.len(), config))
            })
            .collect()
    }

    pub(crate) async fn admin_adapters(&self, can_write: bool) -> Vec<serde_json::Value> {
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
                        "adapter_config":session.config.as_ref().map(|link|link.declaration(can_write.then_some(&session.accounts))),
                        "actor_scope":session.actor_scope,"roles":session.authorization.is_some(),
                        "message_send":session.message_send,"media_fetch":session.media.fetch,
                        "attachment_fetch":session.media.attachments,
                        "file_upload":session.file_upload,"stickers":session.reply_media.stickers,"voice":session.reply_media.voice,"capabilities":tools,
                    }),
                )
            })
            .collect();
        entries.sort_unstable_by_key(|(id, _)| *id);
        entries.into_iter().map(|(_, value)| value).collect()
    }

    pub(crate) async fn disconnect(&self, client: &str) {
        if let Some(previous) = self.sessions.lock().await.remove(client) {
            let _ = previous.replaced.send(());
        }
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
        if matches!(tool, "media.fetch" | "message.send" | FILE_UPLOAD) {
            return auth.standard.get(tool).copied();
        }
        session
            .capabilities
            .get(tool)
            .and_then(|spec| spec.min_role)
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

    pub(crate) async fn reply_media(&self, scope: &Scope) -> chat_core::turn::ReplyCapabilities {
        self.sessions
            .lock()
            .await
            .get(&scope.client_id)
            .filter(|s| s.message_send && s.accounts.contains(&scope.account))
            .map(|s| s.reply_media)
            .unwrap_or_default()
    }

    pub(crate) async fn supports_upload(&self, scope: &Scope) -> bool {
        self.sessions
            .lock()
            .await
            .get(&scope.client_id)
            .is_some_and(|session| session.file_upload && session.accounts.contains(&scope.account))
    }

    pub(crate) async fn supports_attachment_fetch(&self, scope: &Scope) -> bool {
        self.sessions
            .lock()
            .await
            .get(&scope.client_id)
            .is_some_and(|session| {
                session.media.enabled() && session.accounts.contains(&scope.account)
            })
    }

    pub(crate) async fn dispatch(
        &self,
        action: Action,
        upload: Option<Transfer>,
        timeout: Duration,
    ) -> ActionStatus {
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
        self.fetch_media(&request.scope, None, |session| {
            session
                .media
                .fetch
                .then(|| request.into())
                .ok_or(ImageStatus::Unavailable)
        })
        .await
        .map(|media| media.bytes)
    }

    pub(crate) async fn fetch_attachment(
        &self,
        source: &AttachmentSource,
        authority: Option<&ActionAuthorization>,
    ) -> Result<FetchedMedia, ImageStatus> {
        self.fetch_media(&source.scope, authority, |session| {
            if session.authorization.is_some() != authority.is_some() {
                return Err(ImageStatus::Unavailable);
            }
            MediaRequest::attachment(source, session.media)
        })
        .await
    }

    async fn fetch_media(
        &self,
        scope: &Scope,
        authority: Option<&ActionAuthorization>,
        request: impl FnOnce(&Session) -> Result<MediaRequest, ImageStatus>,
    ) -> Result<FetchedMedia, ImageStatus> {
        let (completion, result) = oneshot::channel();
        let (deadline, image_mime, session_id) = {
            let sessions = self.sessions.lock().await;
            let session = sessions
                .get(&scope.client_id)
                .filter(|s| s.accounts.contains(&scope.account))
                .ok_or(ImageStatus::Unavailable)?;
            if authority.is_some_and(|auth| !session.accepts_media_authority(scope, auth)) {
                return Err(ImageStatus::Unavailable);
            }
            let request = request(session)?;
            let image_mime = request.image_mime;
            let deadline = Instant::now()
                + if image_mime.is_some() {
                    IMAGE_TIMEOUT
                } else {
                    UPLOAD_TIMEOUT
                };
            session
                .media_requests
                .try_send(MediaDispatch {
                    request,
                    authority: authority.cloned(),
                    completion,
                    deadline,
                })
                .map_err(|_| ImageStatus::Unavailable)?;
            (deadline, image_mime, session.id)
        };
        tokio::time::timeout_at(deadline, async {
            let bytes = result.await.map_err(|_| ImageStatus::Unavailable)??;
            let bytes = match image_mime {
                Some(mime) => validate_image(bytes, mime).await?,
                None => bytes,
            };
            let session = self
                .current(&scope.client_id, session_id)
                .await
                .ok_or(ImageStatus::Unavailable)?;
            if authority.is_some_and(|auth| !session.accepts_media_authority(scope, auth)) {
                return Err(ImageStatus::Unavailable);
            }
            Ok(FetchedMedia {
                bytes,
                validated_mime: image_mime,
            })
        })
        .await
        .map_err(|_| ImageStatus::Timeout)?
    }
}

#[cfg(test)]
mod guidance_tests {
    use super::*;
    use serde_json::json;

    fn session(label: &str, guidance: serde_json::Value) -> Session {
        Session {
            id: Uuid::new_v4(),
            replaced: oneshot::channel().0,
            actions: mpsc::channel(1).0,
            media: MediaCapabilities::default(),
            media_requests: mpsc::channel(1).0,
            file_upload: false,
            message_send: false,
            reply_media: Default::default(),
            actor_scope: Default::default(),
            turn_status: None,
            processing: None,
            label: label.into(),
            accounts: HashSet::from(["bot".into()]),
            capabilities: HashMap::new(),
            authorization: None,
            config: None,
            conversation_guidance: serde_json::from_value(guidance).unwrap(),
        }
    }

    #[tokio::test]
    async fn guidance_is_scoped_and_replaced_on_reconnect() {
        let platforms = PlatformSessions::default();
        platforms
            .register(
                "a".into(),
                session(
                    "A",
                    json!({"common":"A common","group":"A group","direct":"A direct"}),
                ),
            )
            .await;
        platforms
            .register("b".into(), session("B", json!({"common":"B common"})))
            .await;
        assert_eq!(
            platforms.admin_prompt_guidance().await[0],
            json!({"label":"A","common":"A common","direct":"A direct","group":"A group"})
        );
        let mut scope = Scope {
            client_id: "a".into(),
            account: "bot".into(),
            conversation: "same".into(),
        };
        let group = platforms
            .conversation_guidance(&scope, Some(ConversationKind::Group))
            .await
            .unwrap();
        assert_eq!(
            group.content,
            json!({"platform":"A","guidance":["A common","A group"]})
        );
        assert_eq!(
            platforms
                .conversation_guidance(&scope, None)
                .await
                .unwrap()
                .content["guidance"],
            json!(["A common"])
        );
        scope.client_id = "b".into();
        assert_eq!(
            platforms
                .conversation_guidance(&scope, Some(ConversationKind::Direct))
                .await
                .unwrap()
                .content["guidance"],
            json!(["B common"])
        );
        scope.account = "other".into();
        assert!(
            platforms
                .conversation_guidance(&scope, None)
                .await
                .is_none()
        );
        scope.client_id = "a".into();
        scope.account = "bot".into();
        platforms
            .register("a".into(), session("A", json!({})))
            .await;
        assert!(
            platforms
                .conversation_guidance(&scope, None)
                .await
                .is_none()
        );
        let oversized: ConversationGuidance =
            serde_json::from_value(json!({"group":"群".repeat(171)})).unwrap();
        assert_eq!(
            oversized.oversized_field(),
            Some("conversation_guidance.group")
        );
    }
}
