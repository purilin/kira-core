//! One decision for a durably claimed, budgeted social contact opportunity.

use crate::{
    catalog::Scope,
    context::HistoryItem,
    inbox::{ContactClaim, HistoryQuery, Inbox, MemoryDependencies},
    model::{ModelDriver, ModelStep},
    turn::{Effect, TurnOutcome, builtin_effect},
};
use serde_json::Value;

/// Bounded, chronological entries from the contact's single conversation.
pub struct ContactRequest {
    pub history: Vec<Value>,
    pub thought: Option<String>,
    pub memory: Vec<HistoryItem>,
}

pub async fn run_contact(
    inbox: &Inbox,
    driver: &impl ModelDriver,
    claim: ContactClaim,
) -> Result<TurnOutcome, String> {
    let trigger = &claim.trigger;
    let scope = Scope {
        client_id: trigger.client_id.clone(),
        account: trigger.event.account.clone(),
        conversation: trigger.event.conversation.clone(),
    };
    let history = inbox
        .search_history_in_timezone(&scope, &HistoryQuery::default(), driver.timezone())
        .await
        .map_err(|error| error.to_string())?;
    let entries = history["entries"].as_array().cloned().unwrap_or_default();
    let now = jiff::Timestamp::now().as_millisecond();
    let mut dependencies = MemoryDependencies {
        admin_revision: inbox
            .admin_memory_revision()
            .await
            .map_err(|error| error.to_string())?,
        ..Default::default()
    };
    let mut memory = inbox
        .recent_observations(&scope, trigger.seq, now, &mut dependencies)
        .await
        .map_err(|error| error.to_string())?;
    if let Some(actor) = inbox
        .contact_memory_actor(&scope, trigger.seq)
        .await
        .map_err(|error| error.to_string())?
    {
        memory.extend(
            inbox
                .private_memory_context(&scope, &actor, now, &mut dependencies)
                .await
                .map_err(|error| error.to_string())?,
        );
    }
    let request = ContactRequest {
        history: entries.into_iter().rev().collect(),
        thought: claim.thought,
        memory,
    };
    let result = driver.contact(&request).await;
    let step = result.as_ref().ok();
    let send = step.and_then(contact_send);
    let recorded = inbox
        .finish_contact(trigger, step, send, &dependencies)
        .await
        .map_err(|error| error.to_string())?;
    result?;
    Ok(if recorded {
        TurnOutcome::ActionRecorded
    } else {
        TurnOutcome::Silent
    })
}

fn contact_send(step: &ModelStep) -> Option<(&str, String)> {
    let text = step.text.trim();
    if !step.incomplete && step.calls.is_empty() && !text.is_empty() && text.len() <= 16384 {
        return Some(("contact-text", text.to_owned()));
    }
    let [call] = step.calls.as_slice() else {
        return None;
    };
    if step.incomplete || call.name != "message_send" {
        return None;
    }
    let id = call
        .id
        .as_deref()
        .filter(|id| !id.trim().is_empty() && id.len() <= 256)?;
    match builtin_effect(call) {
        Effect::Send(message) if message.parts.is_empty() && message.reply_to.is_none() => {
            Some((id, message.text))
        }
        _ => None,
    }
}
