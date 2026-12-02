//! Online platform capabilities and the channel to each active client session.

use chat_core::{
    catalog::{Scope, ToolSpec},
    turn::{Action, ActionStatus},
};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{MappedMutexGuard, Mutex, MutexGuard, mpsc, oneshot};
use uuid::Uuid;

pub(crate) struct Dispatch {
    pub(crate) action: Action,
    pub(crate) completion: oneshot::Sender<ActionStatus>,
}

pub(crate) struct Session {
    pub(crate) id: Uuid,
    pub(crate) replaced: oneshot::Sender<()>,
    pub(crate) actions: mpsc::Sender<Dispatch>,
    pub(crate) label: String,
    pub(crate) accounts: HashSet<String>,
    pub(crate) capabilities: HashMap<String, ToolSpec>,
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
    ) -> (Vec<String>, Vec<PlatformCapability>) {
        let sessions = self.sessions.lock().await;
        let mut platforms: Vec<_> = sessions
            .values()
            .map(|session| session.label.clone())
            .collect();
        platforms.sort();
        platforms.truncate(64);
        let tools = grants
            .into_iter()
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

    pub(crate) async fn dispatch(&self, action: Action) -> ActionStatus {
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
