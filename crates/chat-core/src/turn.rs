use crate::{
    attention::{Candidate, Decision, DefaultAttention},
    catalog::{Catalog, CatalogTool, Scope, contact_tools, matches_schema, offer_tools},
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
use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
};

pub(crate) struct StepCommit<'a> {
    pub image_sources: &'a [ImageSource],
    pub memory_dependencies: &'a MemoryDependencies,
    pub step_no: i64,
    pub attempts: usize,
    pub can_refresh: bool,
    pub refreshed: bool,
    pub group_sleep_minutes: u32,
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
    Watch(Watch),
    Focus { target: Scope, seconds: u32 },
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
            Self::Failed(code) => code,
            Self::Watch(_)
            | Self::Focus { .. }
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) parts: Vec<MessagePart>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reply_to: Option<String>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum MessagePart {
    Text { text: String },
    Mention { actor: String },
}

impl OutgoingMessage {
    fn from_call(args: &Value) -> Option<Self> {
        if args.to_string().len() > 24 * 1024 {
            return None;
        }
        let mut message: Self = serde_json::from_value(args.clone()).ok()?;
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
        (!message.text.trim().is_empty() && message.text.len() <= 16384).then_some(message)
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
    fn independent_outbox(&self) -> bool {
        false
    }
    fn contact_person(&self, _scope: &Scope) -> Option<String> {
        None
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
    let mut turn =
        if let Some(active) = inbox.continuation(None).await.map_err(|e| e.to_string())? {
            active
        } else {
            let proactive_due = proactive_due && budget.proactive_cloud_calls_per_day > 0;
            let Some((pending, batch, focused, watched, snapshot_seq)) = inbox
                .next_for_turn(proactive_due, settings.1)
                .await
                .map_err(|e| e.to_string())?
            else {
                return Ok(TurnOutcome::Idle);
            };
            let decision = DefaultAttention::decide(
                Candidate {
                    hint: if pending.event.is_conversational_event()
                        && pending.event.conversation_options.conversation_kind
                            == Some(crate::event::ConversationKind::Direct)
                        && pending.event.hint == crate::event::Hint::Background
                    {
                        crate::event::Hint::Interactive
                    } else {
                        pending.event.hint
                    },
                    watched,
                    focused,
                },
                proactive_due,
            );
            if decision == Decision::Wait {
                return Ok(TurnOutcome::Idle);
            }
            Continuation {
                trigger: pending,
                batch,
                proactive: decision == Decision::Proactive,
                exchanges: Vec::new(),
                attempts: 0,
                has_actions: false,
                committed_inputs: 0,
                refreshed: false,
                snapshot_seq,
            }
        };
    let mut opened = OpenImages::default();
    let config = RunConfig {
        day,
        budget,
        turn: settings.0,
        attention: settings.1,
    };
    loop {
        let id = turn.trigger.seq;
        if let Some(outcome) = run_batch(
            inbox,
            driver,
            &config,
            catalog_for,
            &mut opened,
            &mut dispatch,
            turn,
        )
        .await?
        {
            return Ok(outcome);
        }
        // Rebuild every input derived from the unread batch, including the tool
        // catalog, result authorization, memory dependencies and media metadata.
        turn = inbox
            .continuation(Some(id))
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "refreshed turn unavailable".to_owned())?;
    }
}

struct RunConfig<'a> {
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
    for (number, exchange) in exchanges.iter_mut().enumerate() {
        catalog_for
            .filter_results(pending.seq, number as i64, &mut exchange.results)
            .await;
    }
    let timezone = catalog_for.timezone();
    let mut recent = inbox
        .recent_context(&pending, &timezone, config.turn, !proactive)
        .await
        .map_err(|e| e.to_string())?;
    let unread: Vec<_> = batch.iter().map(|entry| entry.event.clone()).collect();
    if unread.len() > 1
        && unread
            .iter()
            .all(|event| event.is_conversational_event() || event.kind == "attachment")
    {
        recent.push(HistoryItem {
            role: "turn_guidance",
            content: json!("Read all unread messages in order, including corrections. If a reply is appropriate, address them together in one message unless separate sends were requested."),
        });
    }
    let origin = Scope {
        client_id: pending.client_id.clone(),
        account: pending.event.account.clone(),
        conversation: pending.event.conversation.clone(),
    };
    recent.extend(
        catalog_for
            .extend_context(&origin)
            .into_iter()
            .filter(|item| item.content.to_string().len() <= 2048)
            .take(4),
    );
    recent.extend(
        catalog_for
            .platform_context(
                &origin,
                pending.event.conversation_options.conversation_kind,
            )
            .await,
    );
    let direct_chat = pending.event.kind == "message"
        && batch.iter().all(|entry| {
            entry.event.actor == pending.event.actor
                && matches!(
                    entry.event.conversation_options.conversation_kind,
                    Some(crate::event::ConversationKind::Direct)
                )
        });
    if direct_chat
        && !proactive
        && unread.iter().any(asks_conversation_status)
        && let Some(status) = inbox
            .conversation_status(&pending, &timezone)
            .await
            .map_err(|e| e.to_string())?
    {
        recent.push(HistoryItem {
            role: "conversation_status",
            content: status,
        });
    }
    if direct_chat
        && recent
            .iter()
            .any(|item| item.content["recovery_candidate"] == true)
    {
        recent.push(HistoryItem {
            role: "turn_guidance",
            content: json!("Messages marked recovery_candidate were left unanswered when a recent request failed. Read them with the current messages in order. If still relevant, address them together in one reply. Prefer the latest request and avoid separate catch-up replies."),
        });
    }
    let mut memory_dependencies = MemoryDependencies {
        admin_revision: inbox
            .admin_memory_revision()
            .await
            .map_err(|error| error.to_string())?,
        ..Default::default()
    };
    let now = jiff::Timestamp::now().as_millisecond();
    recent.extend(
        inbox
            .recent_observations(&origin, pending.seq, now, &mut memory_dependencies)
            .await
            .map_err(|e| e.to_string())?,
    );
    let (episodes, ids) = inbox
        .episodic_context(&origin, &unread, pending.seq, now)
        .await
        .map_err(|e| e.to_string())?;
    let mut memory_slots = 2usize.saturating_sub(
        episodes
            .iter()
            .filter(|item| item.role != "shared_interest")
            .count(),
    );
    let mut memory_bytes = 1024usize.saturating_sub(
        episodes
            .iter()
            .map(|item| item.content.to_string().len())
            .sum(),
    );
    memory_dependencies.episodes = ids;
    recent.extend(episodes);
    recent.extend(
        inbox
            .group_people_context(&origin, &batch, now, &mut memory_dependencies)
            .await
            .map_err(|error| error.to_string())?,
    );
    if direct_chat {
        recent.extend(
            inbox
                .private_memory_context(
                    &origin,
                    &pending.event.actor,
                    now,
                    &mut memory_dependencies,
                )
                .await
                .map_err(|e| e.to_string())?,
        );
        let query = unread
            .iter()
            .map(|event| {
                crate::media::history_content(&event.content)
                    .unwrap_or_else(|| event.content.clone())
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        for fact in inbox
            .recall_memory(&origin, &pending.event.actor, now)
            .await
            .map_err(|e| e.to_string())?
        {
            if memory_slots == 0 {
                break;
            }
            let topic = fact.topic.to_lowercase();
            let value = fact.value.to_lowercase();
            if !query.contains(&topic) && !query.contains(&value) {
                continue;
            }
            let content = json!({"topic":fact.topic,"value":fact.value});
            let bytes = content.to_string().len();
            if bytes > memory_bytes {
                continue;
            }
            memory_slots -= 1;
            memory_bytes -= bytes;
            memory_dependencies.facts.push(fact.fact_id);
            recent.push(HistoryItem {
                role: "remembered_fact",
                content,
            });
        }
        if memory_slots > 0
            && ["记得", "之前", "remember", "last time"]
                .iter()
                .any(|cue| query.contains(cue))
            && let Some(summary) = inbox
                .memory_summary(&origin, &pending.event.actor)
                .await
                .map_err(|e| e.to_string())?
            && json!(&summary.text).to_string().len() <= memory_bytes
        {
            memory_dependencies.summary = Some((summary.job_id, summary.through_seq));
            recent.push(HistoryItem {
                role: "conversation_summary",
                content: json!(summary.text),
            });
        }
        let follow_ups = inbox
            .list_follow_ups(&origin, &pending.event.actor, now)
            .await
            .map_err(|e| e.to_string())?;
        if !follow_ups.is_empty() {
            recent.push(HistoryItem {
                role: "pending_follow_ups",
                content: json!({"items":follow_ups,"usage":"Close a matching follow-up if the person reports the outcome or cancels it."}),
            });
        }
    }
    let contact_person = if direct_chat {
        catalog_for
            .contact_person(&origin)
            .or_else(|| catalog_for.relationship_person(&origin, &pending.event.actor))
    } else {
        None
    };
    let thought = if let Some(person) = contact_person.as_deref().filter(|_| exchanges.is_empty()) {
        inbox
            .contact_thought(person, &origin, jiff::Timestamp::now().as_millisecond())
            .await
            .map_err(|err| err.to_string())?
    } else {
        None
    };
    if let Some((_, text)) = &thought {
        recent.push(HistoryItem {
            role: "private_thought",
            content: json!({"thought":text, "usage":"Something you previously wanted to bring up. Only mention it if it fits what the person is saying now."}),
        });
    }
    let catalog = catalog_for.for_turn(&origin, &unread).await?;
    if direct_chat
        && !proactive
        && catalog.tools.iter().any(|tool| {
            tool.target.client_id == crate::inbox::GLOBAL_MEMORY_TARGET
                && tool.spec.id == crate::inbox::GLOBAL_MEMORY_TOOL
        })
    {
        recent.extend(
            inbox
                .recent_own_activity(&pending, now, &timezone, &mut memory_dependencies)
                .await
                .map_err(|err| err.to_string())?,
        );
    }
    let context = TurnContext {
        trigger: &pending.event,
        unread: &unread,
        history: &recent,
        timezone: &timezone,
    };
    let mut selection = resume_selection(&catalog, &exchanges);
    catalog.select_attachment_tools(&unread, &mut selection);
    let has_adapter = catalog.tools.iter().any(CatalogTool::is_adapter)
        || exchanges
            .iter()
            .flat_map(|step| &step.calls)
            .any(|call| matches!(call.name.as_str(), platform_api::DOCS | platform_api::CALL));
    let has_local = catalog.tools.iter().any(|tool| !tool.is_adapter());
    if exchanges.is_empty() && config.turn.max_visible_tools >= 2 {
        let text = unread
            .iter()
            .map(|event| event.content.to_string().to_lowercase())
            .collect::<Vec<_>>()
            .join(" ");
        let asks_activity = [
            "你今天干嘛",
            "你今天在干嘛",
            "你今天都干",
            "你今天都做",
            "你今天有做",
            "你今天做",
            "你今天忙",
            "你昨天干嘛",
            "你昨天都干",
            "你昨天都做",
            "你昨天做",
            "你昨天忙",
            "你昨晚做",
            "你昨晚都干",
            "你刚刚在干嘛",
            "你刚才在干嘛",
            "你最近在忙",
            "你后来回",
            "你后来有回",
            "你回他了吗",
            "你回她了吗",
            "你有没有回",
            "你都看了哪些群",
            "你看了哪些群",
            "你发了什么",
            "你的活动足迹",
            "what did you do",
            "what have you been up to",
        ]
        .iter()
        .any(|cue| text.contains(cue));
        let mut activity_offered = false;
        if asks_activity
            && let Some(tool) = catalog
                .tools
                .iter()
                .find(|tool| tool.model_name == crate::inbox::GLOBAL_MEMORY_TOOL)
        {
            if !selection
                .iter()
                .any(|selected| selected.model_name == tool.model_name)
            {
                selection.insert(0, tool.clone());
            }
            activity_offered = true;
        }
        let desired = [
            (
                crate::inbox::GLOBAL_MEMORY_TOOL,
                &[
                    "跨会话",
                    "跨平台",
                    "其他平台",
                    "别的会话",
                    "其他会话",
                    "另一个账号",
                    "别的账号",
                    "换账号",
                    "刚才在别处",
                    "刚刚在别处",
                    "另一个号",
                    "小号",
                    "别人和你",
                    "across conversations",
                    "another platform",
                    "other chat",
                ][..],
            ),
            (
                "history_search",
                &[
                    "历史",
                    "上次",
                    "昨晚",
                    "昨天",
                    "前天",
                    "刚才说",
                    "之前说",
                    "翻聊天",
                    "history",
                    "earlier conversation",
                    "last time",
                ][..],
            ),
            (
                crate::catalog::IMAGE_GENERATE,
                &[
                    "画一",
                    "画个",
                    "画张",
                    "绘制",
                    "生成图",
                    "做一张图",
                    "draw ",
                    "generate an image",
                    "create an image",
                ][..],
            ),
            (
                "web_search",
                &[
                    "联网",
                    "网上查",
                    "搜一下",
                    "网上搜",
                    "web search",
                    "search the web",
                    "look up online",
                ][..],
            ),
        ];
        for (name, cues) in desired {
            if config.turn.max_visible_tools >= 5
                && !(activity_offered && name == "history_search")
                && cues.iter().any(|cue| text.contains(cue))
                && !selection.iter().any(|selected| selected.model_name == name)
                && let Some(tool) = catalog.tools.iter().find(|tool| tool.model_name == name)
            {
                selection.push(tool.clone());
            }
        }
    }
    if exchanges.last().is_some_and(|exchange| {
        exchange
            .calls
            .iter()
            .zip(&exchange.results)
            .any(|(call, result)| {
                call.name == crate::catalog::IMAGE_GENERATE && result["status"] == "succeeded"
            })
    }) && let Some(upload) = catalog
        .tools
        .iter()
        .find(|tool| tool.spec.id == "workspace.upload")
        && !selection
            .iter()
            .any(|tool| tool.model_name == upload.model_name)
    {
        selection.insert(0, upload.clone());
    }
    let mut remaining = config
        .turn
        .max_tool_calls
        .saturating_sub(exchanges.iter().map(|step| step.calls.len()).sum::<usize>());
    let mut sent = has_actions;
    let mut prepared = false;
    let allow_images = catalog_for
        .permits_builtin(&origin, &unread, "image_open")
        .await;
    let on_demand = allow_images && driver.opens_images_on_demand();
    let allow_send = catalog_for
        .permits_builtin(&origin, &unread, "message_send")
        .await;
    let allow_wait = catalog_for
        .permits_builtin(&origin, &unread, "attention_watch")
        .await;
    let allow_focus = catalog_for
        .permits_builtin(&origin, &unread, "attention_focus")
        .await;
    let allow_disengage = proactive
        && config.attention.group_sleep_minutes > 0
        && pending.event.conversation_options.conversation_kind
            == Some(crate::event::ConversationKind::Group);
    let allow_memory = catalog_for
        .permits_builtin(&origin, &unread, "memory_manage")
        .await;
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
            .reserve_cloud_call(config.day, proactive, config.budget)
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
        let limit = config.turn.max_visible_tools;
        let offer_image = on_demand
            && limit >= 3
            && (batch.iter().any(|item| {
                if item.event.conversation_options.relates_to.is_some() {
                    return true;
                }
                item.event.content["parts"]
                    .as_array()
                    .is_some_and(|parts| parts.iter().any(|part| part["type"] == "image"))
            }) || recent.iter().any(|item| {
                item.role == "participant"
                    && item.content["content"]["parts"]
                        .as_array()
                        .is_some_and(|parts| parts.iter().any(|part| part["type"] == "image"))
            }) || exchanges.iter().any(|exchange| {
                exchange
                    .calls
                    .iter()
                    .any(|call| matches!(call.name.as_str(), "history_search" | "image_open"))
            }));
        let show_attention =
            limit.saturating_sub(usize::from(offer_image)) >= 4 && (allow_disengage || allow_focus);
        let slots = limit - usize::from(offer_image) - usize::from(show_attention);
        let legacy_platform_step = selection.iter().any(CatalogTool::is_adapter);
        let offer_platform =
            has_adapter && slots >= 3 + usize::from(!selection.is_empty()) && !legacy_platform_step;
        let mut offered = offer_tools(
            &selection,
            slots - 2 * usize::from(offer_platform),
            has_local,
        );
        if offer_platform {
            offered.extend(platform_api::offered_tools());
        }
        if offer_image {
            offered.push(crate::catalog::OfferedTool {
                name: "image_open".into(),
                description: "Open an image by ID from the current conversation or history_search. Use this only when visual information is relevant.".into(),
                schema: json!({"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false}),
            });
        }
        if !allow_send {
            offered.retain(|tool| tool.name != "message_send");
        }
        if !allow_wait {
            offered.retain(|tool| tool.name != "attention_watch");
        }
        if show_attention {
            offered.push(crate::catalog::attention_tool(allow_disengage));
        }
        if allow_memory && direct_chat && offered.len() < limit {
            offered.push(crate::catalog::memory_tool());
        }
        if contact_person.is_some() {
            for tool in contact_tools() {
                if offered.len() < limit
                    && catalog_for
                        .permits_builtin(&origin, &unread, &tool.name)
                        .await
                {
                    offered.push(tool);
                }
            }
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
            media_input: media.as_ref().map(|input| input.parts.as_slice()),
            tools: &offered,
            exchanges: &exchanges,
            platforms: &catalog.platforms,
            activity: &catalog.activity,
        };
        let response = driver.complete(&request).await;
        let step = match response {
            Ok(step) => step,
            Err(error) => {
                let reason = model_failure_reason(&error);
                if step_no == 0 {
                    inbox
                        .finish_turn(
                            &pending,
                            &batch,
                            &ModelStep::default(),
                            &[],
                            StepCommit {
                                step_no: step_no as i64,
                                attempts,
                                can_refresh: false,
                                refreshed,
                                group_sleep_minutes: config.attention.group_sleep_minutes,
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
                        .record_continuation_failure(pending.seq, attempts, step_no as i64, reason)
                        .await
                        .map_err(|e| e.to_string())?;
                }
                return Err(error);
            }
        };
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
        let mut decisions =
            Vec::with_capacity(step.calls.len() + usize::from(plain_reply.is_some()));
        for (index, call) in step.calls.iter().enumerate() {
            let effect = if step.incomplete {
                Effect::Skip("incomplete")
            } else if !call.id.as_deref().is_some_and(|id| !id.is_empty())
                || ids[&call.id.as_deref()] != 1
            {
                Effect::Skip("invalid_call_id")
            } else if index >= remaining {
                Effect::Skip("tool_limit")
            } else if !offered.iter().any(|tool| tool.name == call.name) {
                Effect::Skip("tool_not_offered")
            } else if matches!(call.name.as_str(), platform_api::DOCS | platform_api::CALL) {
                match call.arguments.as_ref() {
                    Some(args) if call.name == platform_api::DOCS => {
                        platform_api::docs(&catalog, &origin, args)
                    }
                    Some(args) => platform_api::call(&catalog, &origin, args),
                    None => Effect::Failed("invalid_arguments"),
                }
            } else if call.name == "tools_find" {
                find_tools(
                    call,
                    &catalog,
                    slots - 2 * usize::from(offer_platform),
                    &mut next_selection,
                )
            } else if call.name == "attention_focus" {
                resolve_focus(inbox, &origin, &unread, &catalog, call).await?
            } else if let Some(tool) = selection.iter().find(|tool| tool.model_name == call.name) {
                call.arguments
                    .as_ref()
                    .filter(|args| {
                        args.to_string().len() <= 16 * 1024
                            && matches_schema(args, &tool.spec.input_schema)
                    })
                    .map_or(Effect::Skip("invalid_arguments"), |args| {
                        Effect::External(Box::new((tool.clone(), args.clone())))
                    })
            } else {
                builtin_effect(call)
            };
            decisions.push(ToolDecision {
                request: call,
                effect,
            });
        }
        if let Some(call) = &plain_reply {
            decisions.push(ToolDecision {
                request: call,
                effect: builtin_effect(call),
            });
            tracing::info!(
                event = "turn.plain_reply_fallback",
                turn_id = pending.seq,
                step_no
            );
        }
        if let Some(status) = decisions.iter().find_map(|decision| {
            if !matches!(decision.effect, Effect::External(_)) {
                return None;
            }
            match decision.request.name.as_str() {
                crate::catalog::ATTACHMENT_SAVE => Some(crate::model::AWAIT_ATTACHMENT_RESULT),
                crate::catalog::IMAGE_GENERATE => Some(crate::model::AWAIT_IMAGE_RESULT),
                _ => None,
            }
        }) {
            // Let the next step compose its reply after receiving the real file result.
            for decision in &mut decisions {
                if matches!(decision.effect, Effect::Send(_)) {
                    decision.effect = Effect::Failed(status);
                }
            }
        }
        remaining = remaining.saturating_sub(decisions.len());
        let accepted_count = decisions
            .iter()
            .filter(|decision| !matches!(decision.effect, Effect::Skip(_) | Effect::Failed(_)))
            .count();
        let has_actions = decisions
            .iter()
            .any(|decision| matches!(decision.effect, Effect::Send(_) | Effect::External(_)));
        let needs_result = decisions.iter().any(|decision| {
            matches!(
                decision.effect,
                Effect::Found(_) | Effect::Failed(_) | Effect::External(_) | Effect::Focus { .. }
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
        let continue_turn = needs_result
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
        let applied = inbox
            .finish_turn(
                &pending,
                &batch,
                &step,
                &decisions,
                StepCommit {
                    step_no: step_no as i64,
                    attempts,
                    can_refresh: attempts < config.turn.max_model_calls
                        && !matches!(
                            pending.event.conversation_options.delivery,
                            Some(crate::event::Delivery::Immediate)
                        ),
                    refreshed,
                    group_sleep_minutes: config.attention.group_sleep_minutes,
                    snapshot_seq,
                    proactive,
                    keep_focus: !proactive
                        && (pending.event.hint != crate::event::Hint::Background
                            || pending.event.conversation_options.conversation_kind
                                == Some(crate::event::ConversationKind::Direct)),
                    continue_turn,
                    provider_failure: None,
                    contact_person: contact_person.as_deref(),
                    presented_thought: thought
                        .as_ref()
                        .filter(|_| step_no == 0 && !step.incomplete)
                        .map(|(id, _)| *id),
                    image_sources: &source_dependencies,
                    memory_dependencies: &memory_dependencies,
                },
            )
            .await
            .map_err(|e| e.to_string())?;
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
                .has_new_chat(&pending, &batch)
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
    } else {
        TurnOutcome::Silent
    };
    tracing::info!(event = "turn.completed", turn_id = pending.seq, outcome = ?outcome,
        batch_size = batch.len());
    catalog_for.finished(&origin, pending.seq, &outcome);
    Ok(Some(outcome))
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

fn asks_conversation_status(event: &crate::event::Event) -> bool {
    if event.kind != "message" {
        return false;
    }
    let text = crate::media::history_content(&event.content)
        .unwrap_or_else(|| event.content.clone())
        .to_string()
        .to_lowercase();
    [
        "没回我",
        "为什么没回",
        "怎么没回",
        "怎么不回",
        "刚才没回",
        "不回我",
        "没回复",
        "没回应",
        "没收到你的",
        "发出去了吗",
        "发成功了吗",
        "刚才卡",
        "刚刚卡",
        "恢复了吗",
        "why didn't you reply",
        "did you send",
        "are you back",
    ]
    .iter()
    .any(|cue| text.contains(cue))
}

fn resume_selection(catalog: &Catalog, exchanges: &[ToolExchange]) -> Vec<CatalogTool> {
    exchanges
        .iter()
        .rev()
        .find_map(|exchange| {
            let selected = selection_from_exchange(catalog, exchange);
            (!selected.is_empty()).then_some(selected)
        })
        .unwrap_or_default()
}

fn selection_from_exchange(catalog: &Catalog, exchange: &ToolExchange) -> Vec<CatalogTool> {
    let mut selected = Vec::new();
    for (call, result) in exchange.calls.iter().zip(&exchange.results) {
        if call.name != "tools_find" {
            continue;
        }
        let data = &result["data"];
        let items = data.as_array().or_else(|| data["matches"].as_array());
        for item in items.into_iter().flatten() {
            if let Some(tool) = catalog.tools.iter().find(|tool| {
                item["tool"].as_str().is_some_and(|name| {
                    name == tool.model_name
                        || tool
                            .model_name
                            .split_once('_')
                            .zip(tool.model_name.rsplit_once('_'))
                            .is_some_and(|((prefix, _), (_, suffix))| {
                                matches!(prefix, "platform" | "local")
                                    && suffix.len() == 24
                                    && name == format!("{prefix}_{suffix}")
                            })
                })
            }) && !selected
                .iter()
                .any(|existing: &CatalogTool| existing.model_name == tool.model_name)
            {
                selected.push(tool.clone());
            }
        }
    }
    selected
}

fn find_tools(
    call: &RequestedCall,
    catalog: &Catalog,
    limit: usize,
    selected: &mut Vec<CatalogTool>,
) -> Effect {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Search {
        platform: Option<String>,
        category: Option<String>,
        account: Option<String>,
        conversation: Option<String>,
        query: Option<String>,
    }
    let Some(search) = call
        .arguments
        .clone()
        .and_then(|args| serde_json::from_value::<Search>(args).ok())
    else {
        return Effect::Skip("invalid_arguments");
    };
    if [
        &search.platform,
        &search.category,
        &search.query,
        &search.account,
        &search.conversation,
    ]
    .iter()
    .any(|field| field.as_ref().is_some_and(|value| value.len() > 256))
    {
        return Effect::Skip("invalid_arguments");
    }
    let query = search.query.as_deref().unwrap_or("").trim();
    let candidates = catalog.find_local(
        search.platform.as_deref(),
        search.category.as_deref(),
        search.account.as_deref(),
        search.conversation.as_deref(),
        query,
    );
    let total_matches = candidates.len();
    let new_matches = candidates
        .iter()
        .filter(|tool| {
            !selected
                .iter()
                .any(|existing| existing.model_name == tool.model_name)
        })
        .count();
    let capacity = limit.saturating_sub(1);
    // Reserve a discovery slot when this search would overflow, so the next
    // step can refine it. With two slots, a broad query returns the summary.
    let max_candidates = if new_matches > capacity.saturating_sub(selected.len()) {
        capacity.saturating_sub(1)
    } else {
        capacity
    };
    let mut categories = BTreeMap::new();
    let mut matches = Vec::new();
    for tool in candidates {
        if query.is_empty() {
            *categories.entry(&tool.spec.category).or_insert(0usize) += 1;
        }
        if !selected
            .iter()
            .any(|existing| existing.model_name == tool.model_name)
        {
            if selected.len() >= max_candidates {
                continue;
            }
            selected.push(tool.clone());
        }
        matches.push(json!({"tool":tool.model_name,"platform":tool.platform,"capability":tool.spec.id,
            "target":{"account":tool.target.account,"conversation":tool.target.conversation},"category":tool.spec.category,"description":tool.spec.description,"usage":tool.spec.usage,"input_schema":tool.spec.input_schema}));
    }
    if matches.len() == total_matches {
        return Effect::Found(json!(matches));
    }
    let mut data = json!({
        "matches":matches,
        "truncated":true,
        "total_matches":total_matches,
        "hint":"More authorized tools matched than this step can show. Use tools_find with a more specific tool name or category to refine the search."
    });
    if query.is_empty() {
        data["categories"] = json!(categories);
    }
    Effect::Found(data)
}

pub(crate) fn builtin_effect(call: &RequestedCall) -> Effect {
    let Some(args) = &call.arguments else {
        return Effect::Skip("invalid_arguments");
    };
    match call.name.as_str() {
        "message_send" => {
            OutgoingMessage::from_call(args).map_or(Effect::Skip("invalid_arguments"), Effect::Send)
        }
        "image_open" => args
            .as_object()
            .filter(|args| args.len() == 1)
            .and_then(|args| args.get("id"))
            .and_then(Value::as_str)
            .filter(|id| id.len() <= 40 && parse_image_id(id).is_some())
            .map_or(Effect::Skip("invalid_arguments"), |id| {
                Effect::Found(json!({"id":id,"image_status":"requested"}))
            }),
        "memory_manage" => {
            let Some(mut params) = args.as_object().cloned() else {
                return Effect::Skip("invalid_arguments");
            };
            let operation = params.remove("operation");
            let params = Value::Object(params);
            match operation.as_ref().and_then(Value::as_str) {
                Some("remember") => serde_json::from_value(params)
                    .map_or(Effect::Skip("invalid_arguments"), Effect::Memory),
                Some("schedule") => serde_json::from_value(params)
                    .map_or(Effect::Skip("invalid_arguments"), Effect::FollowUp),
                Some("close") if params.as_object().is_some_and(|args| args.len() == 1) => {
                    params["id"]
                        .as_i64()
                        .filter(|id| *id > 0)
                        .map_or(Effect::Skip("invalid_arguments"), Effect::FollowUpClose)
                }
                _ => Effect::Skip("invalid_arguments"),
            }
        }
        "contact_remember" => {
            let text = args["thought"].as_str().map(str::trim);
            match (
                args.as_object().map(|o| o.len()),
                text,
                args["expires_in_hours"].as_u64(),
            ) {
                (Some(2), Some(text), Some(hours @ 1..=168))
                    if !text.is_empty() && text.chars().count() <= 256 =>
                {
                    Effect::Remember {
                        thought: text.to_owned(),
                        hours: hours as u32,
                    }
                }
                _ => Effect::Skip("invalid_arguments"),
            }
        }
        "contact_relationship" => {
            match (
                args["reason"].as_str().map(str::trim),
                args["invited"].as_bool(),
            ) {
                (Some(reason), Some(invited))
                    if !reason.is_empty()
                        && reason.chars().count() <= 240
                        && args.as_object().is_some_and(|obj| obj.len() == 2) =>
                {
                    Effect::Relationship {
                        reason: reason.to_owned(),
                        invited,
                    }
                }
                _ => Effect::Skip("invalid_arguments"),
            }
        }
        "contact_preference" => {
            let pref = serde_json::from_value::<ContactPreference>(args.clone()).ok();
            match pref {
                Some(ContactPreference::Snooze { hours }) if !(1..=8760).contains(&hours) => {
                    Effect::Skip("invalid_arguments")
                }
                Some(pref)
                    if args.as_object().is_some_and(|o| {
                        o.len()
                            == if matches!(pref, ContactPreference::Snooze { .. }) {
                                2
                            } else {
                                1
                            }
                    }) =>
                {
                    Effect::Preference(pref)
                }
                _ => Effect::Skip("invalid_arguments"),
            }
        }
        "attention_disengage" if args.as_object().is_some_and(|obj| obj.is_empty()) => {
            Effect::Disengage
        }
        "attention_watch" => serde_json::from_value::<Watch>(args.clone())
            .ok()
            .filter(|watch| {
                !watch.actor.trim().is_empty()
                    && watch.actor.len() <= 256
                    && (1..=86400).contains(&watch.seconds)
                    && watch
                        .event_kind
                        .as_ref()
                        .is_none_or(|kind| !kind.trim().is_empty() && kind.len() <= 128)
            })
            .map_or(Effect::Skip("invalid_arguments"), Effect::Watch),
        _ => Effect::Skip("unknown_tool"),
    }
}

async fn resolve_focus(
    inbox: &Inbox,
    origin: &Scope,
    unread: &[crate::event::Event],
    catalog: &Catalog,
    call: &RequestedCall,
) -> Result<Effect, String> {
    let Some(request) = call
        .arguments
        .as_ref()
        .and_then(|args| serde_json::from_value::<FocusRequest>(args.clone()).ok())
        .filter(|request| request.query.len() <= 256)
    else {
        return Ok(Effect::Failed("invalid_arguments"));
    };
    let actor = unread
        .first()
        .map(|event| event.actor.as_str())
        .filter(|actor| unread.iter().all(|event| event.actor == *actor));
    let grants = catalog
        .tools
        .iter()
        .filter(|tool| tool.is_adapter())
        .map(|tool| tool.target.clone())
        .collect::<Vec<_>>();
    let query = request
        .target
        .as_ref()
        .map_or(request.query.trim(), |scope| scope.conversation.as_str());
    let matches = inbox
        .focus_targets(origin, actor, &grants, query)
        .await
        .map_err(|err| err.to_string())?;
    let target = if let Some(target) = &request.target {
        matches
            .iter()
            .any(|candidate| candidate["target"] == json!(target))
            .then(|| target.clone())
    } else if let [candidate] = matches.as_slice() {
        serde_json::from_value(candidate["target"].clone()).ok()
    } else {
        None
    };
    Ok(match target {
        Some(target) => Effect::Focus {
            target,
            seconds: request.seconds,
        },
        None if matches.is_empty() || request.target.is_some() => {
            Effect::Failed("conversation_unavailable")
        }
        None => Effect::Found(json!({"status":"ambiguous_conversation","matches":matches})),
    })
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

#[cfg(test)]
mod discovery_tests {
    use super::*;
    use crate::catalog::ToolSpec;

    #[test]
    fn truncated_discovery_can_be_refined_and_resumed() {
        let catalog = Catalog {
            tools: [
                ("host:history", "history_search", "history"),
                ("plugin:notes", "notes_read", "files"),
                ("plugin:notes", "notes_list", "files"),
                ("adapter", "remote_read", "remote"),
            ]
            .map(|(client, name, category)| CatalogTool {
                model_name: name.into(),
                platform: client.into(),
                target: Scope {
                    client_id: client.into(),
                    account: "bot".into(),
                    conversation: "room".into(),
                },
                spec: serde_json::from_value::<ToolSpec>(json!({
                    "id":name,"category":category,"description":name,
                    "input_schema":{"type":"object"},"output_schema":{"type":"object"},"effect":"read"
                }))
                .unwrap(),
            })
            .to_vec(),
            ..Catalog::default()
        };
        let call = |arguments| RequestedCall {
            id: Some("find".into()),
            name: "tools_find".into(),
            arguments: Some(arguments),
        };
        let mut selected = Vec::new();
        let broad = call(json!({"query":"  "}));
        let Effect::Found(data) = find_tools(&broad, &catalog, 3, &mut selected) else {
            panic!("expected discovery results");
        };
        assert_eq!(data["truncated"], true);
        assert_eq!(data["total_matches"], 3);
        assert_eq!(data["categories"], json!({"files":2,"history":1}));
        assert_eq!(data["matches"][0]["tool"], "history_search");
        let resumed = selection_from_exchange(
            &catalog,
            &ToolExchange {
                calls: vec![broad.clone()],
                results: vec![json!({"data":data})],
            },
        );
        assert_eq!(resumed.len(), 1);
        assert!(
            offer_tools(&resumed, 3, true)
                .iter()
                .any(|tool| tool.name == "tools_find")
        );

        selected.clear();
        let Effect::Found(data) = find_tools(&broad, &catalog, 2, &mut selected) else {
            panic!("expected discovery summary");
        };
        assert_eq!(data["matches"], json!([]));
        assert!(selected.is_empty());
        let narrow = call(json!({"category":"files","query":"notes_read"}));
        let Effect::Found(data) = find_tools(&narrow, &catalog, 2, &mut selected) else {
            panic!("expected a single match");
        };
        assert_eq!(data[0]["tool"], "notes_read");
        assert_eq!(selected.len(), 1);

        let filtered = call(json!({"query":"notes","category":"files"}));
        let Effect::Found(data) = find_tools(&filtered, &catalog, 2, &mut selected) else {
            panic!("expected a truncated filtered result");
        };
        assert_eq!(data["total_matches"], 2);
        assert!(data.get("categories").is_none());
    }
}
