mod commit;
mod decision;
mod menu;
mod prepare;
pub(crate) use decision::builtin_effect;
mod reply;
mod tools;
mod voice;
pub use reply::{ReplyCapabilities, ReplyOptions};
pub use voice::MAX_VOICE_CHARS;

use crate::{
    attention::{Decision, DefaultAttention},
    catalog::{Catalog, CatalogTool, Scope, matches_schema, offer_tools},
    config::{Attention, Budget, Turn},
    context::{HistoryItem, TurnContext},
    inbox::{Continuation, Inbox, MemoryDependencies, StepResult},
    media::{EagerSelection, ImageRequest, ImageSource, ImageStatus, OpenImages, parse_image_id},
    model::{ModelRequest, ToolExchange, context_metadata},
    platform_api,
};
// Compatibility with drivers that import the model contract from turn.
pub use crate::model::{ModelDriver, ModelStep, RequestedCall};
use serde_json::{Value, json};
use std::{collections::HashMap, future::Future};

#[derive(Clone, Copy)]
pub(crate) struct ReadRoute {
    pub reason: &'static str,
    pub delivery: &'static str,
}

#[derive(Clone, Copy)]
pub(crate) struct AttemptTiming {
    pub started_ms: i64,
    pub route: Option<ReadRoute>,
}

pub(crate) struct StepCommit<'a> {
    pub timing: AttemptTiming,
    pub image_sources: &'a [ImageSource],
    pub memory_dependencies: &'a MemoryDependencies,
    pub step_no: i64,
    pub attempts: usize,
    pub can_refresh: bool,
    pub refreshed: bool,
    pub attention: &'a Attention,
    pub snapshot_seq: i64,
    pub proactive: bool,
    pub keep_focus: bool,
    pub continue_turn: bool,
    pub provider_failure: Option<&'static str>,
    pub contact_person: Option<&'a str>,
    pub presented_thought: Option<i64>,
}

pub(crate) struct ToolDecision<'a> {
    pub request: &'a RequestedCall,
    pub effect: Effect,
}

pub(crate) enum Effect {
    Send(OutgoingMessage),
    External(Box<(CatalogTool, Value)>),
    Found(Value),
    Failed(&'static str),
    FailedWith(&'static str, Value),
    Watch(Watch),
    Focus { target: Scope, seconds: u32 },
    Activity(crate::inbox::life::Change, String, bool),
    Disengage,
    Remember { thought: String, hours: u32 },
    Preference(ContactPreference),
    Relationship { reason: String, invited: bool },
    Memory(crate::inbox::MemoryProposal),
    FollowUp(crate::inbox::FollowUpIntent),
    FollowUpClose(i64),
    Skip(&'static str),
}

impl Effect {
    pub(crate) fn status(&self) -> &'static str {
        match self {
            Self::Send(_) | Self::External(_) => "pending",
            Self::Found(_) => "succeeded",
            Self::Failed(code) | Self::FailedWith(code, _) => code,
            Self::Watch(_)
            | Self::Focus { .. }
            | Self::Activity(..)
            | Self::Disengage
            | Self::Remember { .. }
            | Self::Preference(_)
            | Self::Relationship { .. }
            | Self::Memory(_)
            | Self::FollowUp(_)
            | Self::FollowUpClose(_) => "succeeded",
            Self::Skip(reason) => reason,
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ContactPreference {
    Mute,
    Resume,
    Snooze { hours: u32 },
    LessOften,
    MoreOften,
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
    pub event_kind: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FocusRequest {
    #[serde(default)]
    query: String,
    target: Option<Scope>,
    seconds: u32,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OutgoingMessage {
    #[serde(default)]
    pub(crate) text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) sticker_id: Option<i64>,
    #[serde(default)]
    pub(crate) voice: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) voice_script: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) parts: Vec<MessagePart>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reply_to: Option<String>,
}

pub use kira_protocol::MessagePart;

// Measure encoded JSON, including escaping and multibyte UTF-8, without
// allocating a second copy. Stop serializing at the first over-limit chunk.
fn json_size_exceeds(args: &Value, max: usize) -> bool {
    struct Remaining(usize);
    impl std::io::Write for Remaining {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self
                .0
                .checked_sub(bytes.len())
                .ok_or(std::io::ErrorKind::WriteZero)?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    serde_json::to_writer(Remaining(max), args).is_err()
}

#[test]
fn json_size_counts_wire_bytes_and_escapes() {
    for data in [
        json!({ "text": "猫\n\"\t" }),
        json!([null, true, 1.23]),
        json!("a".repeat(25000)),
    ] {
        let n = data.to_string().len();
        assert!(!json_size_exceeds(&data, n));
        assert!(json_size_exceeds(&data, n - 1));
    }
}

impl OutgoingMessage {
    fn from_call(args: &Value) -> Option<Self> {
        if json_size_exceeds(args, 24 * 1024) {
            return None;
        }
        // Optional presentation hints must never eat an otherwise valid text reply.
        let mut args = args.clone();
        let fields = args.as_object_mut()?;
        fields.remove("chat_wait"); // Private scheduling metadata, never sent to adapters.
        if !fields.get("sticker_id").is_some_and(Value::is_i64) {
            fields.remove("sticker_id");
        }
        if !fields.get("voice").is_some_and(Value::is_boolean) {
            fields.remove("voice");
        }
        if !fields.get("voice_script").is_some_and(Value::is_string) {
            fields.remove("voice_script");
        }
        let mut message: Self = serde_json::from_value(args).ok()?;
        if message.parts.len() > 32
            || message
                .reply_to
                .as_ref()
                .is_some_and(|id| !valid_reference(id))
        {
            return None;
        }
        if !message.parts.is_empty() {
            if !message.text.is_empty() {
                return None;
            }
            for part in &message.parts {
                match part {
                    MessagePart::Text { text } => message.text.push_str(text),
                    MessagePart::Mention { actor } if valid_reference(actor) => {
                        message.text.push('@');
                        message.text.push_str(actor);
                    }
                    MessagePart::Mention { .. } => return None,
                }
            }
        }
        ((!message.text.trim().is_empty() || message.sticker_id.is_some())
            && message.text.len() <= 16384)
            .then_some(message)
    }
}

fn valid_reference(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Action {
    pub action_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority: Option<crate::permissions::ActionAuthorization>,
    pub client_id: String,
    pub account: String,
    pub conversation: String,
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sticker_id: Option<i64>,
    #[serde(default)]
    pub voice: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_script: Option<String>,
    #[serde(default)]
    pub parts: Vec<MessagePart>,
    #[serde(default)]
    pub reply_to: Option<String>,
    #[serde(default)]
    pub tool: Option<String>,
    #[serde(default)]
    pub arguments: Option<Value>,
    #[serde(default)]
    pub origin: Option<Scope>,
    #[serde(default)]
    pub effect: Option<crate::catalog::EffectKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_ref: Option<String>,
}

impl Action {
    pub fn target(&self) -> Scope {
        Scope {
            client_id: self.client_id.clone(),
            account: self.account.clone(),
            conversation: self.conversation.clone(),
        }
    }
}

pub enum ActionStatus {
    Succeeded,
    SucceededWith(Value),
    Rejected,
    RejectedWith(Value),
    Unknown,
    /// A host task will record the final result asynchronously.
    Deferred,
}

impl ActionStatus {
    pub const MAX_RESULT_BYTES: usize = 16 * 1024;

    pub fn checked_output(data: Value, schema: &Value) -> Self {
        if data.to_string().len() > Self::MAX_RESULT_BYTES || !matches_schema(&data, schema) {
            return Self::RejectedWith(json!({"code":"invalid_result"}));
        }
        Self::SucceededWith(data)
    }

    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::Succeeded | Self::SucceededWith(_) => "succeeded",
            Self::Rejected | Self::RejectedWith(_) => "rejected",
            Self::Unknown => "unknown",
            Self::Deferred => "in_flight",
        }
    }

    pub(crate) fn data(&self) -> Option<&Value> {
        match self {
            Self::SucceededWith(value) | Self::RejectedWith(value) => Some(value),
            _ => None,
        }
    }
}

pub trait CatalogProvider {
    fn reply_capabilities(
        &self,
        _scope: &Scope,
        _events: &[crate::event::Event],
    ) -> impl Future<Output = ReplyCapabilities> + Send {
        std::future::ready(ReplyCapabilities::default())
    }
    fn processing(
        &self,
        _scope: &Scope,
        _external_id: &str,
        _active: bool,
    ) -> impl Future<Output = ()> + Send {
        std::future::ready(())
    }
    /// Optional, metadata-only notification after a committed turn. This is
    /// independent of message delivery receipts and the transient typing signal.
    fn turn_status(&self, _scope: &Scope, _turn_id: i64) -> impl Future<Output = ()> + Send {
        std::future::ready(())
    }
    fn independent_outbox(&self) -> bool {
        false
    }
    fn contact_person(&self, _scope: &Scope) -> Option<String> {
        None
    }
    fn daily_life(&self) -> bool {
        false
    }
    fn timezone(&self) -> String {
        "system".into()
    }
    fn relationship_person(&self, _scope: &Scope, _actor: &str) -> Option<String> {
        None
    }
    fn contact_available(
        &self,
        _person: &str,
        _scope: &Scope,
    ) -> impl Future<Output = bool> + Send {
        std::future::ready(false)
    }

    fn for_scope(&self, _scope: &Scope) -> impl Future<Output = Result<Catalog, String>> + Send;
    fn for_turn(
        &self,
        scope: &Scope,
        _events: &[crate::event::Event],
    ) -> impl Future<Output = Result<Catalog, String>> + Send {
        self.for_scope(scope)
    }
    fn permits_builtin(
        &self,
        _scope: &Scope,
        _events: &[crate::event::Event],
        _tool: &str,
    ) -> impl Future<Output = bool> + Send {
        std::future::ready(true)
    }
    /// Tools sharing the same core.role check may be authorized together for this batch.
    fn permitted_internal(
        &self,
        scope: &Scope,
        events: &[crate::event::Event],
        names: &[&str],
    ) -> impl Future<Output = Vec<String>> + Send {
        let checks = names
            .iter()
            .map(|name| {
                let check = self.permits_builtin(scope, events, name);
                async move { check.await.then(|| (*name).to_owned()) }
            })
            .collect::<Vec<_>>();
        async move {
            let mut allowed = Vec::new();
            for check in checks {
                if let Some(name) = check.await {
                    allowed.push(name);
                }
            }
            allowed
        }
    }
    fn filter_results(
        &self,
        _turn_id: i64,
        _step: i64,
        _results: &mut [Value],
    ) -> impl Future<Output = ()> + Send {
        std::future::ready(())
    }
    fn extend_context(&self, _scope: &Scope) -> Vec<HistoryItem> {
        Vec::new()
    }
    fn platform_context(
        &self,
        _scope: &Scope,
        _kind: Option<crate::event::ConversationKind>,
    ) -> impl Future<Output = Option<HistoryItem>> + Send {
        std::future::ready(None)
    }
    fn fetch_image(
        &self,
        _request: &ImageRequest,
    ) -> impl Future<Output = Result<Vec<u8>, ImageStatus>> + Send {
        std::future::ready(Err(ImageStatus::Unavailable))
    }
    fn open_image(
        &self,
        request: &ImageRequest,
    ) -> impl Future<Output = Result<Vec<u8>, ImageStatus>> + Send {
        self.fetch_image(request)
    }
    fn after_tool(&self, _id: i64, _result: &ActionStatus) {}
    fn finished(&self, _scope: &Scope, _turn_id: i64, _outcome: &TurnOutcome) {}
}

impl CatalogProvider for Catalog {
    async fn for_scope(&self, _scope: &Scope) -> Result<Catalog, String> {
        Ok(self.clone())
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
    F: FnMut(Action) -> Fut,
    Fut: Future<Output = ActionStatus>,
{
    run_configured(
        inbox,
        driver,
        budget,
        (&Turn::default(), &Attention::default()),
        day,
        proactive_due,
        dispatch,
    )
    .await
}

pub async fn run_configured<F, Fut>(
    inbox: &Inbox,
    driver: &impl ModelDriver,
    budget: &Budget,
    settings: (&Turn, &Attention),
    day: &str,
    proactive_due: bool,
    dispatch: F,
) -> Result<TurnOutcome, String>
where
    F: FnMut(Action) -> Fut,
    Fut: Future<Output = ActionStatus>,
{
    run_with_catalog(
        inbox,
        driver,
        budget,
        settings,
        (day, proactive_due),
        &Catalog::default(),
        dispatch,
    )
    .await
}

pub async fn run_with_catalog<F, Fut>(
    inbox: &Inbox,
    driver: &impl ModelDriver,
    budget: &Budget,
    settings: (&Turn, &Attention),
    schedule: (&str, bool),
    catalog_for: &impl CatalogProvider,
    mut dispatch: F,
) -> Result<TurnOutcome, String>
where
    F: FnMut(Action) -> Fut,
    Fut: Future<Output = ActionStatus>,
{
    let (day, proactive_due) = schedule;
    if !catalog_for.independent_outbox()
        && drain_outbox(inbox, catalog_for, settings.1, &mut dispatch).await?
    {
        return Ok(TurnOutcome::ActionRecorded);
    }
    let selection_guard = inbox.select_room().await;
    let mut route = None;
    let mut turn = if let Some(active) = inbox
        .continuation(None, settings.1)
        .await
        .map_err(|e| e.to_string())?
    {
        active
    } else {
        let proactive_due = proactive_due && budget.proactive_cloud_calls_per_day > 0;
        let Some(selected) = inbox
            .next_for_turn(proactive_due, settings.1)
            .await
            .map_err(|e| e.to_string())?
        else {
            return Ok(TurnOutcome::Idle);
        };
        let decision = DefaultAttention::decide(selected.candidate, proactive_due);
        if decision == Decision::Wait {
            return Ok(TurnOutcome::Idle);
        }
        route = Some(ReadRoute {
            reason: selected.candidate.reason(selected.trigger.event.hint),
            delivery: if selected.batchable {
                "conversational"
            } else {
                "immediate"
            },
        });
        Continuation {
            trigger: selected.trigger,
            batch: selected.entries,
            proactive: decision == Decision::Proactive,
            exchanges: Vec::new(),
            attempts: 0,
            has_actions: false,
            committed_inputs: 0,
            refreshed: false,
            snapshot_seq: selected.snapshot_seq,
        }
    };
    let scope = Scope {
        client_id: turn.trigger.client_id.clone(),
        account: turn.trigger.event.account.clone(),
        conversation: turn.trigger.event.conversation.clone(),
    };
    let Some(_active) = inbox.start_selected(scope.clone()) else {
        return Ok(TurnOutcome::Idle);
    };
    drop(selection_guard);
    let mut opened = OpenImages::default();
    let config = RunConfig {
        route,
        day,
        budget,
        turn: settings.0,
        attention: settings.1,
    };
    loop {
        let id = turn.trigger.seq;
        let result = run_batch(
            inbox,
            driver,
            &config,
            catalog_for,
            &mut opened,
            &mut dispatch,
            turn,
        )
        .await;
        if !matches!(result, Ok(None | Some(TurnOutcome::BudgetExhausted))) {
            catalog_for.turn_status(&scope, id).await;
        }
        if let Some(outcome) = result? {
            return Ok(outcome);
        }
        // Rebuild every input derived from the unread batch, including the tool
        // catalog, result authorization, memory dependencies and media metadata.
        turn = inbox
            .continuation(Some(id), settings.1)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "refreshed turn unavailable".to_owned())?;
    }
}

struct RunConfig<'a> {
    route: Option<ReadRoute>,
    day: &'a str,
    budget: &'a Budget,
    turn: &'a Turn,
    attention: &'a Attention,
}

/// None means a newer chat snapshot is ready for the same durable turn.
async fn run_batch<F, Fut>(
    inbox: &Inbox,
    driver: &impl ModelDriver,
    config: &RunConfig<'_>,
    catalog_for: &impl CatalogProvider,
    opened: &mut OpenImages,
    dispatch: &mut F,
    turn: Continuation,
) -> Result<Option<TurnOutcome>, String>
where
    F: FnMut(Action) -> Fut,
    Fut: Future<Output = ActionStatus>,
{
    let Continuation {
        trigger: pending,
        batch,
        proactive,
        mut exchanges,
        mut attempts,
        has_actions,
        snapshot_seq,
        committed_inputs,
        refreshed,
    } = turn;
    let mut budget_exhausted = false;
    for (number, exchange) in exchanges.iter_mut().enumerate() {
        catalog_for
            .filter_results(pending.seq, number as i64, &mut exchange.results)
            .await;
    }
    let prepare::Prepared {
        timezone,
        recent,
        unread,
        origin,
        private_context,
        direct_chat,
        memory_dependencies,
        contact_person,
        presented_thought,
        mut catalog,
        allow_send,
        replies,
        has_life,
    } = prepare::build(
        inbox,
        config,
        catalog_for,
        &pending,
        &batch,
        proactive,
        exchanges.is_empty(),
    )
    .await?;
    let context = TurnContext {
        trigger: &pending.event,
        unread: &unread,
        history: &recent,
        timezone: &timezone,
    };
    let mut internal = vec!["attention_watch", "attention_focus"];
    if has_life {
        internal.push("schedule_read");
        if direct_chat && !proactive {
            internal.extend(["schedule_plan", "activity_change"]);
        }
    }
    if direct_chat {
        internal.push("memory_manage");
    }
    if contact_person.is_some() {
        internal.extend([
            "contact_preference",
            "contact_relationship",
            "contact_remember",
        ]);
    }
    let allowed = catalog_for
        .permitted_internal(&origin, &unread, &internal)
        .await;
    let allow_wait = allowed.iter().any(|name| name == "attention_watch");
    let allow_focus = allowed.iter().any(|name| name == "attention_focus");
    for &name in &internal {
        if !allowed.iter().any(|id| id == name) {
            catalog.blocked.insert(name.into(), "permission_denied");
        }
    }
    let has_local = has_life
        || !catalog.blocked.is_empty()
        || catalog.tools.iter().any(|tool| !tool.is_adapter());
    let private = tools::register_private(&mut catalog, &origin, &allowed);
    let mut selection = tools::select(&catalog, &unread, &exchanges, config.turn.max_visible_tools);
    let has_adapter = catalog.tools.iter().any(CatalogTool::is_adapter)
        || exchanges
            .iter()
            .flat_map(|step| &step.calls)
            .any(|call| matches!(call.name.as_str(), platform_api::DOCS | platform_api::CALL));
    let used = exchanges
        .iter()
        .map(|step| {
            step.calls
                .iter()
                .enumerate()
                .filter(|(i, _)| {
                    step.results
                        .get(*i)
                        .and_then(|r| r["status"].as_str())
                        .is_none_or(decision::charged)
                })
                .count()
        })
        .sum::<usize>();
    let mut remaining = config.turn.max_tool_calls.saturating_sub(used);
    let mut sent = has_actions;
    let mut prepared = false;
    let allow_images = (driver.supports_images() || driver.opens_images_on_demand())
        && catalog_for
            .permits_builtin(&origin, &unread, "image_open")
            .await;
    if !allow_images && (driver.supports_images() || driver.opens_images_on_demand()) {
        catalog
            .blocked
            .insert("image_open".into(), "permission_denied");
    }
    let on_demand = allow_images && driver.opens_images_on_demand();
    let allow_disengage = proactive
        && config.attention.group_sleep_minutes > 0
        && pending.event.conversation_options.conversation_kind
            == Some(crate::event::ConversationKind::Group);
    let menu = menu::Menu {
        catalog: &catalog,
        unread: &unread,
        recent: &recent,
        batch: &batch,
        replies: &replies,
        private: &private,
        limit: config.turn.max_visible_tools,
        allow_focus,
        allow_disengage,
        on_demand,
        allow_send,
        allow_wait,
        has_adapter,
        has_local,
    };
    let mut media = None;

    while attempts < config.turn.max_model_calls && remaining > 0 {
        let step_no = exchanges.len();
        if step_no > 0
            && allow_images
            && !catalog_for
                .permits_builtin(&origin, &unread, "image_open")
                .await
        {
            break;
        }
        if step_no > 0 {
            let image_invalid = inbox
                .turn_images_invalidated(pending.seq)
                .await
                .map_err(|e| e.to_string())?;
            let memory_invalid = inbox
                .turn_memory_invalidated(pending.seq)
                .await
                .map_err(|e| e.to_string())?;
            if image_invalid || memory_invalid {
                break;
            }
        }
        if !inbox
            .reserve_step(
                config.day,
                proactive,
                config.budget,
                (proactive
                    && pending.event.conversation_options.conversation_kind
                        == Some(crate::event::ConversationKind::Group))
                .then_some(config.attention.group_observation_calls_per_day),
            )
            .await
            .map_err(|e| e.to_string())?
        {
            tracing::info!(
                event = "turn.budget_exhausted",
                turn_id = pending.seq,
                step_no,
                proactive
            );
            if attempts == 0 {
                return Ok(Some(TurnOutcome::BudgetExhausted));
            }
            budget_exhausted = true;
            break;
        }
        if attempts > 0 {
            inbox
                .count_continuation_attempt(pending.seq)
                .await
                .map_err(|e| e.to_string())?;
        }
        attempts += 1;
        if on_demand {
            media = Some(
                opened
                    .prepare(
                        inbox,
                        catalog_for,
                        &origin,
                        &batch,
                        context_metadata(&context, &catalog.platforms, &catalog.activity),
                        &mut exchanges,
                    )
                    .await
                    .map_err(|e| e.to_string())?,
            );
        } else if !prepared {
            let saved = if step_no > 0 {
                inbox
                    .turn_image_sources(pending.seq)
                    .await
                    .map_err(|e| e.to_string())?
            } else {
                Vec::new()
            };
            media = opened
                .prepare_eager(
                    inbox,
                    catalog_for,
                    &origin,
                    &batch,
                    || context_metadata(&context, &catalog.platforms, &catalog.activity),
                    EagerSelection {
                        enabled: allow_images && driver.supports_images(),
                        saved: &saved,
                        new_inputs: if step_no == 0 {
                            &batch
                        } else {
                            &batch[committed_inputs..]
                        },
                    },
                )
                .await
                .map_err(|e| e.to_string())?;
            prepared = true;
        }
        tools::prefer_next(&catalog, &exchanges, &mut selection);
        let final_step = attempts == config.turn.max_model_calls || remaining == 1;
        let (mut offered, local_slots) = menu.offer(&selection, &exchanges, final_step);
        let can_wait = direct_chat
            && !proactive
            && config.attention.continuation_enabled
            && config.budget.proactive_cloud_calls_per_day > 0
            && match config.route {
                Some(route) => route.delivery == "conversational",
                None => inbox
                    .conversational_turn(pending.seq)
                    .await
                    .map_err(|e| e.to_string())?,
            };
        if can_wait && let Some(send) = offered.iter_mut().find(|t| t.name == "message_send") {
            crate::contact_turn::offer_wait(send, config.attention.wait_minutes);
        }
        if step_no > 0
            && media
                .as_ref()
                .is_some_and(|input| input.sources.iter().any(|source| source.used))
            && inbox
                .turn_images_invalidated(pending.seq)
                .await
                .map_err(|e| e.to_string())?
        {
            break;
        }
        let request = ModelRequest {
            context: &context,
            speech_markup: replies.speech_markup,
            media_input: media.as_ref().map(|input| input.parts.as_slice()),
            tools: &offered,
            exchanges: &exchanges,
            platforms: &catalog.platforms,
            activity: &catalog.activity,
        };
        let signal = private_context && !proactive;
        if signal {
            catalog_for
                .processing(&origin, &pending.event.external_event_id, true)
                .await;
        }
        let timing = AttemptTiming {
            started_ms: jiff::Timestamp::now().as_millisecond(),
            route: config.route.filter(|_| attempts == 1),
        };
        let response = driver.complete(&request).await;
        if signal {
            catalog_for
                .processing(&origin, &pending.event.external_event_id, false)
                .await;
        }
        let mut step = match response {
            Ok(step) => step,
            Err(error) => {
                commit::failure(
                    inbox,
                    commit::Attempt {
                        pending: &pending,
                        batch: &batch,
                        step_no,
                        attempts,
                        refreshed,
                        proactive,
                        snapshot_seq,
                        timing,
                        attention: config.attention,
                    },
                    &error,
                )
                .await?;
                return Err(error);
            }
        };
        if !can_wait {
            for call in &mut step.calls {
                if call.name == "message_send"
                    && let Some(args) = call.arguments.as_mut().and_then(Value::as_object_mut)
                {
                    args.remove("chat_wait");
                }
            }
        }
        let mut ids = HashMap::new();
        for call in &step.calls {
            *ids.entry(call.id.as_deref()).or_insert(0) += 1;
        }
        let plain_reply = (allow_send
            && !proactive
            && request.accepts_plain_reply()
            && !step.incomplete
            && step.calls.is_empty()
            && !step.text.trim().is_empty()
            && step.text.trim().len() <= 16_384)
            .then(|| RequestedCall {
                id: None,
                name: "message_send".into(),
                arguments: Some(json!({"text": step.text.trim()})),
            });
        let mut next_selection = Vec::new();
        let evaluation = decision::Evaluation {
            inbox,
            request: &request,
            catalog: &catalog,
            origin: &origin,
            private: &private,
            selection: &selection,
            local_slots,
            replies: &replies,
            remaining,
            turn_id: pending.seq,
        };
        let decisions = evaluation
            .evaluate(&step, plain_reply.as_ref(), &ids, &mut next_selection)
            .await?;
        remaining = remaining.saturating_sub(
            decisions
                .iter()
                .filter(|d| decision::charged(d.effect.status()))
                .count(),
        );
        let accepted_count = decisions
            .iter()
            .filter(|decision| {
                !matches!(
                    decision.effect,
                    Effect::Skip(_) | Effect::Failed(_) | Effect::FailedWith(_, _)
                )
            })
            .count();
        let has_actions = decisions
            .iter()
            .any(|decision| matches!(decision.effect, Effect::Send(_) | Effect::External(_)));
        let needs_result = decisions.iter().any(|decision| {
            matches!(
                decision.effect,
                Effect::Found(_)
                    | Effect::Failed(_)
                    | Effect::FailedWith(_, _)
                    | Effect::External(_)
                    | Effect::Focus { .. }
                    | Effect::Activity(..)
            )
        });
        tracing::info!(
            event = "model.completed",
            turn_id = pending.seq,
            step_no,
            batch_size = batch.len(),
            requested_count = step.calls.len(),
            accepted_count,
            has_actions,
            text_without_send = !step.text.is_empty()
                && !decisions
                    .iter()
                    .any(|d| matches!(d.effect, Effect::Send(_))),
            needs_tool_result = needs_result,
            incomplete = step.incomplete
        );
        let continue_turn = !final_step
            && needs_result
            && remaining > 0
            && attempts < config.turn.max_model_calls
            && !step.incomplete
            && ids
                .iter()
                .all(|(id, count)| id.is_some_and(|id| !id.is_empty()) && *count == 1);
        if needs_result && !continue_turn {
            tracing::info!(
                event = "turn.tool_continuation_stopped",
                turn_id = pending.seq,
                step_no,
                remaining_tools = remaining,
                attempts,
                incomplete = step.incomplete
            );
        }
        let mut source_dependencies = crate::media::derived_sources(&batch, &recent);
        if let Some(media) = &media {
            source_dependencies.extend_from_slice(&media.sources);
        }
        let applied = commit::Attempt {
            pending: &pending,
            batch: &batch,
            step_no,
            attempts,
            refreshed,
            proactive,
            snapshot_seq,
            timing,
            attention: config.attention,
        }
        .apply(
            inbox,
            &step,
            &decisions,
            commit::Sources {
                image_sources: &source_dependencies,
                memory_dependencies: &memory_dependencies,
                contact_person: contact_person.as_deref(),
                presented_thought,
            },
            continue_turn,
            attempts < config.turn.max_model_calls,
        )
        .await?;
        match applied {
            StepResult::Applied => {}
            StepResult::Refresh => return Ok(None),
            StepResult::Stopped => break,
        }
        sent |= has_actions;
        if !catalog_for.independent_outbox() {
            sent |= drain_outbox(inbox, catalog_for, config.attention, dispatch).await?;
        }
        if !continue_turn {
            break;
        }
        if inbox
            .has_open_actions(pending.seq)
            .await
            .map_err(|e| e.to_string())?
        {
            return Ok(Some(TurnOutcome::ActionRecorded));
        }
        if !refreshed
            && inbox
                .has_new_chat(&pending, &batch, config.attention)
                .await
                .map_err(|e| e.to_string())?
        {
            return Ok(None);
        }
        let mut results = inbox
            .tool_results(pending.seq, step_no as i64)
            .await
            .map_err(|e| e.to_string())?;
        catalog_for
            .filter_results(pending.seq, step_no as i64, &mut results)
            .await;
        exchanges.push(ToolExchange {
            calls: step.calls,
            results,
        });
        if !next_selection.is_empty() {
            let cap = local_slots.saturating_sub(1);
            for tool in selection.into_iter() {
                if next_selection.len() >= cap {
                    break;
                }
                if !next_selection
                    .iter()
                    .any(|existing| existing.model_name == tool.model_name)
                {
                    next_selection.push(tool);
                }
            }
            if cap > 0 && next_selection.len() > cap {
                next_selection.truncate(cap);
            }
            selection = next_selection;
        }
    }
    if attempts > 0 {
        inbox
            .abandon_continuation(pending.seq)
            .await
            .map_err(|e| e.to_string())?;
    }
    let outcome = if sent {
        TurnOutcome::ActionRecorded
    } else if budget_exhausted {
        TurnOutcome::BudgetExhausted
    } else {
        TurnOutcome::Silent
    };
    tracing::info!(event = "turn.completed", turn_id = pending.seq, outcome = ?outcome,
        batch_size = batch.len());
    catalog_for.finished(&origin, pending.seq, &outcome);
    if outcome == TurnOutcome::BudgetExhausted {
        catalog_for.turn_status(&origin, pending.seq).await;
    }
    Ok(Some(outcome))
}

async fn drain_outbox<F, Fut>(
    inbox: &Inbox,
    runtime: &impl CatalogProvider,
    attention: &Attention,
    dispatch: &mut F,
) -> Result<bool, String>
where
    F: FnMut(Action) -> Fut,
    Fut: Future<Output = ActionStatus>,
{
    let mut sent = false;
    while run_outbox_once(inbox, runtime, attention, &mut *dispatch).await? {
        sent = true;
    }
    Ok(sent)
}

pub async fn run_outbox_once<F, Fut>(
    inbox: &Inbox,
    runtime: &impl CatalogProvider,
    attention: &Attention,
    mut dispatch: F,
) -> Result<bool, String>
where
    F: FnMut(Action) -> Fut,
    Fut: Future<Output = ActionStatus>,
{
    let Some((turn_id, step_no, ordinal, action, contact_person)) = inbox
        .claim_action(attention)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(false);
    };
    let action_id = action.action_id;
    let result = if let Some(person) = contact_person {
        if runtime.contact_available(&person, &action.target()).await
            && inbox
                .contact_current(turn_id)
                .await
                .map_err(|e| e.to_string())?
        {
            dispatch(action).await
        } else {
            ActionStatus::Rejected
        }
    } else {
        dispatch(action).await
    };
    if matches!(result, ActionStatus::Deferred) {
        return Ok(true);
    }
    inbox
        .record_action(action_id, &result)
        .await
        .map_err(|e| e.to_string())?;
    runtime.after_tool(action_id, &result);
    tracing::info!(
        event = "tool.completed",
        turn_id,
        step_no,
        ordinal,
        action_id,
        status = result.as_str()
    );
    Ok(true)
}
