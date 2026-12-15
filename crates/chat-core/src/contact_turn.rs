//! One decision for a durably claimed, budgeted social contact opportunity.

use crate::inbox::chat_wait::{Check, Wait};
use crate::{
    catalog::{OfferedTool, Scope},
    context::HistoryItem,
    inbox::{ContactClaim, HistoryQuery, Inbox, MemoryDependencies},
    model::{ModelDriver, ModelStep},
    turn::{Effect, OutgoingMessage, ReplyCapabilities, ReplyOptions, TurnOutcome, builtin_effect},
};
use serde_json::{Value, json};

fn wait_schema(minutes: u32) -> Value {
    json!({"type":"object","description":format!("只在话题未尽时安排一次私下回看。默认等 {minutes} 分钟。对方先说话则取消。"),
        "properties":{"note":{"type":"string","maxLength":120,"description":"稍后想接着聊什么，简短记录，不发给对方"},
            "minutes":{"type":"integer","minimum":1,"maximum":60}},
        "required":["note"],"additionalProperties":false})
}

pub(crate) fn offer_wait(send: &mut OfferedTool, minutes: u32) {
    send.schema["properties"]["chat_wait"] = wait_schema(minutes);
}

/// Bounded, chronological entries from the contact's single conversation.
pub struct ContactRequest {
    pause: Option<Check>,
    pub history: Vec<Value>,
    pub thought: Option<String>,
    pub memory: Vec<HistoryItem>,
    pub replies: ReplyOptions,
}

impl ContactRequest {
    pub fn check_progress(&self) -> Option<(u32, u32)> {
        self.pause.map(|p| (p.number, p.limit))
    }

    pub fn tools(&self) -> Vec<OfferedTool> {
        let mut send = self.send_tool();
        if let Some(check) = self.pause.filter(|p| p.number < p.limit) {
            offer_wait(&mut send, check.minutes);
            return vec![
                send,
                OfferedTool {
                    name: "conversation_wait".into(),
                    description: "这次不发消息，稍后再考虑。单独调用。".into(),
                    schema: wait_schema(check.minutes),
                },
            ];
        }
        vec![send]
    }

    /// Only offer the single-message shape that contact_send can commit.
    pub fn send_tool(&self) -> OfferedTool {
        let mut send = OfferedTool {
            name: "message_send".into(),
            description: "向当前私聊主动发送一条消息，只调用一次。".into(),
            schema: serde_json::json!({"type":"object","properties":{"text":{"type":"string"}},
                "additionalProperties":false}),
        };
        self.replies.decorate(std::slice::from_mut(&mut send));
        if !self.replies.has_stickers() {
            send.schema["required"] = serde_json::json!(["text"]);
        }
        send
    }
}

pub async fn run_contact(
    inbox: &Inbox,
    driver: &impl ModelDriver,
    claim: ContactClaim,
) -> Result<TurnOutcome, String> {
    run_contact_with_media(inbox, driver, claim, ReplyCapabilities::default()).await
}

pub async fn run_contact_with_media(
    inbox: &Inbox,
    driver: &impl ModelDriver,
    claim: ContactClaim,
    caps: ReplyCapabilities,
) -> Result<TurnOutcome, String> {
    run_contact_with_context(inbox, driver, claim, caps, false).await
}

pub async fn run_contact_with_context(
    inbox: &Inbox,
    driver: &impl ModelDriver,
    claim: ContactClaim,
    caps: ReplyCapabilities,
    global_memory: bool,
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
        .matching_observations(
            &scope,
            trigger.seq,
            now,
            claim.thought.as_deref().unwrap_or_default(),
            &mut dependencies,
        )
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
    memory.extend(
        inbox
            .life_context(now, driver.timezone(), global_memory, &mut dependencies)
            .await,
    );
    let topic = claim
        .thought
        .as_deref()
        .or_else(|| entries.first()?.get("text")?.as_str())
        .unwrap_or_default();
    let replies = ReplyOptions::load(
        inbox,
        &scope,
        ReplyCapabilities {
            stickers: caps.stickers,
            ..Default::default()
        },
        topic,
        now,
    )
    .await;
    replies.context(&mut memory);
    let request = ContactRequest {
        pause: claim.pause,
        replies,
        history: entries.into_iter().rev().collect(),
        thought: claim.thought,
        memory,
    };
    let result = driver.contact(&request).await;
    let step = result.as_ref().ok();
    let send = step.and_then(|step| contact_send(step, &request.replies));
    let wait = request.pause.filter(|p| p.number < p.limit).and_then(|p| {
        let step = step.filter(|s| !s.incomplete)?;
        let [call] = step.calls.as_slice() else {
            return None;
        };
        if send.is_some() {
            Wait::from_send(call, p.minutes)
        } else if call.name == "conversation_wait" && step.text.trim().is_empty() {
            Wait::parse(call.arguments.as_ref()?, p.minutes)
        } else {
            None
        }
    });
    let outcome = inbox
        .finish_contact(trigger, step, send, wait, &dependencies)
        .await
        .map_err(|error| error.to_string())?;
    // TurnOutcome describes worker progress. The persisted outcome distinguishes
    // an empty decision from an interrupted, invalid or failed attempt.
    tracing::info!(event = %format_args!("contact.{outcome}"), turn_id = trigger.seq);
    result?;
    Ok(if outcome == "action_recorded" {
        TurnOutcome::ActionRecorded
    } else {
        TurnOutcome::Silent
    })
}

fn contact_send<'a>(
    step: &'a ModelStep,
    options: &ReplyOptions,
) -> Option<(&'a str, OutgoingMessage)> {
    let text = step.text.trim();
    if !step.incomplete && step.calls.is_empty() && !text.is_empty() && text.len() <= 16384 {
        return Some((
            "contact-text",
            OutgoingMessage {
                text: text.to_owned(),
                parts: vec![],
                reply_to: None,
                sticker_id: None,
                voice: false,
                voice_script: None,
            },
        ));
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
        Effect::Send(mut message) if message.parts.is_empty() && message.reply_to.is_none() => {
            options.check(&mut message).then_some((id, message))
        }
        _ => None,
    }
}
