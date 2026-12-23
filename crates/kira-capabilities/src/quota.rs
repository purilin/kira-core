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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn release_is_idempotent_and_drop_does_not_double_release() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = Inbox::open(&dir.path().join("chat.db")).await.unwrap();
        let day = "2026-12-23";
        assert!(inbox.reserve_speech(day, 2).await.unwrap());
        assert!(inbox.reserve_speech(day, 2).await.unwrap());
        assert!(!inbox.reserve_speech(day, 2).await.unwrap());

        {
            let mut guard = QuotaGuard::new(inbox.clone(), QuotaKind::Speech(day.to_owned()));
            guard.release().await;
            // Second explicit release and subsequent Drop must both be no-ops.
            guard.release().await;
        }
        tokio::task::yield_now().await;

        // Exactly 1 slot was freed: one more reserve succeeds, the next hits the limit.
        assert!(inbox.reserve_speech(day, 2).await.unwrap());
        assert!(!inbox.reserve_speech(day, 2).await.unwrap());
    }
}
