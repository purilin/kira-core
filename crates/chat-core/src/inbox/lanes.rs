//! One chatd process owns an inbox. Serialize selection, never the model request.
//! A dropped future releases its room without leaving a durable claim behind.
use super::{Inbox, Scope};

pub struct ActiveConversation<'a> {
    inbox: &'a Inbox,
    scope: Scope,
}

impl Drop for ActiveConversation<'_> {
    fn drop(&mut self) {
        self.inbox
            .1
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|s| s != &self.scope);
    }
}

impl Inbox {
    pub(crate) async fn select_room(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.1.select.lock().await
    }

    pub(super) fn active_rooms(&self) -> String {
        serde_json::to_string(&*self.1.active.lock().unwrap_or_else(|e| e.into_inner()))
            .expect("scope strings")
    }

    pub(crate) fn start_selected(&self, scope: Scope) -> Option<ActiveConversation<'_>> {
        let mut active = self.1.active.lock().unwrap_or_else(|e| e.into_inner());
        if active.contains(&scope) {
            return None;
        }
        active.push(scope.clone());
        Some(ActiveConversation { inbox: self, scope })
    }

    /// Reserve a target before claiming a budgeted greeting or follow-up.
    pub async fn start_contact(&self, scope: &Scope) -> Option<ActiveConversation<'_>> {
        let _selection = self.select_room().await;
        self.start_selected(scope.clone())
    }
}
