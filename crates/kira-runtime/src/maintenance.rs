use kira_capabilities::ai::runtime::Models;
use chat_core::{config::Config, inbox::Inbox};
use kira_capabilities::{ai::ChatDriver, workspace::Workspace};
use std::{sync::Arc, time::Duration};
use tokio::time::{Instant, sleep};

pub async fn maintain(inbox: &Inbox, mut models: Models, workspace: Option<Arc<Workspace>>) {
    let mut last_prune = None;
    let mut last_download_prune = None;
    let mut delay = 2;
    loop {
        tokio::select! {
            _ = sleep(Duration::from_secs(delay)) => {},
            change = models.changed() => if change.is_err() { return; },
        }
        let active = models.borrow_and_update().clone();
        delay = match maintain_once(
            inbox,
            &active.config,
            active.driver.as_deref(),
            workspace.as_ref(),
            &mut last_prune,
            &mut last_download_prune,
        )
        .await
        {
            Ok(true) => 2,
            Ok(false) => (delay * 2).min(10),
            Err(reason) => {
                tracing::warn!(event = "memory.maintenance_failed", %reason);
                10
            }
        };
    }
}

async fn maintain_once(
    inbox: &Inbox,
    config: &Config,
    driver: Option<&ChatDriver>,
    workspace: Option<&Arc<Workspace>>,
    last_prune: &mut Option<Instant>,
    last_download_prune: &mut Option<Instant>,
) -> Result<bool, String> {
    if inbox
        .has_delivery_backlog()
        .await
        .map_err(|e| e.to_string())?
        || inbox
            .has_interactive_work()
            .await
            .map_err(|e| e.to_string())?
    {
        return Ok(false);
    }
    let now_ms = chat_core::clock::now_ms();
    if last_prune.is_none_or(|at| at.elapsed() >= Duration::from_secs(60)) {
        inbox
            .clear_chat_waits(
                now_ms,
                config.attention.continuation_enabled
                    && config.budget.proactive_cloud_calls_per_day > 0,
            )
            .await
            .map_err(|e| e.to_string())?;
        inbox
            .prune_self_activity(now_ms)
            .await
            .map_err(|e| e.to_string())?;
        inbox
            .trim_intents(now_ms)
            .await
            .map_err(|e| e.to_string())?;
        *last_prune = Some(Instant::now());
        if let Some(ws) = workspace
            && last_download_prune.is_none_or(|at| at.elapsed() >= Duration::from_secs(600))
        {
            *last_download_prune = Some(Instant::now());
            let ws = ws.clone();
            let ttl = Duration::from_secs(config.tools.web_download_ttl_hours.saturating_mul(3600));
            match tokio::task::spawn_blocking(move || ws.prune_downloads(ttl)).await {
                Ok(Ok(removed)) if removed > 0 => {
                    tracing::info!(event = "workspace.downloads_pruned", removed);
                }
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    tracing::warn!(event = "workspace.downloads_prune_failed", %error);
                }
                Err(error) => {
                    tracing::warn!(event = "workspace.downloads_prune_failed", %error);
                }
            }
        }
        let zone = &config.social_contact.timezone;
        if let Some(driver) = driver
            && inbox
                .routine()
                .await
                .is_ok_and(|(_, r)| r.enabled && r.autonomous)
            && let Some(mut request) = inbox
                .claim_planning(now_ms, zone, &chat_core::clock::utc_day(now_ms), &config.budget)
                .await
                .map_err(|e| e.to_string())?
        {
            match inbox
                .planning_context(
                    &request,
                    now_ms,
                    zone,
                    config.memory.cross_conversation_search,
                )
                .await
            {
                Ok(signals) => request.input["signals"] = signals,
                Err(e) => tracing::warn!(event = "schedule.signals_unavailable", error = %e),
            }
            let choices = driver.plan_day(&request.input).await.unwrap_or_default();
            let applied = inbox
                .complete_planning(
                    request,
                    choices,
                    chat_core::clock::now_ms(),
                    zone,
                )
                .await
                .map_err(|e| e.to_string())?;
            tracing::info!(event = "schedule.planned", applied);
        }
    }
    let worked = inbox
        .run_local_maintenance(now_ms)
        .await
        .map_err(|e| e.to_string())?;
    if config.memory.semantic_calls_per_day == 0
        || config.model.name.trim().is_empty()
        || !inbox
            .semantic_work_due(now_ms)
            .await
            .map_err(|e| e.to_string())?
    {
        return Ok(worked);
    }
    let Some(driver) = driver else {
        // Model setup failures are reported on reload. Local maintenance still runs.
        return Ok(worked);
    };
    let day = chat_core::clock::utc_day(now_ms);
    if let Some(claim) = inbox
        .claim_semantic_memory(
            now_ms,
            &day,
            &config.budget,
            config.memory.semantic_calls_per_day,
        )
        .await
        .map_err(|e| e.to_string())?
    {
        let result = driver.consolidate_memory(&claim).await;
        let finished = chat_core::clock::now_ms();
        inbox
            .complete_consolidation(claim, finished, result)
            .await
            .map_err(|e| e.to_string())?;
        return Ok(true);
    }
    Ok(worked)
}
