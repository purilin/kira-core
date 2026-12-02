use crate::{
    attention::{Candidate, Decision, DefaultAttention},
    config::Budget,
    inbox::{Event, Inbox},
};
use std::future::Future;

pub trait ModelDriver {
    fn step(&self, event: &Event) -> impl Future<Output = Result<ModelStep, String>> + Send;

    fn step_with_context(
        &self,
        event: &Event,
        _recent: &[Event],
    ) -> impl Future<Output = Result<ModelStep, String>> + Send {
        self.step(event)
    }
}

#[derive(Default)]
pub struct ModelStep {
    pub text: String,
    pub reply: Option<String>,
    pub watch: Option<Watch>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum TurnOutcome {
    Idle,
    BudgetExhausted,
    Silent,
    ActionRecorded,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Watch {
    pub actor: String,
    pub seconds: u32,
}

#[derive(Debug, serde::Serialize)]
pub struct Action {
    pub action_id: i64,
    pub client_id: String,
    pub account: String,
    pub conversation: String,
    pub text: String,
}

pub enum ActionStatus {
    Succeeded,
    Rejected,
    Unknown,
}

impl ActionStatus {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Rejected => "rejected",
            Self::Unknown => "unknown",
        }
    }
}

pub async fn run_once(
    inbox: &Inbox,
    driver: &impl ModelDriver,
    budget: &Budget,
    day: &str,
    proactive_due: bool,
) -> Result<TurnOutcome, String> {
    run_with_dispatch(inbox, driver, budget, day, proactive_due, |_| async {
        ActionStatus::Rejected
    })
    .await
}

pub async fn run_with_dispatch<F, Fut>(
    inbox: &Inbox,
    driver: &impl ModelDriver,
    budget: &Budget,
    day: &str,
    proactive_due: bool,
    dispatch: F,
) -> Result<TurnOutcome, String>
where
    F: FnOnce(Action) -> Fut,
    Fut: Future<Output = ActionStatus>,
{
    let proactive_due = proactive_due && budget.proactive_cloud_calls_per_day > 0;
    let Some((pending, focused, watched)) = inbox
        .next_for_turn(proactive_due)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(TurnOutcome::Idle);
    };
    let decision = DefaultAttention::decide(
        Candidate {
            hint: pending.event.hint,
            watched,
            focused,
        },
        proactive_due,
    );
    if decision == Decision::Wait {
        return Ok(TurnOutcome::Idle);
    }
    if !inbox
        .reserve_cloud_call(day, decision == Decision::Proactive, budget)
        .await
        .map_err(|e| e.to_string())?
    {
        return Ok(TurnOutcome::BudgetExhausted);
    }
    let recent = inbox
        .recent_context(&pending)
        .await
        .map_err(|e| e.to_string())?;
    let step = driver.step_with_context(&pending.event, &recent).await?;
    let action = step
        .reply
        .filter(|text| !text.trim().is_empty() && text.len() <= 16384)
        .map(|text| Action {
            action_id: pending.seq,
            client_id: pending.client_id,
            account: pending.event.account,
            conversation: pending.event.conversation,
            text,
        });
    let watch = step.watch.filter(|watch| {
        !watch.actor.trim().is_empty()
            && watch.actor.len() <= 256
            && (1..=86400).contains(&watch.seconds)
    });
    inbox
        .finish_turn(
            pending.seq,
            step.input_tokens,
            step.output_tokens,
            action.as_ref(),
            decision == Decision::Direct,
            watch.as_ref(),
        )
        .await
        .map_err(|e| e.to_string())?;
    if let Some(action) = action {
        let id = action.action_id;
        let result = dispatch(action).await;
        inbox
            .record_action(id, result)
            .await
            .map_err(|e| e.to_string())?;
        return Ok(TurnOutcome::ActionRecorded);
    }
    Ok(TurnOutcome::Silent)
}
