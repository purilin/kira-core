pub(crate) mod intent;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    pub client_id: String,
    pub account: String,
    pub conversation: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectKind {
    Read,
    Write,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    Published,
    Commented,
    Reacted,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolSpec {
    pub id: String,
    pub category: String,
    pub description: String,
    pub input_schema: Value,
    pub output_schema: Value,
    pub effect: EffectKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_kind: Option<ActivityKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_role: Option<crate::permissions::Role>,
    #[serde(default)]
    pub usage: String,
}

impl ToolSpec {
    pub fn is_valid(&self) -> bool {
        !self.id.is_empty()
            && self.id.len() <= 64
            && self
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            && !self.category.is_empty()
            && self.category.len() <= 64
            && !self.description.is_empty()
            && self.description.len() <= 512
            && self.usage.len() <= 1024
            && (self.activity_kind.is_none() || self.effect == EffectKind::Write)
            && self.input_schema["type"] == "object"
            && valid_schema(&self.input_schema, 0)
            && valid_schema(&self.output_schema, 0)
    }
}

#[derive(Clone, Debug)]
pub struct CatalogTool {
    pub model_name: String,
    pub platform: String,
    pub target: Scope,
    pub spec: ToolSpec,
}

impl CatalogTool {
    pub(crate) fn is_adapter(&self) -> bool {
        !self.target.client_id.starts_with("host:") && !self.target.client_id.starts_with("plugin:")
    }
}

#[derive(Clone, Serialize)]
pub struct PlatformActivity {
    pub platform: String,
    pub account: String,
    pub conversation: String,
    pub unread: u32,
}

#[derive(Clone, Default)]
pub struct Catalog {
    pub platforms: Vec<String>,
    pub activity: Vec<PlatformActivity>,
    pub tools: Vec<CatalogTool>,
    /// Only public names of built-in features, never schemas, plugin or route details.
    pub blocked: std::collections::BTreeMap<String, &'static str>,
    pub web_browse: bool,
}

impl Catalog {
    pub fn find(
        &self,
        platform: Option<&str>,
        category: Option<&str>,
        account: Option<&str>,
        conversation: Option<&str>,
        query: &str,
    ) -> impl Iterator<Item = &CatalogTool> {
        let query = query.to_lowercase();
        self.tools.iter().filter(move |tool| {
            platform.is_none_or(|value| tool.platform == value)
                && category.is_none_or(|value| tool.spec.category == value)
                && account.is_none_or(|value| tool.target.account == value)
                && conversation.is_none_or(|value| tool.target.conversation == value)
                && (query.is_empty()
                    || (!tool.is_adapter() && tool.model_name.eq_ignore_ascii_case(&query))
                    || [&tool.spec.id, &tool.spec.description, &tool.spec.usage]
                        .iter()
                        .any(|value| value.to_lowercase().contains(&query)))
        })
    }

    pub(crate) fn find_local(
        &self,
        platform: Option<&str>,
        category: Option<&str>,
        account: Option<&str>,
        conversation: Option<&str>,
        query: &str,
    ) -> Vec<&CatalogTool> {
        use crate::inbox::GLOBAL_MEMORY_TOOL;

        let query = query.trim().to_lowercase();
        let category = category.map(|category| category.trim().to_lowercase());
        let category = match category.as_deref() {
            Some("绘图" | "画图" | "图片" | "图生图" | "image") => Some("images"),
            Some("历史" | "聊天记录") => Some("history"),
            Some("记忆") => Some("memory"),
            Some("文件" | "工作区" | "workspace") => Some("files"),
            Some("联网" | "网页" | "网络") => Some("web"),
            value => value.filter(|value| !value.is_empty()),
        };
        let wants_memory = [
            "memory",
            "memories",
            "self_activity",
            "活动足迹",
            "本人活动",
            "other chat",
            "another chat",
            "other account",
            "other platform",
            "another platform",
            "across conversation",
            "cross-conversation",
            "跨会话",
            "跨平台",
            "其他平台",
            "另一个账号",
            "别的账号",
            "其他会话",
            "别的会话",
            "别的聊天",
            "记忆",
        ]
        .iter()
        .any(|word| query.contains(word));
        let wants_history = [
            "history",
            "chat log",
            "chat record",
            "previous messages",
            "历史",
            "聊天记录",
            "消息记录",
            "过去的消息",
            "上次聊",
            "之前聊",
        ]
        .iter()
        .any(|word| query.contains(word));

        // A scope-specific query can disambiguate the two related discovery categories.
        let mut results = Vec::new();
        for (wanted, name) in [
            (wants_memory, GLOBAL_MEMORY_TOOL),
            (wants_history, "history_search"),
        ] {
            if wanted
                && matches!(category, None | Some("history" | "memory"))
                && let Some(tool) = self
                    .find(platform, None, account, conversation, name)
                    .find(|tool| !tool.is_adapter() && tool.model_name == name)
            {
                results.push(tool);
            }
        }
        for name in intent::rank(&query) {
            if !results.iter().any(|t| t.model_name == name)
                && let Some(tool) = self
                    .find(platform, category, account, conversation, name)
                    .find(|tool| !tool.is_adapter() && tool.model_name == name)
            {
                results.push(tool);
            }
        }
        for tool in self
            .find(platform, category, account, conversation, &query)
            .filter(|tool| !tool.is_adapter())
        {
            if !results
                .iter()
                .any(|existing| existing.model_name == tool.model_name)
            {
                results.push(tool);
            }
        }
        results
    }
}

// These are the JSON Schema keywords supported by the v1 capability manifest.
fn valid_schema(schema: &Value, depth: usize) -> bool {
    let Some(schema) = schema.as_object() else {
        return false;
    };
    if depth > 8
        || schema.len() > 16
        || !schema.keys().all(|key| {
            matches!(
                key.as_str(),
                "type"
                    | "properties"
                    | "required"
                    | "items"
                    | "additionalProperties"
                    | "description"
                    | "enum"
                    | "minimum"
                    | "maximum"
                    | "minLength"
                    | "maxLength"
                    | "maxItems"
            )
        })
    {
        return false;
    }
    if !matches!(
        schema.get("type").and_then(Value::as_str),
        Some("object" | "array" | "string" | "number" | "integer" | "boolean" | "null")
    ) {
        return false;
    }
    schema.iter().all(|(key, value)| match key.as_str() {
        "properties" => value.as_object().is_some_and(|fields| {
            fields.len() <= 32
                && fields
                    .values()
                    .all(|schema| valid_schema(schema, depth + 1))
        }),
        "items" => valid_schema(value, depth + 1),
        "required" => value
            .as_array()
            .is_some_and(|items| items.iter().all(Value::is_string)),
        "enum" => value.as_array().is_some_and(|items| !items.is_empty()),
        "additionalProperties" => value.is_boolean(),
        "minimum" | "maximum" => value.is_number(),
        "minLength" | "maxLength" | "maxItems" => value.as_u64().is_some(),
        "description" => value.is_string(),
        "type" => true,
        _ => false,
    })
}

pub fn matches_schema(value: &Value, schema: &Value) -> bool {
    validate_schema(value, schema).is_ok()
}

/// Validate a JSON value against a supported subset of JSON Schema and return
/// a concise, non-sensitive field-level error message on mismatch.
pub fn validate_schema(value: &Value, schema: &Value) -> Result<(), String> {
    validate_schema_at(value, schema, "")
}

fn validate_schema_at(value: &Value, schema: &Value, path: &str) -> Result<(), String> {
    let field_label = |p: &str| {
        if p.is_empty() {
            "arguments".to_string()
        } else {
            format!("field '{p}'")
        }
    };
    let expected_type = schema["type"].as_str().unwrap_or("unknown");
    let type_matches = match expected_type {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => value.is_i64() || value.is_u64(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        _ => false,
    };
    if !type_matches {
        return Err(format!("{}: expected {expected_type}", field_label(path)));
    }
    if let Some(items) = schema["enum"].as_array()
        && !items.contains(value)
    {
        return Err(format!("{}: value not in allowed enum", field_label(path)));
    }
    if let Some(fields) = value.as_object() {
        if let Some(required) = schema["required"].as_array() {
            for key in required {
                let Some(key) = key.as_str() else {
                    return Err("invalid schema requirement".into());
                };
                if !fields.contains_key(key) {
                    let missing = if path.is_empty() {
                        key.to_string()
                    } else {
                        format!("{path}.{key}")
                    };
                    return Err(format!("missing required field '{missing}'"));
                }
            }
        }
        for (key, val) in fields {
            let child_path = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}.{key}")
            };
            match schema["properties"].get(key) {
                Some(rule) => validate_schema_at(val, rule, &child_path)?,
                None if schema["additionalProperties"] == false => {
                    return Err(format!("unknown field '{child_path}'"));
                }
                None => {}
            }
        }
    }
    if let Some(items) = value.as_array() {
        if let Some(max) = schema["maxItems"].as_u64()
            && items.len() as u64 > max
        {
            return Err(format!(
                "{}: at most {max} items allowed",
                field_label(path)
            ));
        }
        if let Some(rule) = schema.get("items") {
            for (idx, item) in items.iter().enumerate() {
                let child_path = if path.is_empty() {
                    format!("[{idx}]")
                } else {
                    format!("{path}[{idx}]")
                };
                validate_schema_at(item, rule, &child_path)?;
            }
        }
    }
    if let Some(text) = value.as_str() {
        let len = text.chars().count() as u64;
        if let Some(min) = schema["minLength"].as_u64()
            && len < min
        {
            return Err(format!(
                "{}: length must be at least {min}",
                field_label(path)
            ));
        }
        if let Some(max) = schema["maxLength"].as_u64()
            && len > max
        {
            return Err(format!(
                "{}: length must be at most {max}",
                field_label(path)
            ));
        }
    }
    if let Some(number) = value.as_f64() {
        if let Some(min) = schema["minimum"].as_f64()
            && number < min
        {
            return Err(format!("{}: must be >= {min}", field_label(path)));
        }
        if let Some(max) = schema["maximum"].as_f64()
            && number > max
        {
            return Err(format!("{}: must be <= {max}", field_label(path)));
        }
    }
    Ok(())
}

pub const ATTACHMENT_SAVE: &str = "attachment_save";
pub const IMAGE_GENERATE: &str = "image_generate";

impl Catalog {
    pub(crate) fn select_attachment_tools(
        &self,
        events: &[crate::event::Event],
        selection: &mut Vec<CatalogTool>,
    ) {
        fn parts(event: &crate::event::Event) -> impl Iterator<Item = &Value> {
            event.content["parts"].as_array().into_iter().flatten()
        }
        let has_attachment = events
            .iter()
            .any(|event| parts(event).any(|part| part["media_ref"].is_string()));
        let wants_file = |text: &str| {
            let text = text.to_lowercase();
            [
                "保存",
                "存图",
                "收藏",
                "表情包",
                "sticker",
                "存到",
                "存下",
                "存入",
                "存起来",
                "文件夹",
                "附件",
                "下载",
                "save",
                "download",
                "attachment",
                "workspace",
            ]
            .iter()
            .any(|word| text.contains(word))
        };
        if !has_attachment
            && !events.iter().any(|event| {
                event.content["text"].as_str().is_some_and(wants_file)
                    || parts(event).any(|part| part["text"].as_str().is_some_and(wants_file))
            })
        {
            return;
        }
        let Some(save) = self
            .tools
            .iter()
            .find(|tool| tool.model_name == ATTACHMENT_SAVE)
        else {
            return;
        };
        let history = self
            .tools
            .iter()
            .find(|tool| !has_attachment && tool.model_name == "history_search");
        for tool in std::iter::once(save).chain(history) {
            if !selection
                .iter()
                .any(|selected| selected.model_name == tool.model_name)
            {
                selection.push(tool.clone());
            }
        }
    }
}

#[derive(Clone)]
pub struct OfferedTool {
    pub name: String,
    pub description: String,
    pub schema: Value,
}

pub fn offer_tools(selection: &[CatalogTool], limit: usize, discover: bool) -> Vec<OfferedTool> {
    use serde_json::json;
    let mut tools = Vec::new();
    // Reserve space for replying and for tools returned by the previous search.
    if discover && limit.saturating_sub(1) > selection.len() {
        tools.push(OfferedTool {
            name: "tools_find".into(),
            description: "按分类、名称或关键词查找本地工具。只可调用 matches 中的工具。blocked 说明已有功能为何不可用，不要重试或绕过。".into(),
            schema: json!({"type":"object","properties":{"platform":{"type":"string"},
                "category":{"type":"string"},"account":{"type":"string"},"conversation":{"type":"string"},"query":{"type":"string"}},"additionalProperties":false}),
        });
    }
    let slots = limit.saturating_sub(tools.len() + 1);
    tools.extend(selection.iter().take(slots).map(|tool| OfferedTool {
        name: tool.model_name.clone(),
        description: format!(
            "{} ({}) {}",
            tool.spec.description, tool.platform, tool.spec.usage
        ),
        schema: tool.spec.input_schema.clone(),
    }));
    tools.push(OfferedTool {
        name: "message_send".into(),
        description: "Send one message to the originating conversation. Use text or ordered parts (text and mentions), plus optional reply_to with an external event ID from this conversation. Request it once per message in the intended order.".into(),
        schema: json!({"type":"object","properties":{
            "text":{"type":"string"},
            "reply_to":{"type":"string","maxLength":256},
            "parts":{"type":"array","maxItems":32,"items":{"type":"object","properties":{
                "type":{"type":"string","enum":["text","mention"]},
                "text":{"type":"string"},"actor":{"type":"string","maxLength":256}
            },"required":["type"],"additionalProperties":false}}
        },"additionalProperties":false}),
    });
    tools.push(OfferedTool {
        name: "attention_watch".into(),
        description: "Wait for the next event from this actor in this conversation, optionally matching event_kind.".into(),
        schema: json!({"type":"object","properties":{"actor":{"type":"string"},
            "seconds":{"type":"integer","minimum":1,"maximum":86400},"event_kind":{"type":"string"}},
            "required":["actor","seconds"],"additionalProperties":false}),
    });
    tools.truncate(limit);
    tools
}

pub(crate) fn contact_tools() -> [OfferedTool; 3] {
    use serde_json::json;
    [
        OfferedTool {
            name: "contact_preference".into(),
            description: "Apply this person's explicit feedback about unsolicited contact. Use mute for stop, resume for an explicit restart, snooze with hours for a pause, or less_often/more_often for frequency. Can accompany a reply in the same step.".into(),
            schema: json!({"type":"object","properties":{
                "action":{"type":"string","enum":["mute","resume","snooze","less_often","more_often"]},
                "hours":{"type":"integer","minimum":1,"maximum":8760}
            },"required":["action"],"additionalProperties":false}),
        },
        OfferedTool {
            name: "contact_remember".into(),
            description: "Save a single private, short-lived thought grounded in this conversation that may be worth bringing up naturally later. Omit when nothing specific comes to mind. Pick how many hours it will stay relevant. Can accompany a reply in the same step.".into(),
            schema: json!({"type":"object","properties":{
                "thought":{"type":"string","minLength":1,"maxLength":256},
                "expires_in_hours":{"type":"integer","minimum":1,"maximum":168}
            },"required":["thought","expires_in_hours"],"additionalProperties":false}),
        },
        OfferedTool {
            name: "contact_relationship".into(),
            description: "Mark the person in this private chat as familiar and suitable for occasional contact, when sustained friendly exchanges on at least two distinct days of delivered private replies or an explicit invitation support it. Set invited only if they explicitly welcomed proactive contact. Save a short grounded reason.".into(),
            schema: json!({"type":"object","properties":{"reason":{"type":"string","minLength":1,"maxLength":240},"invited":{"type":"boolean"}},"required":["reason","invited"],"additionalProperties":false}),
        },
    ]
}

pub(crate) fn memory_tool() -> OfferedTool {
    OfferedTool {
        name: "memory_manage".into(),
        description: "In this private conversation, remember a familiar person's explicitly stated fact or correction using a stable topic, schedule an explicitly requested follow-up, or close an existing follow-up that is resolved or cancelled. Convert times to UTC Unix milliseconds using the supplied current time and timezone. Use linked sharing only with the person's consent. For durable reply preferences explicitly stated or corrected in the current private messages, use topic dialogue.address (form of address), dialogue.tone, dialogue.length, or dialogue.format (e.g. emoji or lists), with a short contiguous phrase copied from the speaker. Use the same topic to update a preference, and keep it private to this conversation. One-off requests are not durable preferences.".into(),
        schema: serde_json::json!({"type":"object","properties":{
            "operation":{"type":"string","enum":["remember","schedule","close"]},
            "topic":{"type":"string"},"value":{"type":"string"},"share_with_linked_dm":{"type":"boolean"},
            "ttl_days":{"type":"integer"},"due_ms":{"type":"integer"},"expires_ms":{"type":"integer"},
            "id":{"type":"integer"}
        },"required":["operation"],"additionalProperties":false}),
    }
}

pub(crate) fn attention_tool(background_group: bool) -> OfferedTool {
    if background_group {
        return OfferedTool {
            name: "attention_disengage".into(),
            description: "On a background group check, choose this only if the current topic does not interest you and you would prefer to step away. If you are interested but listening quietly, simply remain silent. Do not combine with a reply.".into(),
            schema: serde_json::json!({"type":"object","properties":{},"additionalProperties":false}),
        };
    }
    OfferedTool {
        name: "attention_focus".into(),
        description: "If someone asks you to pay extra attention to a chat and you choose to do so, set how long you want to listen there. Use query for the chat title or conversation ID, omit it for this chat, or pass the exact target from an earlier ambiguous result. Use seconds=0 to stop. Confirm success only after reading the result. A focus changes when you read the target and does not require you to speak there.".into(),
        schema: serde_json::json!({"type":"object","properties":{
            "query":{"type":"string","maxLength":256},
            "target":{"type":"object","properties":{"client_id":{"type":"string"},"account":{"type":"string"},"conversation":{"type":"string"}},"required":["client_id","account","conversation"],"additionalProperties":false},
            "seconds":{"type":"integer","minimum":0,"maximum":u32::MAX}
        },"required":["seconds"],"additionalProperties":false}),
    }
}
