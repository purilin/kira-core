//! Administrator-only side channel. No configuration request enters the tool catalog or outbox.
use kira_protocol::{
    ADAPTER_CONFIG_LIMIT_BYTES, ADAPTER_CONFIG_VERSION, AdapterConfigDeclaration,
    AdapterConfigScope, ServerFrame,
};
use serde_json::Value;
use std::{collections::HashSet, sync::Arc, time::Duration};
use tokio::sync::{Semaphore, mpsc, oneshot};
use uuid::Uuid;

pub const LIMIT: usize = ADAPTER_CONFIG_LIMIT_BYTES;

pub struct Request {
    pub id: Uuid,
    pub frame: ServerFrame,
    pub response: oneshot::Sender<Value>,
}

#[derive(Clone)]
pub struct Link {
    pub session: Uuid,
    instance: bool,
    account: bool,
    queue: mpsc::Sender<Request>,
    slots: Arc<Semaphore>,
}

pub enum Failure {
    Offline,
    Unsupported,
    WrongAccount,
    Busy,
    TooLarge,
    Timeout,
}

impl Link {
    pub fn negotiate(value: &Value, session: Uuid) -> (Option<Self>, mpsc::Receiver<Request>) {
        let (queue, rx) = mpsc::channel(4);
        let scopes = value["scopes"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let instance = scopes.iter().any(|v| v == "instance");
        let account = scopes.iter().any(|v| v == "account");
        let enabled = value["version"] == ADAPTER_CONFIG_VERSION
            && (instance || account)
            && scopes.len() == usize::from(instance) + usize::from(account);
        (
            enabled.then(|| Self {
                session,
                instance,
                account,
                queue,
                slots: Arc::new(Semaphore::new(4)),
            }),
            rx,
        )
    }

    pub fn declaration_typed(&self, accounts: Option<&HashSet<String>>) -> AdapterConfigDeclaration {
        let mut scopes = Vec::new();
        if self.instance {
            scopes.push(AdapterConfigScope::Instance);
        }
        if self.account {
            scopes.push(AdapterConfigScope::Account);
        }
        let accounts = if self.account {
            accounts.map(|set| {
                let mut sorted: Vec<String> = set.iter().cloned().collect();
                sorted.sort();
                sorted
            })
        } else {
            None
        };
        AdapterConfigDeclaration {
            version: ADAPTER_CONFIG_VERSION,
            scopes,
            accounts,
        }
    }

    pub fn declaration(&self, accounts: Option<&HashSet<String>>) -> Value {
        serde_json::to_value(self.declaration_typed(accounts))
            .expect("AdapterConfigDeclaration is serializable")
    }

    pub fn supports(&self, account: Option<&str>) -> bool {
        if account.is_some() {
            self.account
        } else {
            self.instance
        }
    }

    pub async fn request(
        &self,
        account: Option<&str>,
        patch: Option<(&str, Value)>,
    ) -> Result<Value, Failure> {
        let _slot = self.slots.try_acquire().map_err(|_| Failure::Busy)?;
        let id = Uuid::new_v4();
        let frame = match patch {
            Some((revision, changes)) => ServerFrame::ConfigPatch {
                request_id: id,
                account: account.map(str::to_owned),
                revision: revision.to_owned(),
                changes,
            },
            None => ServerFrame::ConfigGet {
                request_id: id,
                account: account.map(str::to_owned),
            },
        };
        let encoded = serde_json::to_string(&frame).map_err(|_| Failure::TooLarge)?;
        if encoded.len() > LIMIT {
            return Err(Failure::TooLarge);
        }
        let (response, rx) = oneshot::channel();
        self.queue
            .try_send(Request {
                id,
                frame,
                response,
            })
            .map_err(|e| match e {
                mpsc::error::TrySendError::Full(_) => Failure::Busy,
                mpsc::error::TrySendError::Closed(_) => Failure::Offline,
            })?;
        tokio::time::timeout(Duration::from_secs(5), rx)
            .await
            .map_err(|_| Failure::Timeout)?
            .map_err(|_| Failure::Offline)
    }
}
