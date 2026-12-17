//! Negotiated presentation on the normal message outbox, never a generic file send.
use super::ToolRuntime;
use crate::{platforms::Transfer, workspace::stickers};
use chat_core::{
    catalog::Scope,
    event::Event,
    permissions::Role,
    turn::{Action, ReplyCapabilities},
};

impl ToolRuntime {
    pub(super) fn speech_role(&self, client: &str, role: Role) -> bool {
        let settings = self.settings.borrow();
        settings.permissions.internal.effective_role(client, role) >= settings.tts.min_role
    }
    pub(super) async fn available_media(
        &self,
        scope: &Scope,
        events: &[Event],
    ) -> ReplyCapabilities {
        let mut caps = self.platforms.reply_media(scope).await;
        caps.stickers &= self.workspace.is_some() && self.settings.borrow().workspace.enabled;
        let config = self.settings.borrow().tts.clone();
        let explicit = events
            .last()
            .is_some_and(|e| e.conversation_options.prefer_voice);
        caps.voice_block = if !caps.voice {
            Some("platform_unsupported")
        } else if !config.enabled {
            Some("disabled")
        } else if events.is_empty() || !(explicit || config.automatic) {
            Some("requires_voice_preference")
        } else if !self.speech_role(&scope.client_id, self.reported_role(scope, events).await) {
            Some("permission_denied")
        } else if !self.credentials.speech.ready(&config) {
            Some("not_configured")
        } else {
            let day = time::OffsetDateTime::now_utc().date().to_string();
            match self.inbox.speech_used(&day).await {
                Ok(used) if used < config.daily_limit => None,
                Ok(_) => Some("daily_limit"),
                Err(_) => Some("unavailable"),
            }
        };
        caps.voice = caps.voice_block.is_none();
        caps.prefer_voice = caps.voice && explicit;
        if caps.voice {
            caps.speech_markup = config.speech_markup();
        }
        caps
    }
    pub(super) async fn prepare_media(&self, action: &mut Action) -> Option<Transfer> {
        let target = action.target();
        let caps = self.platforms.reply_media(&target).await;
        if let Some(id) = action.sticker_id {
            if !caps.stickers || !self.settings.borrow().workspace.enabled {
                return None;
            }
            let record = self.inbox.sticker(&target, id).await.ok()??;
            let workspace = self.workspace.clone()?;
            let bytes = tokio::task::spawn_blocking(move || {
                let file = workspace
                    .snapshot_bounded::<{ stickers::LIMIT }>(&record.path)
                    .ok()?;
                (stickers::checksum(&file.bytes) == record.digest).then_some(file.bytes)
            })
            .await
            .ok()??;
            return Some(Transfer::Sticker {
                id,
                bytes,
                mime: record.mime,
            });
        }
        if !action.voice || !caps.voice {
            return None;
        }
        let tts = self.settings.borrow().tts.clone();
        if !self.credentials.speech.ready(&tts)
            || !matches!(
                self.inbox.message_superseded(action.action_id).await,
                Ok(false)
            )
        {
            return None;
        }
        match self
            .credentials
            .speech
            .synthesize(&self.inbox, &tts, action.speech_text(&tts))
            .await
        {
            Ok(bytes) if self.settings.borrow().tts == tts => Some(Transfer::Voice(bytes.into())),
            Ok(_) => None,
            Err(reason) => {
                tracing::warn!(
                    event = "tts.text_fallback",
                    action_id = action.action_id,
                    reason
                );
                None
            }
        }
    }
}
