//! Validate the complete tool list before persisting any side effects.
use super::*;
use crate::catalog::OfferedTool;
/// Rejected overflow calls and deferred media replies were never executed.
/// Count them identically when resuming from SQLite and continuing in memory.
pub(super) fn charged(status: &str) -> bool {
    !matches!(
        status,
        "reply_slot_reserved"
            | "tool_limit"
            | crate::model::AWAIT_ATTACHMENT_RESULT
            | crate::model::AWAIT_IMAGE_RESULT
    )
}

pub(super) struct Evaluation<'a> {
    pub inbox: &'a Inbox,
    pub request: &'a ModelRequest<'a>,
    pub catalog: &'a Catalog,
    pub origin: &'a Scope,
    pub private: &'a [OfferedTool],
    pub selection: &'a [CatalogTool],
    pub local_slots: usize,
    pub replies: &'a ReplyOptions,
    pub remaining: usize,
    pub turn_id: i64,
}
impl Evaluation<'_> {
    pub async fn evaluate<'step>(
        &self,
        step: &'step ModelStep,
        plain_reply: Option<&'step RequestedCall>,
        ids: &HashMap<Option<&str>, usize>,
        next_selection: &mut Vec<CatalogTool>,
    ) -> Result<Vec<ToolDecision<'step>>, String> {
        let Self {
            inbox,
            request,
            catalog,
            origin,
            private,
            selection,
            local_slots,
            replies,
            remaining,
            turn_id,
        } = *self;
        let unread = request.context.unread;
        let exchanges = request.exchanges;
        let timezone = request.context.timezone;
        let offered = request.tools;
        let mut decisions =
            Vec::with_capacity(step.calls.len() + usize::from(plain_reply.is_some()));
        // Even a parallel batch of reads must leave room for the closing send.
        let reserve = step.calls.iter().any(|call| call.name != "message_send")
            && !step
                .calls
                .iter()
                .take(remaining)
                .any(|call| call.name == "message_send");
        for (index, call) in step.calls.iter().enumerate() {
            let effect = if step.incomplete {
                Effect::Skip("incomplete")
            } else if !call.id.as_deref().is_some_and(|id| !id.is_empty())
                || ids[&call.id.as_deref()] != 1
            {
                Effect::Skip("invalid_call_id")
            } else if call.name == "turn_silent" && step.calls.len() != 1 {
                Effect::Skip("silent_must_be_alone")
            } else if index >= remaining {
                Effect::Skip("tool_limit")
            } else if reserve && index + 1 == remaining && remaining > 1 {
                Effect::Skip("reply_slot_reserved")
            } else if !offered.iter().any(|tool| tool.name == call.name) {
                if let Some(reason) = catalog.blocked.get(&call.name) {
                    Effect::Failed(reason)
                } else if let Some(tool) = catalog.tools.iter().find(|tool| tool.model_name == call.name) {
                    if !next_selection.iter().any(|existing| existing.model_name == tool.model_name) {
                        next_selection.insert(0, tool.clone());
                    }
                    Effect::FailedWith(
                        "tool_not_offered",
                        json!({
                            "tool": call.name,
                            "detail": "This tool is authorized and has been loaded into the menu for the next step. Call it again with its exact schema, or reply directly."
                        }),
                    )
                } else {
                    Effect::FailedWith(
                        "unknown_tool",
                        json!({
                            "tool": call.name,
                            "detail": "Unknown or unavailable tool name."
                        }),
                    )
                }
            } else if matches!(call.name.as_str(), platform_api::DOCS | platform_api::CALL) {
                match call.arguments.as_ref() {
                    Some(args) if call.name == platform_api::DOCS => {
                        platform_api::docs(catalog, origin, args)
                    }
                    Some(args) => platform_api::call(catalog, origin, args),
                    None => Effect::Failed("invalid_arguments"),
                }
            } else if matches!(call.name.as_str(), "web_fetch" | "web_download")
                && !catalog.web_browse
                && !call
                    .arguments
                    .as_ref()
                    .and_then(|args| args["url"].as_str())
                    .is_some_and(|url| {
                        tools::supplied_url(
                            url,
                            unread,
                            exchanges,
                            call.name == "web_download",
                        )
                    })
            {
                Effect::Failed("自主浏览未开启，请用本轮给出的域名、链接或搜索/已抓取页面返回的网址")
            } else if call.name == "tools_find" {
                tools::find_tools(call, catalog, local_slots, next_selection)
            } else if call.name == "attention_focus" {
                resolve_focus(inbox, origin, unread, catalog, call).await?
            } else if private.iter().any(|tool| tool.name == call.name) {
                if crate::inbox::life::is_tool(&call.name) {
                    schedule_effect(inbox, call, timezone).await?
                } else {
                    builtin_effect(call)
                }
            } else if let Some(tool) = selection.iter().find(|tool| tool.model_name == call.name) {
                match call.arguments.as_ref() {
                    None => Effect::FailedWith(
                        "invalid_arguments",
                        json!({"detail": "missing arguments object"}),
                    ),
                    Some(args)
                        if json_size_exceeds(
                            args,
                            if matches!(call.name.as_str(), "workspace_write" | "workspace_edit") {
                                64 * 1024
                            } else {
                                16 * 1024
                            },
                        ) =>
                    {
                        Effect::FailedWith(
                            "argument_too_large",
                            json!({
                                "detail": if matches!(call.name.as_str(), "workspace_write" | "workspace_edit") {
                                    "arguments exceed 64 KiB limit"
                                } else {
                                    "arguments exceed 16 KiB limit"
                                }
                            }),
                        )
                    }
                    Some(args) => match crate::catalog::validate_schema(args, &tool.spec.input_schema) {
                        Err(detail) => {
                            Effect::FailedWith("invalid_arguments", json!({"detail": detail}))
                        }
                        Ok(()) => {
                            let mut args = args.clone();
                            // Host-only provenance marker. Never accept this from a model.
                            if tool.target.client_id == "host:web"
                                && !args["url"].as_str().is_some_and(|url| {
                                    tools::supplied_url(
                                        url,
                                        unread,
                                        exchanges,
                                        call.name == "web_download",
                                    )
                                })
                            {
                                args["_browse"] = json!(true);
                            }
                            Effect::External(Box::new((tool.clone(), args)))
                        }
                    },
                }
            } else {
                builtin_effect(call)
            };
            decisions.push(ToolDecision {
                request: call,
                effect,
            });
        }
        if let Some(call) = plain_reply {
            decisions.push(ToolDecision {
                request: call,
                effect: builtin_effect(call),
            });
            tracing::info!(event = "turn.plain_reply_fallback", turn_id);
        }
        for decision in &mut decisions {
            if let Effect::Send(message) = &mut decision.effect
                && !replies.check(message)
            {
                decision.effect = Effect::FailedWith("invalid_arguments", json!({"detail": "message_send failed reply capability check"}));
            }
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

        Ok(decisions)
    }
}
async fn schedule_effect(
    inbox: &Inbox,
    call: &RequestedCall,
    zone: &str,
) -> Result<Effect, String> {
    let Some(args) = call.arguments.as_ref() else {
        return Ok(Effect::Failed("invalid_arguments"));
    };
    if call.name == "schedule_read" {
        let (today, clock) =
            crate::inbox::life::local(jiff::Timestamp::now().as_millisecond(), zone);
        let Some(date) =
            crate::inbox::life::target_date(args["day"].as_str().unwrap_or("today"), today)
        else {
            return Ok(Effect::Failed("invalid_day"));
        };
        return Ok(
            match inbox
                .life_day(date, today)
                .await
                .map_err(|e| e.to_string())?
            {
                Some(day) => {
                    let mut result = day.choices();
                    if date == today {
                        result["current_slot"] = json!(day.current_slot(&clock));
                    }
                    Effect::Found(result)
                }
                None => Effect::Failed("schedule_unavailable"),
            },
        );
    }
    Ok(
        serde_json::from_value(args.clone()).map_or(Effect::Failed("invalid_arguments"), |c| {
            Effect::Activity(c, zone.into(), call.name == "activity_change")
        }),
    )
}

pub(crate) fn builtin_effect(call: &RequestedCall) -> Effect {
    let Some(args) = &call.arguments else {
        return Effect::FailedWith("invalid_arguments", json!({"detail": "invalid arguments for tool"}));
    };
    match call.name.as_str() {
        "turn_silent" if args.as_object().is_some_and(|o| o.is_empty()) => Effect::Disengage,
        "message_send" => {
            OutgoingMessage::from_call(args).map_or(Effect::FailedWith("invalid_arguments", json!({"detail": "invalid arguments for tool"})), Effect::Send)
        }
        "image_open" => {
            let Some(map) = args.as_object().filter(|args| args.len() == 1) else {
                return Effect::FailedWith("invalid_arguments", json!({"detail": "invalid arguments for tool"}));
            };
            if let Some(id) = map
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| id.len() <= 40 && parse_image_id(id).is_some())
            {
                Effect::Found(json!({"id":id,"image_status":"requested"}))
            } else if let Some(list) = map.get("ids").and_then(Value::as_array) {
                if list.is_empty() || list.len() > crate::media::MAX_IMAGES_PER_TURN {
                    return Effect::FailedWith("invalid_arguments", json!({"detail": "invalid arguments for tool"}));
                }
                let mut ids = Vec::with_capacity(list.len());
                for item in list {
                    let Some(id) = item
                        .as_str()
                        .filter(|id| id.len() <= 40 && parse_image_id(id).is_some())
                    else {
                        return Effect::FailedWith("invalid_arguments", json!({"detail": "invalid arguments for tool"}));
                    };
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                }
                Effect::Found(json!({"ids":ids,"image_status":"requested"}))
            } else {
                Effect::FailedWith("invalid_arguments", json!({"detail": "invalid arguments for tool"}))
            }
        }
        "memory_manage" => {
            let Some(mut params) = args.as_object().cloned() else {
                return Effect::FailedWith("invalid_arguments", json!({"detail": "invalid arguments for tool"}));
            };
            let operation = params.remove("operation");
            let params = Value::Object(params);
            match operation.as_ref().and_then(Value::as_str) {
                Some("remember") => serde_json::from_value(params)
                    .map_or(Effect::FailedWith("invalid_arguments", json!({"detail": "invalid arguments for tool"})), Effect::Memory),
                Some("schedule") => serde_json::from_value(params)
                    .map_or(Effect::FailedWith("invalid_arguments", json!({"detail": "invalid arguments for tool"})), Effect::FollowUp),
                Some("close") if params.as_object().is_some_and(|args| args.len() == 1) => {
                    params["id"]
                        .as_i64()
                        .filter(|id| *id > 0)
                        .map_or(Effect::FailedWith("invalid_arguments", json!({"detail": "invalid arguments for tool"})), Effect::FollowUpClose)
                }
                _ => Effect::FailedWith("invalid_arguments", json!({"detail": "invalid arguments for tool"})),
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
                _ => Effect::FailedWith("invalid_arguments", json!({"detail": "invalid arguments for tool"})),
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
                _ => Effect::FailedWith("invalid_arguments", json!({"detail": "invalid arguments for tool"})),
            }
        }
        "contact_preference" => {
            let pref = serde_json::from_value::<ContactPreference>(args.clone()).ok();
            match pref {
                Some(ContactPreference::Snooze { hours }) if !(1..=8760).contains(&hours) => {
                    Effect::FailedWith("invalid_arguments", json!({"detail": "invalid arguments for tool"}))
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
                _ => Effect::FailedWith("invalid_arguments", json!({"detail": "invalid arguments for tool"})),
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
            .map_or(Effect::FailedWith("invalid_arguments", json!({"detail": "invalid arguments for tool"})), Effect::Watch),
        _ => Effect::FailedWith("unknown_tool", json!({"detail": "unknown tool name"})),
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
        .filter(|request| request.query.len() <= 256 && request.seconds <= 86_400)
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
