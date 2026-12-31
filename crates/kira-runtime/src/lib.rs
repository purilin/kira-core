pub mod dispatcher;
pub mod intents;
pub mod maintenance;
pub mod proactive;
pub mod scheduler;

use chat_core::{config::Config, inbox::Inbox};
use kira_capabilities::{
    ai::{credentials::ModelCredentials, runtime as model_runtime},
    tools::ToolRuntime,
};
use std::time::Duration;
use tokio::{sync::watch, time::sleep};

pub async fn run(
    inbox: Inbox,
    tools: ToolRuntime,
    settings: watch::Receiver<Config>,
    credentials: std::sync::Arc<ModelCredentials>,
) {
    let (models, reload) = model_runtime::subscribe(settings.clone(), credentials);
    tokio::join!(
        reload,
        futures_util::future::join_all(
            (0..chat_core::config::MAX_PARALLEL_CONVERSATIONS).map(|lane| scheduler::run_turns(
                &inbox,
                &tools,
                models.clone(),
                lane
            ))
        ),
        dispatcher::dispatch(&inbox, &tools, settings.clone()),
        dispatcher::dispatch(&inbox, &tools, settings.clone()),
        dispatcher::dispatch(&inbox, &tools, settings.clone()),
        dispatcher::dispatch(&inbox, &tools, settings.clone()),
        recover_claims(&inbox, settings.clone()),
        intents::run_intents(&inbox, &tools, models.clone()),
        maintenance::maintain(&inbox, models.clone(), tools.workspace()),
    );
}

async fn recover_claims(inbox: &Inbox, mut settings: watch::Receiver<Config>) {
    loop {
        if let Err(reason) = inbox.expire_action_claims().await {
            tracing::warn!(event = "outbox.recovery_failed", %reason);
        }
        tokio::select! {
            _ = sleep(Duration::from_secs(5)) => {},
            changed = settings.changed() => if changed.is_err() { return; },
        }
    }
}
