use chat_core::inbox::Inbox;

pub(crate) enum QuotaKind {
    ImageGeneration(i64),
    Speech(String),
    SearchAction(i64),
    SearchIntent(i64, i64),
}

pub(crate) struct QuotaGuard {
    inbox: Inbox,
    kind: Option<QuotaKind>,
}

impl QuotaGuard {
    pub(crate) fn new(inbox: Inbox, kind: QuotaKind) -> Self {
        Self {
            inbox,
            kind: Some(kind),
        }
    }

    pub(crate) fn disarm(&mut self) {
        self.kind = None;
    }

    pub(crate) async fn release(&mut self) {
        let Some(kind) = self.kind.take() else {
            return;
        };
        release_kind(&self.inbox, kind).await;
    }
}

impl Drop for QuotaGuard {
    fn drop(&mut self) {
        let Some(kind) = self.kind.take() else {
            return;
        };
        let inbox = self.inbox.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                release_kind(&inbox, kind).await;
            });
        }
    }
}

async fn release_kind(inbox: &Inbox, kind: QuotaKind) {
    match kind {
        QuotaKind::ImageGeneration(action_id) => {
            if let Err(error) = inbox.release_image_generation(action_id).await {
                tracing::warn!(event = "image.quota_release_failed", action_id, %error);
            }
        }
        QuotaKind::Speech(day) => {
            if let Err(error) = inbox.release_speech(&day).await {
                tracing::warn!(event = "speech.quota_release_failed", %day, %error);
            }
        }
        QuotaKind::SearchAction(action_id) => {
            if let Err(error) = inbox.release_search(action_id).await {
                tracing::warn!(event = "search.quota_release_failed", action_id, %error);
            }
        }
        QuotaKind::SearchIntent(id, rev) => {
            if let Err(error) = inbox.release_intent_search_key(id, rev).await {
                tracing::warn!(
                    event = "search.intent_quota_release_failed",
                    id,
                    rev,
                    %error
                );
            }
        }
    }
}
