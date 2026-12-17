//! Background intent scheduler loop.
//!
//! Claims due intents only during allowed social hours and outside quiet/meal
//! windows or active interactive backlogs, then delegates single-step execution
//! to `ToolRuntime::execute_intent_step`.

use chat_core::{inbox::Inbox, inbox::behavior::Progress};
use kira_capabilities::{ai::runtime::Models, tools::ToolRuntime};
use std::time::Duration;

use chat_core::clock::now_ms;

pub async fn run_intents(inbox: &Inbox, tools: &ToolRuntime, mut models: Models) {
    loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(12)), if models.borrow().config.tools.background_tasks => {},
            r = models.changed() => if r.is_err() { return }
        }
        let active = models.borrow_and_update().clone();
        let config = &active.config;
        if !config.tools.background_tasks || tools.busy().await {
            continue;
        }
        let ms = now_ms();
        if !config.social_contact.allows_time(ms)
            || inbox
                .life_now(ms, &config.social_contact.timezone)
                .await
                .map_or(true, |v| {
                    v.is_some_and(|(day, clock)| {
                        matches!(
                            day.mode(&clock),
                            chat_core::inbox::life::Mode::Sleep
                                | chat_core::inbox::life::Mode::Meal
                        )
                    })
                })
        {
            continue;
        }
        let mut job = match inbox.claim_intent(ms).await {
            Ok(Some(job)) => job,
            Ok(None) => continue,
            Err(error) => {
                tracing::warn!(event = "intent.claim_failed", %error);
                continue;
            }
        };
        let progress = tokio::select! {
            _ = async {
                loop {
                    if models.changed().await.is_err()
                        || !models.borrow().config.tools.background_tasks
                    {
                        break;
                    }
                }
            } => Progress::Defer("busy"),
            r = tokio::time::timeout(Duration::from_secs(120), tools.execute_intent_step(&mut job, &active)) => {
                r.unwrap_or(Progress::Retry("timeout"))
            }
        };
        match inbox.finish_intent(&job, progress, now_ms()).await {
            Ok(applied) => tracing::info!(event = "intent.step", id = job.id, applied),
            Err(error) => tracing::warn!(event = "intent.commit_failed", id = job.id, %error),
        }
    }
}
