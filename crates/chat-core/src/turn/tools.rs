//! Per-turn tool discovery, initial hints and continuation selection.
use super::{Effect, RequestedCall};
use crate::{
    catalog::{
        Catalog, CatalogTool, EffectKind, OfferedTool, Scope, ToolSpec, contact_tools, memory_tool,
    },
    event::Event,
    model::ToolExchange,
};
use serde_json::json;
use std::collections::BTreeMap;

/// Register only eligible private built-ins for search. They are executed by
/// finish_turn and never routed to an adapter or a workspace worker.
pub(super) fn register_private(
    catalog: &mut Catalog,
    scope: &Scope,
    allowed: &[String],
) -> Vec<OfferedTool> {
    let mut tools: Vec<_> = std::iter::once(memory_tool())
        .chain(contact_tools())
        .filter(|tool| allowed.contains(&tool.name))
        .collect();
    tools.sort_by_key(|tool| tool.name == "contact_remember");
    for tool in &tools {
        catalog.tools.push(CatalogTool {
            model_name: tool.name.clone(),
            platform: "core".into(),
            target: Scope {
                client_id: "host:turn".into(),
                ..scope.clone()
            },
            spec: ToolSpec {
                id: tool.name.clone(),
                category: if tool.name == "memory_manage" {
                    "memory"
                } else {
                    "contact"
                }
                .into(),
                description: tool.description.clone(),
                input_schema: tool.schema.clone(),
                output_schema: json!({"type":"null"}),
                effect: EffectKind::Write,
                activity_kind: None,
                min_role: None,
                usage: String::new(),
            },
        });
    }
    tools
}

/// Give the model useful search terms without advertising disabled capabilities
/// or attaching every schema to an ordinary conversation.
pub(super) fn discovery_hints(catalog: &Catalog, offered: &mut [OfferedTool]) {
    let Some(find) = offered.iter_mut().find(|tool| tool.name == "tools_find") else {
        return;
    };
    for (name, hint) in [
        ("history_search", " history_search: this conversation."),
        (
            crate::inbox::GLOBAL_MEMORY_TOOL,
            " memory_search: other chats and own activity.",
        ),
        (
            "memory_manage",
            " memory_manage: preferences and follow-ups.",
        ),
        (
            crate::catalog::ATTACHMENT_SAVE,
            " attachment_save: incoming files.",
        ),
        (crate::catalog::IMAGE_GENERATE, " image_generate: drawing."),
        ("web_search", " web_search: public web."),
        ("web_fetch", " web_fetch: read HTTPS pages."),
        ("workspace_search", " workspace_search: find files or text."),
        (
            "workspace_exec",
            " workspace_exec: read-only virtual terminal.",
        ),
        (
            "workspace_organize",
            " workspace_organize: create, copy or move files.",
        ),
    ] {
        if catalog
            .tools
            .iter()
            .any(|tool| !tool.is_adapter() && tool.model_name == name)
        {
            find.description.push_str(hint);
        }
    }
    if catalog
        .tools
        .iter()
        .any(|tool| tool.target.client_id == "host:turn" && tool.spec.category == "contact")
    {
        find.description
            .push_str(" Category contact: proactive contact preferences, thoughts or invitations.");
    }
}

fn message_text(event: &Event) -> impl Iterator<Item = &str> {
    event.content["text"].as_str().into_iter().chain(
        event.content["parts"]
            .as_array()
            .into_iter()
            .flatten()
            .take(crate::media::MAX_PARTS_PER_EVENT)
            .filter(|part| part["type"] == "text")
            .filter_map(|part| part["text"].as_str()),
    )
}

/// Do not let untrusted content construct a destination or add query parameters.
/// A fetched page, a file, another conversation or the model itself cannot supply a link.
pub(super) fn supplied_url(url: &str, unread: &[Event], exchanges: &[ToolExchange]) -> bool {
    if !url.starts_with("https://") || url.len() > 2048 || url.chars().any(char::is_whitespace) {
        return false;
    }
    unread
        .iter()
        .filter(|e| matches!(e.kind.as_str(), "message" | "message.edit"))
        .flat_map(message_text)
        .any(|text| {
            text.match_indices(url).any(|(start, _)| {
                text[start + url.len()..]
                    .chars()
                    .next()
                    .is_none_or(|c| c.is_whitespace() || "。，！；、）】》？’”]>)`\"".contains(c))
            })
        })
        || exchanges.iter().any(|step| {
            step.calls.iter().zip(&step.results).any(|(call, result)| {
                call.name == "web_search"
                    && result["status"] == "succeeded"
                    && result["data"]["results"]
                        .as_array()
                        .is_some_and(|hits| hits.iter().any(|hit| hit["url"] == url))
            })
        })
}

pub(super) fn reply_topic(events: &[Event]) -> String {
    events
        .iter()
        .rev()
        .take(6)
        .flat_map(message_text)
        .flat_map(|t| t.chars().take(500).chain([' ']))
        .take(1500)
        .collect()
}

pub(super) fn select(
    catalog: &Catalog,
    unread: &[Event],
    exchanges: &[ToolExchange],
    limit: usize,
) -> Vec<CatalogTool> {
    let mut selection = resume_selection(catalog, exchanges);
    catalog.select_attachment_tools(unread, &mut selection);
    if exchanges.is_empty() && limit >= 2 {
        let text = unread
            .iter()
            .filter(|event| event.kind == "message")
            .flat_map(message_text)
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        // Hints only prioritize already-authorized tools. The model still decides.
        for (name, cues) in [
            (
                "contact_preference",
                &[
                    "主动找",
                    "主动联系",
                    "主动发",
                    "别打扰",
                    "不要打扰",
                    "少找我",
                    "多找我",
                    "stop messaging",
                    "check in",
                ][..],
            ),
            (
                "contact_relationship",
                &["主动找", "主动联系", "主动发", "有空找我", "check in"][..],
            ),
            (
                "memory_manage",
                &[
                    "记住",
                    "记一下",
                    "记得提醒",
                    "提醒我",
                    "remember this",
                    "remind me",
                ][..],
            ),
        ] {
            if cues.iter().any(|cue| text.contains(cue))
                && let Some(tool) = catalog.tools.iter().find(|tool| tool.model_name == name)
            {
                selection.push(tool.clone());
            }
        }
        let ranked = crate::catalog::intent::rank(&text);
        for name in ranked.iter().rev() {
            if let Some(tool) = catalog
                .tools
                .iter()
                .find(|tool| tool.model_name == *name && !tool.is_adapter())
            {
                selection.retain(|entry| entry.model_name != *name);
                selection.insert(0, tool.clone());
            }
        }
        if [
            "额度",
            "预算",
            "还能画",
            "剩几张",
            "运行状态",
            "服务状态",
            "quota",
            "budget",
            "runtime_status",
        ]
        .iter()
        .any(|cue| text.contains(cue))
            && let Some(tool) = catalog
                .tools
                .iter()
                .find(|t| t.target.client_id == "host:status")
        {
            selection.insert(0, tool.clone());
        }
        let asks_activity = ranked.contains(&"memory_search")
            || [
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
            if limit >= 5
                && !(activity_offered && name == "history_search")
                && cues.iter().any(|cue| text.contains(cue))
                && !selection.iter().any(|selected| selected.model_name == name)
                && let Some(tool) = catalog.tools.iter().find(|tool| tool.model_name == name)
            {
                selection.push(tool.clone());
            }
        }
    }
    selection
}

/// Re-evaluate after each step, including immediately completed actions.
pub(super) fn prefer_next(
    catalog: &Catalog,
    exchanges: &[ToolExchange],
    selection: &mut Vec<CatalogTool>,
) {
    let Some(last) = exchanges.last() else { return };
    for (call, result) in last.calls.iter().zip(&last.results) {
        if result["status"] != "succeeded" {
            continue;
        }
        let next = match call.name.as_str() {
            crate::catalog::IMAGE_GENERATE => "workspace.upload",
            "workspace_search" => "workspace.read",
            "web_search" => "web_fetch",
            _ => continue,
        };
        if let Some(tool) = catalog
            .tools
            .iter()
            .find(|t| t.spec.id == next && t.target.client_id.starts_with("host:"))
            && !selection.iter().any(|t| t.model_name == tool.model_name)
        {
            selection.insert(0, tool.clone());
        }
    }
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

pub(super) fn find_tools(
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

#[cfg(test)]
mod discovery_tests {
    use super::*;
    use crate::catalog::offer_tools;

    #[test]
    fn fetch_only_accepts_user_links_or_exact_search_hits() {
        let event:Event=serde_json::from_value(json!({"account":"bot","actor":"a","kind":"message",
            "external_event_id":"e","conversation":"room","content":{"parts":[{"type":"text","text":"看看https://example.org/a。"}]}})).unwrap();
        let events = [event];
        assert!(supplied_url("https://example.org/a", &events, &[]));
        assert!(!supplied_url("https://example.org/a?extra=1", &events, &[]));
        assert!(!supplied_url("https://example.org", &events, &[]));
        let mut exchange = ToolExchange {
            calls: vec![RequestedCall {
                id: Some("1".into()),
                name: "web_search".into(),
                arguments: None,
            }],
            results: vec![
                json!({"status":"succeeded","data":{"results":[{"url":"https://example.org/b"}]}}),
            ],
        };
        assert!(supplied_url(
            "https://example.org/b",
            &events,
            std::slice::from_ref(&exchange)
        ));
        exchange.calls[0].name = "web_fetch".into();
        assert!(!supplied_url("https://example.org/b", &events, &[exchange]));
    }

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
        let mut offered = offer_tools(&[], 3, true);
        discovery_hints(&catalog, &mut offered);
        assert!(offered[0].description.contains("history_search"));
        assert!(!offered[0].description.contains("memory_search"));
        assert!(!offered[0].description.contains("image_generate"));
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
