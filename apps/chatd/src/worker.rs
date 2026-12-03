use crate::tool_runtime::ToolRuntime;
use chat_core::{
    config::Config,
    inbox::Inbox,
    turn::{CatalogProvider, TurnOutcome, run_with_catalog},
};
use rig_driver::RigDriver;
use std::time::Duration;
use tokio::{
    sync::watch,
    time::{Instant, sleep},
};

pub async fn run(inbox: Inbox, tools: ToolRuntime, settings: watch::Receiver<Config>) {
    let mut last_proactive = Instant::now();
    let mut last_social_check = last_proactive;
    loop {
        let config = settings.borrow().clone();
        if !config.model.name.trim().is_empty() {
            match step(
                &inbox,
                &tools,
                &config,
                &mut last_proactive,
                &mut last_social_check,
            )
            .await
            {
                Ok(TurnOutcome::Silent) => {
                    tracing::info!(event = "turn.finished", outcome = "silent")
                }
                Ok(TurnOutcome::ActionRecorded) => {
                    tracing::info!(event = "turn.finished", outcome = "action_recorded")
                }
                Ok(TurnOutcome::Idle | TurnOutcome::BudgetExhausted) => {}
                Err(reason) => {
                    tracing::warn!(event = "turn.failed", %reason, "turn deferred");
                    sleep(Duration::from_secs(30)).await;
                }
            }
        }
        sleep(Duration::from_millis(250)).await;
    }
}

async fn step(
    inbox: &Inbox,
    tools: &ToolRuntime,
    config: &Config,
    last_proactive: &mut Instant,
    last_social_check: &mut Instant,
) -> Result<TurnOutcome, String> {
    let driver = RigDriver::from_settings(&config.model)?
        .with_persona(&config.persona.system_prompt)
        .with_timezone(&config.social_contact.timezone);
    let interval = Duration::from_secs(config.attention.background_check_interval_secs);
    let proactive_due = last_proactive.elapsed() >= interval;
    if proactive_due {
        *last_proactive = Instant::now();
    }
    let day = time::OffsetDateTime::now_utc().date().to_string();
    let outcome = run_with_catalog(
        inbox,
        &driver,
        &config.budget,
        (&config.turn, &config.attention),
        (&day, proactive_due),
        tools,
        |action| tools.dispatch(action),
    )
    .await?;
    if outcome != TurnOutcome::Idle
        || last_social_check.elapsed() < interval
        || config.budget.proactive_cloud_calls_per_day == 0
    {
        return Ok(outcome);
    }
    *last_social_check = Instant::now();
    let mut routes = config.social_contact.routes.clone();
    if config.social_contact.uses_relationships() {
        let automatic = inbox
            .relationship_routes()
            .await
            .map_err(|e| e.to_string())?;
        routes.extend(
            automatic
                .into_iter()
                .filter(|route| config.social_contact.person(&route.scope).is_none()),
        );
    }
    for route in routes {
        if !tools.contact_available(&route.person, &route.scope).await {
            continue;
        }
        let now = time::OffsetDateTime::now_utc();
        let now_ms = (now.unix_timestamp_nanos() / 1_000_000) as i64;
        if let Some(claim) = inbox
            .claim_contact(
                &route.person,
                &route.scope,
                now_ms,
                &now.date().to_string(),
                &config.budget,
            )
            .await
            .map_err(|e| e.to_string())?
        {
            tracing::info!(event = "contact.claimed", turn_id = claim.turn_id());
            return chat_core::contact_turn::run_contact(inbox, &driver, claim).await;
        }
    }
    Ok(outcome)
}
