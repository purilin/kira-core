//! Translate completion state into one atomic inbox/outbox commit.
use super::*;
use crate::inbox::PendingEvent;
pub(super) struct Attempt<'a> {
    pub pending: &'a PendingEvent,
    pub batch: &'a [PendingEvent],
    pub step_no: usize,
    pub attempts: usize,
    pub refreshed: bool,
    pub proactive: bool,
    pub snapshot_seq: i64,
    pub timing: AttemptTiming,
    pub attention: &'a Attention,
}
pub(super) struct Sources<'a> {
    pub image_sources: &'a [ImageSource],
    pub memory_dependencies: &'a MemoryDependencies,
    pub contact_person: Option<&'a str>,
    pub presented_thought: Option<i64>,
}
impl Attempt<'_> {
    pub async fn apply(
        self,
        inbox: &Inbox,
        step: &ModelStep,
        decisions: &[ToolDecision<'_>],
        sources: Sources<'_>,
        continue_turn: bool,
        can_refresh: bool,
    ) -> Result<StepResult, String> {
        let Self {
            pending,
            batch,
            step_no,
            attempts,
            refreshed,
            proactive,
            snapshot_seq,
            timing,
            attention,
        } = self;
        let Sources {
            image_sources,
            memory_dependencies,
            contact_person,
            presented_thought,
        } = sources;
        inbox
            .finish_turn(
                pending,
                batch,
                step,
                decisions,
                StepCommit {
                    timing,
                    step_no: step_no as i64,
                    attempts,
                    can_refresh: can_refresh
                        && !matches!(
                            pending.event.conversation_options.delivery,
                            Some(crate::event::Delivery::Immediate)
                        ),
                    refreshed,
                    attention,
                    snapshot_seq,
                    proactive,
                    keep_focus: !proactive
                        && (pending.event.hint != crate::event::Hint::Background
                            || pending.event.conversation_options.conversation_kind
                                == Some(crate::event::ConversationKind::Direct)),
                    continue_turn,
                    provider_failure: None,
                    contact_person,
                    presented_thought: presented_thought
                        .filter(|_| step_no == 0 && !step.incomplete),
                    image_sources,
                    memory_dependencies,
                },
            )
            .await
            .map_err(|e| e.to_string())
    }
}
pub(super) async fn failure(
    inbox: &Inbox,
    attempt: Attempt<'_>,
    error: &str,
) -> Result<(), String> {
    let Attempt {
        pending,
        batch,
        step_no,
        attempts,
        refreshed,
        proactive,
        snapshot_seq,
        timing,
        attention,
    } = attempt;
    let reason = model_failure_reason(error);
    if step_no == 0 {
        inbox
            .finish_turn(
                pending,
                batch,
                &ModelStep::default(),
                &[],
                StepCommit {
                    timing,
                    step_no: step_no as i64,
                    attempts,
                    can_refresh: false,
                    refreshed,
                    attention,
                    snapshot_seq,
                    proactive,
                    keep_focus: false,
                    continue_turn: false,
                    provider_failure: Some(reason),
                    contact_person: None,
                    presented_thought: None,
                    image_sources: &[],
                    memory_dependencies: &MemoryDependencies::default(),
                },
            )
            .await
            .map_err(|e| e.to_string())?;
    } else {
        inbox
            .record_continuation_failure(pending.seq, attempts, step_no as i64, reason, timing)
            .await
            .map_err(|e| e.to_string())?;
    }

    Ok(())
}
fn model_failure_reason(error: &str) -> &'static str {
    if error.contains("timed out") || error.contains("HTTP 408") {
        "timeout"
    } else if error.contains("HTTP 429") {
        "rate_limited"
    } else if error.contains("HTTP 401") || error.contains("HTTP 403") {
        "authentication"
    } else if error.contains("HTTP 5") {
        "provider_unavailable"
    } else {
        "request_failed"
    }
}
