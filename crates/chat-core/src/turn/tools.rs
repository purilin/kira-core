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
        .chain(crate::inbox::life::tools())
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
                category: if crate::inbox::life::is_tool(&tool.name) {
                    "schedule"
                } else if tool.name == "memory_manage" {
                    "memory"
                } else {
                    "contact"
                }
                .into(),
                description: tool.description.clone(),
                input_schema: tool.schema.clone(),
                output_schema: json!({"type":"null"}),
                effect: if tool.name == "schedule_read" {
                    EffectKind::Read
                } else {
                    EffectKind::Write
                },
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
    let visible: std::collections::HashSet<String> =
        offered.iter().map(|tool| tool.name.clone()).collect();
    let Some(find) = offered.iter_mut().find(|tool| tool.name == "tools_find") else {
        return;
    };
    for (name, hint) in [
        ("audio_transcribe", " audio_transcribe: 转写工作区音频。"),
        ("mcp_list", " mcp_list / mcp_call: 查询已授权的只读扩展。"),
        ("intent_read", " intent_read: 查看私聊里的后台任务及结果。"),
        ("intent_manage", " intent_manage: 稍后处理、研究、订阅。"),
        ("history_search", " history_search: this conversation."),
        ("schedule_read", " schedule_read: 查看自己的日程。"),
        (
            "schedule_plan",
            " schedule_plan / activity_change: 调整虚拟日程。",
        ),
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
            " attachment_save: incoming files or stickers.",
        ),
        (
            "workspace_save_sticker",
            " workspace_save_sticker: save a workspace or generated image as a reusable sticker.",
        ),
        (
            crate::catalog::IMAGE_GENERATE,
            " image_generate: 画图、图生图和改图。",
        ),
        ("web_search", " web_search: public web."),
        ("web_fetch", " web_fetch: read HTTPS pages."),
        ("web_download", " web_download: download public HTTPS files into download/."),
        ("workspace_list", " workspace_list: list workspace directories and files with size and modified time."),
        ("workspace_write", " workspace_write: create or append workspace notes and files."),
        ("workspace_edit", " workspace_edit: edit existing UTF-8 text files in the workspace."),
        ("workspace_move", " workspace_move: move or rename workspace files."),
        ("workspace_archive", " workspace_archive: safely archive mistaken or obsolete files into archive/."),
        ("workspace_search", " workspace_search: find files or text."),
    ] {
        if !visible.contains(name)
            && catalog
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

// Keep denied capabilities separate from the executable selection, including
// on a resumed turn. Only report relevant local names and coarse reasons.
fn relevant(name: &str, query: &str) -> bool {
    let aliases: &[&str] = match name {
        "image_generate" => &[
            "画",
            "绘",
            "生图",
            "改图",
            "修图",
            "参考图",
            "换背景",
            "img2img",
            "生成图",
            "图片生成",
            "draw",
            "image",
            "illustrat",
        ],
        "voice" => &["语音", "朗读", "念给", "tts", "voice", "speech"],
        "web_fetch" => &[
            "网页", "网址", "链接", "网站", "打开", "访问", "url", "https://", "browse",
        ],
        "web_download" => &[
            "下载", "download", "保存文件", "拉取", "压缩包", "链接", "url", "https://",
        ],
        "workspace_list" => &["列出", "目录", "有哪些文件", "看看文件", "list", "files"],
        "workspace_write" => &["写入", "新建笔记", "记笔记", "保存笔记", "write", "note"],
        "workspace_edit" => &["编辑", "修改", "更新笔记", "改一下", "替换", "edit", "update"],
        "workspace_archive" => &["归档", "删除", "删掉", "移除", "清理", "archive", "delete"],
        "workspace_move" => &["移动", "归档", "重命名", "改名", "整理", "move", "rename"],
        "web_search" => &["搜索", "联网", "上网", "搜一下", "网上", "search"],
        "audio_transcribe" => &["语音转文字", "听录音", "转写", "音频", "transcribe"],
        "mcp_list" | "mcp_call" => &["mcp", "外接工具", "扩展服务"],
        "intent_read" => &["任务", "进度", "研究结果", "挂念", "订阅"],
        "intent_manage" => &["任务", "订阅", "有空", "研究", "稍后", "监听", "后台"],
        "history_search" => &["聊天记录", "历史"],
        "attachment_save" => &["附件", "保存图片", "表情", "表情包", "存表情", "收藏表情"],
        "workspace_save_sticker" => &["表情", "表情包", "存表情", "收藏表情", "sticker"],
        "workspace_upload" => &["上传", "发送文件", "发文件", "upload"],
        "workspace_image" => &["图片处理", "裁剪", "缩放", "转码"],
        "workspace_document" => &["读取文档", "表格", "pdf", "docx", "xlsx"],
        "image_open" => &["看图", "识图"],
        "runtime_status" => &["预算", "运行状态", "额度"],
        _ => &[],
    };
    query.contains(name) || aliases.iter().any(|term| query.contains(term))
}

pub(super) fn access_hints(catalog: &Catalog, unread: &[Event], offered: &mut [OfferedTool]) {
    if catalog.blocked.is_empty() {
        return;
    }
    let text = reply_topic(unread).to_lowercase();
    let mut hints = Vec::new();
    for (name, reason) in &catalog.blocked {
        if relevant(name, &text)
            || (name == "voice"
                && unread
                    .last()
                    .is_some_and(|e| e.conversation_options.prefer_voice))
        {
            hints.push(format!("{name}={reason}"));
        }
    }
    if !hints.is_empty()
        && let Some(tool) = offered.iter_mut().find(|t| t.name == "message_send")
    {
        tool.description.push_str(&format!(
            " 本轮不可用：{}。若对方明确请求，简短说明受限原因，勿误称没有这个功能。",
            hints.join(", ")
        ));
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

/// Restricted mode allows a literal link or bare domain/path, never parameters
/// invented by the model. An optional scheme and trailing root slash are benign.
pub(super) fn supplied_url(
    url: &str,
    unread: &[Event],
    exchanges: &[ToolExchange],
    allow_fetched_links: bool,
) -> bool {
    let bare = url.strip_prefix("https://").unwrap_or(url);
    if bare.is_empty()
        || bare.contains("://")
        || bare.starts_with('/')
        || url.len() > 2048
        || url.chars().any(char::is_whitespace)
    {
        return false;
    }
    let bare = if bare.trim_end_matches('/').contains('/') || bare.contains(['?', '#']) {
        bare
    } else {
        bare.strip_suffix('/').unwrap_or(bare)
    };
    unread
        .iter()
        .filter(|e| matches!(e.kind.as_str(), "message" | "message.edit" | "interaction"))
        .flat_map(message_text)
        .any(|text| {
            text.match_indices(bare).any(|(start, _)| {
                let prefix = text[..start]
                    .strip_suffix("https://")
                    .unwrap_or(&text[..start]);
                let suffix = &text[start + bare.len()..];
                let suffix = if bare.contains('/') {
                    suffix
                } else {
                    suffix.strip_prefix('/').unwrap_or(suffix)
                };
                prefix
                    .chars()
                    .next_back()
                    .is_none_or(|c| c.is_whitespace() || !c.is_ascii() || "([<`\"'".contains(c))
                    && suffix.chars().next().is_none_or(|c| {
                        c.is_whitespace() || "。，！；、）】》？’”]>)`\"'".contains(c)
                    })
            })
        })
        || exchanges.iter().any(|step| {
            step.calls.iter().zip(&step.results).any(|(call, result)| {
                if result["status"] != "succeeded" {
                    return false;
                }
                if call.name == "web_search" {
                    return result["data"]["results"]
                        .as_array()
                        .is_some_and(|hits| hits.iter().any(|hit| hit["url"] == url));
                }
                if allow_fetched_links && call.name == "web_fetch" {
                    return result["data"]["url"] == url
                        || result["data"]["links"]
                            .as_array()
                            .is_some_and(|links| links.iter().any(|link| link["url"] == url));
                }
                false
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
        if [
            "日程",
            "今天的安排",
            "明天的安排",
            "明天有空",
            "活动安排",
            "schedule",
        ]
        .iter()
        .any(|cue| text.contains(cue))
            && let Some(tool) = catalog
                .tools
                .iter()
                .find(|t| t.model_name == "schedule_read")
        {
            selection.push(tool.clone());
        }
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
                "intent_read",
                &["任务", "进度", "研究得", "研究结果", "订阅列表", "完成了吗"][..],
            ),
            (
                "intent_manage",
                &[
                    "有空",
                    "帮我研究",
                    "后台任务",
                    "取消任务",
                    "稍后整理",
                    "订阅",
                    "监控网页",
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
                selection.insert(0, tool.clone());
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
                    "画只",
                    "画幅",
                    "帮我画",
                    "绘制",
                    "生成图",
                    "图片生成",
                    "生图",
                    "出图",
                    "配图",
                    "插画",
                    "做一张图",
                    "draw",
                    "paint",
                    "sketch",
                    "generate image",
                    "generate an image",
                    "create image",
                    "create an image",
                    "make an image",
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
        // Tier-1 core tools are always visible in Step 0 whenever enabled and
        // authorized, eliminating fragile keyword gating on fuzzy requests.
        const CORE_TOOLS: &[&str] = &[
            "web_search",
            "web_fetch",
            crate::catalog::IMAGE_GENERATE,
            "workspace_read",
            "workspace_search",
            "workspace_upload",
            "history_search",
            crate::inbox::GLOBAL_MEMORY_TOOL,
        ];
        for name in CORE_TOOLS {
            if !selection.iter().any(|selected| selected.model_name == *name)
                && let Some(tool) = catalog
                    .tools
                    .iter()
                    .find(|tool| !tool.is_adapter() && tool.model_name == *name)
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
            crate::catalog::IMAGE_GENERATE if result["data"]["sent_to_chat"] != true => {
                "workspace.upload"
            }
            "workspace_search" | "workspace_list" => "workspace.read",
            "web_search" => "web_fetch",
            "web_fetch" => "web_download",
            "web_download" => "workspace.move",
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
    let mut merged = Vec::new();
    for exchange in exchanges.iter().rev() {
        for tool in selection_from_exchange(catalog, exchange) {
            if !merged
                .iter()
                .any(|existing: &CatalogTool| existing.model_name == tool.model_name)
            {
                merged.push(tool);
            }
        }
    }
    merged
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
        return Effect::FailedWith("invalid_arguments", json!({"detail": "invalid tools_find arguments"}));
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
        return Effect::FailedWith("invalid_arguments", json!({"detail": "invalid tools_find arguments"}));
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
    let lower = query.to_lowercase();
    let ranked = crate::catalog::intent::rank(&lower);
    let mut blocked = Vec::new();
    for (name, reason) in &catalog.blocked {
        let category = match name.as_str() {
            "image_generate" | "image_open" => "images",
            "voice" => "voice",
            "web_search" | "web_fetch" | "web_download" => "web",
            "history_search" => "history",
            "runtime_status" => "status",
            "memory_manage" => "memory",
            name if name.starts_with("attention_") => "attention",
            name if name.starts_with("contact_") => "contact",
            _ => "files",
        };
        let filter = search
            .category
            .as_deref()
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        let fits = filter.is_empty()
            || filter == category
            || relevant(name, &filter)
            || matches!(
                (category, filter.as_str()),
                ("files", "workspace" | "工作区" | "文件") | ("web", "联网" | "网页")
            );
        if fits
            && (lower.is_empty()
                || relevant(name, &lower)
                || ranked.contains(&name.as_str())
                || name.contains(&lower)
                || lower == category)
        {
            blocked.push(json!({"tool":name,"reason":reason}));
        }
    }
    if !blocked.is_empty() {
        return Effect::Found(json!({"matches":matches,"total_matches":total_matches,
            "truncated":matches.len()<total_matches,"categories":categories,"blocked":blocked,
            "hint":"blocked 是当前受限的功能。权限不足、服务未配置、平台不支持与没有此工具不同。不要尝试绕过。"}));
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
        assert!(supplied_url("https://example.org/a", &events, &[], false));
        assert!(!supplied_url("https://example.org/a?extra=1", &events, &[], false));
        assert!(!supplied_url("https://example.org", &events, &[], false));
        assert!(!supplied_url("https://ample.org/a", &events, &[], false));
        let bare: Event =
            serde_json::from_value(json!({"account":"bot","actor":"a","kind":"message",
            "external_event_id":"e","conversation":"room","content":{"text":"看看example.org。"}}))
            .unwrap();
        assert!(supplied_url("https://example.org/", &[bare], &[], false));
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
            std::slice::from_ref(&exchange),
            false,
        ));
        exchange.calls[0].name = "web_fetch".into();
        exchange.results = vec![json!({
            "status": "succeeded",
            "data": {
                "url": "https://example.org/page",
                "links": [{"url": "https://example.org/file.zip"}]
            }
        })];
        // Restricted web_fetch still blocks multi-hop links, while web_download trusts fetched links.
        assert!(!supplied_url(
            "https://example.org/file.zip",
            &events,
            std::slice::from_ref(&exchange),
            false,
        ));
        assert!(supplied_url(
            "https://example.org/file.zip",
            &events,
            &[exchange],
            true,
        ));
    }

    #[test]
    fn blocked_discovery_explains_denial_without_granting_or_disclosing_schema() {
        let mut catalog = Catalog::default();
        catalog
            .blocked
            .insert("image_generate".into(), "permission_denied");
        let mut selection = Vec::new();
        let call = RequestedCall {
            id: Some("1".into()),
            name: "tools_find".into(),
            arguments: Some(json!({"query":"画图"})),
        };
        let Effect::Found(data) = find_tools(&call, &catalog, 5, &mut selection) else {
            panic!()
        };
        assert_eq!(data["blocked"][0]["reason"], "permission_denied");
        assert!(selection.is_empty());
        assert!(!data.to_string().contains("input_schema"));
        let resumed = selection_from_exchange(
            &catalog,
            &ToolExchange {
                calls: vec![call],
                results: vec![json!({"status":"succeeded","data":data})],
            },
        );
        assert!(resumed.is_empty());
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

    #[test]
    fn core_tools_are_offered_without_keyword_cues_and_schema_errors_include_field() {
        let catalog = Catalog {
            tools: [
                ("host:image_generation", crate::catalog::IMAGE_GENERATE, "images"),
                ("host:search", "web_search", "web"),
                ("host:status", "runtime_status", "status"),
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
                    "input_schema":{"type":"object","properties":{"prompt":{"type":"string"}},"required":["prompt"],"additionalProperties":false},
                    "output_schema":{"type":"object"},"effect":"read"
                }))
                .unwrap(),
            })
            .to_vec(),
            ..Catalog::default()
        };
        let fuzzy: Event = serde_json::from_value(json!({
            "account":"bot","actor":"a","kind":"message",
            "external_event_id":"e","conversation":"room",
            "content":{"text":"帮我弄个好看点的头像"}
        }))
        .unwrap();
        let selected = select(&catalog, &[fuzzy], &[], 16);
        let names: Vec<_> = selected.iter().map(|t| t.model_name.as_str()).collect();
        assert!(names.contains(&"image_generate"));
        assert!(names.contains(&"web_search"));
        assert!(!names.contains(&"runtime_status"));

        let schema = &catalog.tools[0].spec.input_schema;
        let err = crate::catalog::validate_schema(&json!({}), schema).unwrap_err();
        assert!(err.contains("prompt"), "{err}");
        let err = crate::catalog::validate_schema(&json!({"prompt":"ok","extra":1}), schema).unwrap_err();
        assert!(err.contains("extra"), "{err}");
    }
}
