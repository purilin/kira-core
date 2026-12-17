use kira_capabilities::tools::ToolRuntime;
use chat_core::{config::Config, inbox::Inbox, turn::run_outbox_once};
use std::time::Duration;
use tokio::{sync::watch, time::sleep};

pub async fn dispatch(inbox: &Inbox, tools: &ToolRuntime, mut settings: watch::Receiver<Config>) {
    let mut attention = settings.borrow_and_update().attention.clone();
    loop {
        if settings.has_changed().unwrap_or(true) {
            attention = settings.borrow_and_update().attention.clone();
        }
        let failed = match run_outbox_once(inbox, tools, &attention, |action| {
            tools.dispatch(action)
        })
        .await
        {
            Ok(true) => continue,
            Ok(false) => false,
            Err(reason) => {
                tracing::warn!(event = "outbox.failed", %reason);
                true
            }
        };
        // New actions and receipts wake a dispatcher immediately. Longer fallback
        // only for an empty queue, never for pacing or failed claims.
        let wait = if failed {
            Duration::from_millis(500)
        } else if matches!(inbox.has_delivery_backlog().await, Ok(false)) {
            Duration::from_secs(10)
        } else {
            inbox
                .next_paced_delay(&attention)
                .await
                .ok()
                .flatten()
                .unwrap_or(Duration::from_millis(500))
                .min(Duration::from_millis(500))
        };
        tokio::select! {
            _ = inbox.wait_for_outbox() => {},
            changed = settings.changed() => {
                if changed.is_err() { return; }
                attention = settings.borrow_and_update().attention.clone();
            },
            _ = sleep(wait) => {},
        }
    }
}
