use crate::{model_credentials::GoogleAuth, tool_runtime::ToolRuntime};
use chat_core::{
    config::Config,
    inbox::Inbox,
    turn::{CatalogProvider, TurnOutcome, run_outbox_once, run_with_catalog},
};
use rig_driver::RigDriver;
use std::time::Duration;
use tokio::{
    sync::watch,
    time::{Instant, sleep},
};

pub async fn run(
    inbox: Inbox,
    tools: ToolRuntime,
    settings: watch::Receiver<Config>,
    google_auth: watch::Receiver<GoogleAuth>,
) {
    tokio::join!(
        futures_util::future::join_all(
            (0..chat_core::config::MAX_PARALLEL_CONVERSATIONS).map(|lane| run_turns(
                &inbox,
                &tools,
                settings.clone(),
                google_auth.clone(),
                lane
            ))
        ),
        dispatch(&inbox, &tools, settings.clone()),
        dispatch(&inbox, &tools, settings.clone()),
        dispatch(&inbox, &tools, settings.clone()),
        dispatch(&inbox, &tools, settings.clone()),
        recover_claims(&inbox),
        tools.run_intents(settings.clone(), google_auth.clone()),
        maintain(&inbox, settings.clone(), google_auth.clone()),
    );
}

async fn recover_claims(inbox: &Inbox) {
    loop {
        if let Err(reason) = inbox.expire_action_claims().await {
            tracing::warn!(event = "outbox.recovery_failed", %reason);
        }
        sleep(Duration::from_secs(5)).await;
    }
}

async fn maintain(
    inbox: &Inbox,
    mut settings: watch::Receiver<Config>,
    google_auth: watch::Receiver<GoogleAuth>,
) {
    let mut last_prune = None;
    let mut delay = 2;
    loop {
        tokio::select! {
            _ = sleep(Duration::from_secs(delay)) => {},
            change = settings.changed() => if change.is_err() { return; },
        }
        let config = settings.borrow_and_update().clone();
        let key = google_auth.borrow().clone();
        delay = match maintain_once(inbox, &config, key, &mut last_prune).await {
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
    auth: GoogleAuth,
    last_prune: &mut Option<Instant>,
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
    let now = time::OffsetDateTime::now_utc();
    let now_ms = (now.unix_timestamp_nanos() / 1_000_000) as i64;
    if last_prune.is_none_or(|at| at.elapsed() >= Duration::from_secs(60)) {
        inbox
            .prune_self_activity(now_ms)
            .await
            .map_err(|e| e.to_string())?;
        inbox
            .trim_intents(now_ms)
            .await
            .map_err(|e| e.to_string())?;
        *last_prune = Some(Instant::now());
        let zone = &config.social_contact.timezone;
        if !config.model.name.trim().is_empty()
            && inbox
                .routine()
                .await
                .is_ok_and(|(_, r)| r.enabled && r.autonomous)
            && let Ok(driver) =
                RigDriver::from_settings_with_google_auth(&config.model, auth.clone())
            && let Some(mut request) = inbox
                .claim_planning(now_ms, zone, &now.date().to_string(), &config.budget)
                .await
                .map_err(|e| e.to_string())?
        {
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
                    Err(e) => tracing::warn!(event="schedule.signals_unavailable",error=%e),
                }
            }
            let choices = driver
                .with_persona(&config.persona.system_prompt)
                .plan_day(&request.input)
                .await
                .unwrap_or_default();
            let applied = inbox
                .complete_planning(
                    request,
                    choices,
                    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64,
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
    let Ok(driver) = RigDriver::from_settings_with_google_auth(&config.model, auth) else {
        // The turn worker reports model setup errors. Local maintenance still runs.
        return Ok(worked);
    };
    let day = now.date().to_string();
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
        let finished = (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64;
        inbox
            .complete_consolidation(claim, finished, result)
            .await
            .map_err(|e| e.to_string())?;
        return Ok(true);
    }
    Ok(worked)
}

async fn dispatch(inbox: &Inbox, tools: &ToolRuntime, mut settings: watch::Receiver<Config>) {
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

async fn run_turns(
    inbox: &Inbox,
    tools: &ToolRuntime,
    mut settings: watch::Receiver<Config>,
    mut google_auth: watch::Receiver<GoogleAuth>,
    lane: usize,
) {
    let mut last_proactive = Instant::now();
    let mut last_social_check = last_proactive;
    let mut cache = None;
    let mut driver: Option<RigDriver> = None;
    let mut retry_delay = 1;
    loop {
        let config = settings.borrow_and_update().clone();
        if lane >= config.turn.parallel_conversations {
            if settings.changed().await.is_err() {
                return;
            }
            continue;
        }
        let saved_auth = google_auth.borrow_and_update().clone();
        if !config.model.name.trim().is_empty() {
            let persona = &config.persona.system_prompt;
            let timezone = &config.social_contact.timezone;
            let auth = if config.model.provider == "google_acp" {
                saved_auth
            } else {
                None
            };
            let inputs = (
                config.model.clone(),
                persona.clone(),
                timezone.clone(),
                auth,
            );
            if cache.as_ref() != Some(&inputs) {
                driver =
                    match RigDriver::from_settings_with_google_auth(&inputs.0, inputs.3.clone()) {
                        Ok(driver) => Some(driver.with_persona(persona).with_timezone(timezone)),
                        Err(reason) => {
                            tracing::warn!(event = "model.configuration_failed", %reason);
                            None
                        }
                    };
                cache = Some(inputs);
                retry_delay = 1;
            }
            if let Some(driver) = driver.as_ref() {
                match step(
                    inbox,
                    tools,
                    &config,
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
                        let now = time::OffsetDateTime::now_utc();
                        if matches!(
                            inbox
                                .total_budget_spent(&now.date().to_string(), &config.budget)
                                .await,
                            Ok(true)
                        ) {
                            let until_reset = 86_400 - now.unix_timestamp().rem_euclid(86_400);
                            tokio::select! {
                                _ = sleep(Duration::from_secs(until_reset.min(60) as u64)) => {},
                                changed = settings.changed() => if changed.is_err() {return;},
                                _ = google_auth.changed() => {},
                            }
                            continue;
                        }
                    }
                    Ok(TurnOutcome::Idle) => {
                        retry_delay = 1;
                    }
                    Ok(outcome) => {
                        tracing::info!(event = "turn.finished", ?outcome);
                        retry_delay = 1;
                        continue;
                    }
                    Err(reason) => {
                        let provider_backoff = reason.contains("HTTP 429")
                            || reason.contains("HTTP 5")
                            || reason.contains("timed out")
                            || reason == "Rig provider request failed";
                        let wait = if provider_backoff { retry_delay } else { 1 };
                        tracing::warn!(event = "turn.failed", %reason, retry_delay = wait);
                        tokio::select! {
                            _ = sleep(Duration::from_secs(wait)) => {},
                            _ = settings.changed() => {},
                            _ = google_auth.changed() => {},
                        }
                        retry_delay = if provider_backoff {
                            (retry_delay * 2).min(30)
                        } else {
                            1
                        };
                        continue;
                    }
                }
            }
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
            _ = google_auth.changed() => {},
            _ = settings.changed() => {},
            _ = sleep(reassess) => {},
        }
    }
}

async fn step(
    inbox: &Inbox,
    tools: &ToolRuntime,
    config: &Config,
    driver: &RigDriver,
    last_proactive: &mut Instant,
    last_social_check: &mut Instant,
    background: bool,
) -> Result<TurnOutcome, String> {
    let interval = Duration::from_secs(config.attention.background_check_interval_secs);
    let proactive_due = background && last_proactive.elapsed() >= interval;
    if proactive_due {
        *last_proactive = Instant::now();
    }
    let day = time::OffsetDateTime::now_utc().date().to_string();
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

async fn current_mode(inbox: &Inbox, config: &Config) -> Option<chat_core::inbox::life::Mode> {
    let now = (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64;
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
        Some(Mode::Focus) => (time::OffsetDateTime::now_utc().unix_timestamp() as u64
            / interval.as_secs().max(1))
        .is_multiple_of(3),
        _ => true,
    }
}

async fn check_contacts(
    inbox: &Inbox,
    tools: &ToolRuntime,
    config: &Config,
    driver: &RigDriver,
    last_social_check: &mut Instant,
) -> Result<TurnOutcome, String> {
    let outcome = TurnOutcome::Idle;
    let day = time::OffsetDateTime::now_utc().date().to_string();
    let now = time::OffsetDateTime::now_utc();
    let now_ms = (now.unix_timestamp_nanos() / 1_000_000) as i64;
    if config.social_contact.allows_time(now_ms) {
        for follow in inbox
            .due_follow_ups(now_ms)
            .await
            .map_err(|e| e.to_string())?
        {
            if !tools
                .contact_available(&format!("followup:{}", follow.id), &follow.scope)
                .await
            {
                continue;
            }
            let Some(_active) = inbox.start_contact(&follow.scope).await else {
                continue;
            };
            if let Some(claim) = inbox
                .claim_follow_up(follow.id, now_ms, &day, &config.budget)
                .await
                .map_err(|e| e.to_string())?
            {
                tracing::info!(
                    event = "follow_up.claimed",
                    id = follow.id,
                    turn_id = claim.turn_id()
                );
                let caps = tools.reply_capabilities(&follow.scope, &[]).await;
                return chat_core::contact_turn::run_contact_with_context(
                    inbox,
                    driver,
                    claim,
                    caps,
                    config.memory.cross_conversation_search,
                )
                .await;
            }
        }
    }
    if last_social_check.elapsed() < Duration::from_secs(300) {
        return Ok(outcome);
    }
    *last_social_check = Instant::now();
    if current_mode(inbox, config).await == Some(chat_core::inbox::life::Mode::Sleep) {
        return Ok(outcome);
    }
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
        let Some(_active) = inbox.start_contact(&route.scope).await else {
            continue;
        };
        if let Some(claim) = inbox
            .claim_contact_with_pace(
                &route.person,
                &route.scope,
                now_ms,
                &now.date().to_string(),
                &config.budget,
                config.social_contact.pace,
            )
            .await
            .map_err(|e| e.to_string())?
        {
            tracing::info!(event = "contact.claimed", turn_id = claim.turn_id());
            let caps = tools.reply_capabilities(&route.scope, &[]).await;
            return chat_core::contact_turn::run_contact_with_context(
                inbox,
                driver,
                claim,
                caps,
                config.memory.cross_conversation_search,
            )
            .await;
        }
    }
    Ok(outcome)
}
