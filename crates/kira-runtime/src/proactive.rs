use kira_capabilities::tools::ToolRuntime;
use crate::scheduler::current_mode;
use chat_core::{config::Config, inbox::Inbox, turn::{CatalogProvider, TurnOutcome}};
use kira_capabilities::ai::ChatDriver;
use std::time::Duration;
use tokio::time::Instant;

/// Evaluates due follow-ups, chat-waits, and social contact routes, returning an executed turn if any.
pub async fn check_contacts(
    inbox: &Inbox,
    tools: &ToolRuntime,
    config: &Config,
    driver: &ChatDriver,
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
        if config.attention.continuation_enabled {
            for (anchor, scope) in inbox
                .due_chat_waits(now_ms)
                .await
                .map_err(|e| e.to_string())?
            {
                if current_mode(inbox, config).await == Some(chat_core::inbox::life::Mode::Sleep) {
                    return Ok(outcome);
                }
                if !tools.can_resume_chat(&scope).await {
                    continue;
                }
                let Some(_active) = inbox.start_contact(&scope).await else {
                    continue;
                };
                if let Some(claim) = inbox
                    .claim_chat_wait(anchor, now_ms, &day, &config.budget, &config.attention)
                    .await
                    .map_err(|e| e.to_string())?
                {
                    tracing::info!(event = "chat_wait.claimed", turn_id = claim.turn_id());
                    let caps = tools.reply_capabilities(&scope, &[]).await;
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
