//! Administrator-only side channel. No configuration request enters the tool catalog or outbox.
use serde_json::{Value, json};
use std::{collections::HashSet, sync::Arc, time::Duration};
use tokio::sync::{Semaphore, mpsc, oneshot};
use uuid::Uuid;

pub(crate) const LIMIT: usize = 64 * 1024;
pub(crate) struct Request {
    pub id: Uuid,
    pub frame: Value,
    pub response: oneshot::Sender<Value>,
}

#[derive(Clone)]
pub(crate) struct Link {
    pub session: Uuid,
    instance: bool,
    account: bool,
    queue: mpsc::Sender<Request>,
    slots: Arc<Semaphore>,
}

pub(crate) enum Failure {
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
        let enabled = value["version"] == 1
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

    pub fn declaration(&self, accounts: Option<&HashSet<String>>) -> Value {
        let mut scopes = vec![];
        if self.instance {
            scopes.push("instance");
        }
        if self.account {
            scopes.push("account");
        }
        let mut info = json!({"version":1,"scopes":scopes});
        if self.account
            && let Some(accounts) = accounts
        {
            let mut sorted: Vec<_> = accounts.iter().collect();
            sorted.sort();
            info["accounts"] = json!(sorted);
        }
        info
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
        let mut frame = json!({"type":"config.get","request_id":id});
        if let Some(account) = account {
            frame["account"] = json!(account);
        }
        if let Some((revision, changes)) = patch {
            frame["type"] = json!("config.patch");
            frame["revision"] = json!(revision);
            frame["changes"] = changes;
        }
        if frame.to_string().len() > LIMIT {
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
