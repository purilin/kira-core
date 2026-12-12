//! Negotiated presentation on the normal message outbox, never a generic file send.
use super::ToolRuntime;
use crate::{platforms::Transfer, stickers};
use chat_core::{
    catalog::Scope,
    event::Event,
    permissions::{Mode, Role},
    turn::{Action, ReplyCapabilities},
};

impl ToolRuntime {
    pub(super) fn speech_role(&self, client: &str, role: Role) -> bool {
        let settings = self.settings.borrow();
        let policy = &settings.permissions.internal;
        let trusted = if policy.mode == Mode::Roles {
            role.min(
                policy
                    .trusted_role_ceiling
                    .get(client)
                    .copied()
                    .unwrap_or_default(),
            )
        } else {
            role
        };
        trusted >= settings.tts.min_role
    }
    pub(super) async fn available_media(
        &self,
        scope: &Scope,
        events: &[Event],
    ) -> ReplyCapabilities {
        let mut caps = self.platforms.reply_media(scope).await;
        caps.stickers &= self.workspace.is_some() && self.settings.borrow().workspace.enabled;
        if caps.voice {
            let config = self.settings.borrow().tts.clone();
            let explicit = events
                .last()
                .is_some_and(|e| e.conversation_options.prefer_voice);
            caps.voice = !events.is_empty()
                && (explicit || config.automatic)
                && self.credentials.speech.ready(&config);
            if caps.voice {
                let day = time::OffsetDateTime::now_utc().date().to_string();
                caps.voice = self
                    .inbox
                    .speech_used(&day)
                    .await
                    .is_ok_and(|used| used < config.daily_limit);
            }
            if caps.voice {
                let revision = self.platforms.role_revision(scope).await;
                caps.voice = events.iter().all(|event| {
                    let role = event
                        .conversation_options
                        .authz
                        .as_ref()
                        .filter(|a| Some(&a.revision) == revision.as_ref())
                        .map_or(Role::Guest, |a| a.role);
                    self.speech_role(&scope.client_id, role)
                });
            }
            caps.prefer_voice = caps.voice && explicit;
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
            .synthesize(&self.inbox, &tts, &action.text)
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
