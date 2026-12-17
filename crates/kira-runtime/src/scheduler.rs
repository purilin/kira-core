use crate::proactive::check_contacts;
use kira_capabilities::{
    ai::runtime::Models,
    tools::ToolRuntime,
};
use chat_core::{
    config::Config,
    inbox::Inbox,
    turn::{TurnOutcome, run_with_catalog},
};
use kira_capabilities::ai::ChatDriver;
use std::time::Duration;
use tokio::time::{Instant, sleep};

pub async fn run_turns(inbox: &Inbox, tools: &ToolRuntime, mut models: Models, lane: usize) {
    let mut last_proactive = Instant::now();
    let mut last_social_check = last_proactive;
    let mut retry_delay = 1;
    loop {
        let active = models.borrow_and_update().clone();
        let config = &active.config;
        if lane >= config.turn.parallel_conversations {
            drop(active);
            if models.changed().await.is_err() {
                return;
            }
            continue;
        }
        if let Some(driver) = active.driver.as_deref() {
            match step(
                inbox,
                tools,
                config,
                driver,
                &mut last_proactive,
                &mut last_social_check,
                lane == 0,
            )
            .await
            {
                Ok(TurnOutcome::BudgetExhausted) => {
                    retry_delay = 1;
                    // Only the total cap stops interactive work. Don't rebuild
                    // history every 250 ms while all model calls are blocked.
                    let now_ms = chat_core::clock::now_ms();
                    if matches!(
                        inbox
                            .total_budget_spent(&chat_core::clock::utc_day(now_ms), &config.budget)
                            .await,
                        Ok(true)
                    ) {
                        let until_reset = 86_400 - (now_ms / 1_000).rem_euclid(86_400);
                        tokio::select! {
                            _ = sleep(Duration::from_secs(until_reset.min(60) as u64)) => {},
                            changed = models.changed() => if changed.is_err() { return; },
                        }
                        continue;
                    }
                }
                Ok(TurnOutcome::Idle) => {
                    retry_delay = 1;
                }
                Ok(_) => {
                    // The turn and contact paths already log their committed outcomes with IDs.
                    retry_delay = 1;
                    continue;
                }
                Err(reason) => {
                    let provider_backoff = is_provider_backoff(&reason);
                    let wait = if provider_backoff { retry_delay } else { 1 };
                    tracing::warn!(event = "turn.failed", %reason, retry_delay = wait);
                    tokio::select! {
                        _ = sleep(Duration::from_secs(wait)) => {},
                        changed = models.changed() => {
                            if changed.is_err() { return; }
                            retry_delay = 1;
                            continue;
                        },
                    }
                    retry_delay = next_retry_delay(retry_delay, provider_backoff);
                    continue;
                }
            }
        } else {
            drop(active);
            if models.changed().await.is_err() {
                return;
            }
            continue;
        }
        let reassess = if inbox.has_interactive_work().await.unwrap_or(true) {
            Duration::from_millis(250)
        } else if (lane == 0 && config.budget.proactive_cloud_calls_per_day > 0)
            || inbox.has_pending_inputs().await.unwrap_or(true)
        {
            Duration::from_secs(1)
        } else {
            // Publish and receipt notifications wake this immediately. Keep
            // a fallback for coalesced notifications from concurrent rooms.
            Duration::from_secs(5)
        };
        tokio::select! {
            _ = inbox.wait_for_turn() => {},
            changed = models.changed() => if changed.is_err() { return; },
            _ = sleep(reassess) => {},
        }
    }
}

async fn step(
    inbox: &Inbox,
    tools: &ToolRuntime,
    config: &Config,
    driver: &ChatDriver,
    last_proactive: &mut Instant,
    last_social_check: &mut Instant,
    background: bool,
) -> Result<TurnOutcome, String> {
    let interval = Duration::from_secs(config.attention.background_check_interval_secs);
    let proactive_due = background && last_proactive.elapsed() >= interval;
    if proactive_due {
        *last_proactive = Instant::now();
    }
    let day = chat_core::clock::utc_today();
    let contact_due = background && config.budget.proactive_cloud_calls_per_day > 0;
    let first = contact_due
        && proactive_due
        && !inbox
            .has_interactive_work()
            .await
            .map_err(|e| e.to_string())?;
    if first {
        let result = check_contacts(inbox, tools, config, driver, last_social_check).await?;
        if result != TurnOutcome::Idle {
            return Ok(result);
        }
    }
    let observe = proactive_due
        && allow_observation(inbox, config, interval).await
        && inbox
            .observation_available(
                &day,
                config.attention.group_observation_calls_per_day,
                &config.budget,
            )
            .await
            .map_err(|e| e.to_string())?;
    let outcome = run_with_catalog(
        inbox,
        driver,
        &config.budget,
        (&config.turn, &config.attention),
        (&day, observe),
        tools,
        |action| tools.dispatch(action),
    )
    .await?;
    if contact_due && !first && outcome == TurnOutcome::Idle {
        return check_contacts(inbox, tools, config, driver, last_social_check).await;
    }
    Ok(outcome)
}

pub async fn current_mode(inbox: &Inbox, config: &Config) -> Option<chat_core::inbox::life::Mode> {
    let now = chat_core::clock::now_ms();
    inbox
        .life_now(now, &config.social_contact.timezone)
        .await
        .ok()
        .flatten()
        .map(|(day, clock)| day.mode(&clock))
}

async fn allow_observation(inbox: &Inbox, config: &Config, interval: Duration) -> bool {
    use chat_core::inbox::life::Mode;
    if config.attention.group_observation_calls_per_day == 0 {
        return false;
    }
    match current_mode(inbox, config).await {
        Some(Mode::Sleep) => false,
        Some(Mode::Focus) => (chat_core::clock::now_secs() as u64
            / interval.as_secs().max(1))
        .is_multiple_of(3),
        _ => true,
    }
}

fn is_provider_backoff(reason: &str) -> bool {
    reason.contains("HTTP 429")
        || reason.contains("HTTP 5")
        || reason.contains("timed out")
        || reason == "Rig provider request failed"
}

fn next_retry_delay(current: u64, provider_backoff: bool) -> u64 {
    if provider_backoff {
        (current * 2).min(30)
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_backoff_matches_transient_errors_only() {
        assert!(is_provider_backoff("Rig provider request failed (HTTP 429)"));
        assert!(is_provider_backoff("Rig provider request failed (HTTP 503)"));
        assert!(is_provider_backoff("model processing timed out"));
        assert!(is_provider_backoff("Rig provider request failed"));
        assert!(!is_provider_backoff("invalid_request"));
    }

    #[test]
    fn retry_delay_doubles_with_cap_and_resets_on_non_provider_errors() {
        assert_eq!(next_retry_delay(1, true), 2);
        assert_eq!(next_retry_delay(16, true), 30);
        assert_eq!(next_retry_delay(30, true), 30);
        assert_eq!(next_retry_delay(16, false), 1);
    }
}
