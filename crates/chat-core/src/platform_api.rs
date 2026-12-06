use crate::{
    catalog::{Catalog, CatalogTool, OfferedTool, Scope, matches_schema},
    turn::Effect,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub(crate) const DOCS: &str = "platform_docs";
pub(crate) const CALL: &str = "platform_call";
const MAX_ITEMS: usize = 8;
const PAGE_BYTES: usize = 8 * 1024;
const DETAIL_BYTES: usize = 16 * 1024;

pub(crate) fn offered_tools() -> [OfferedTool; 2] {
    [
        OfferedTool {
            name: DOCS.into(),
            description: "Browse authorized adapter APIs by platform and category, search by keyword, or inspect an operation. An empty query lists categories. Follow next_cursor with the same filters. Use platform_call to run a documented operation.".into(),
            schema: json!({"type":"object","properties":{
                "platform":{"type":"string"},"category":{"type":"string"},"query":{"type":"string"},
                "operation":{"type":"string"},"cursor":{"type":"string"}
            },"additionalProperties":false}),
        },
        OfferedTool {
            name: CALL.into(),
            description: "Execute one authorized adapter operation using its reference from platform_docs and the JSON arguments documented there. Inspect the returned status and data before reporting the result.".into(),
            schema: json!({"type":"object","properties":{
                "operation":{"type":"string"},"arguments":{"type":"object","additionalProperties":true}
            },"required":["operation","arguments"],"additionalProperties":false}),
        },
    ]
}

fn fingerprint(value: &Value) -> String {
    format!("{:x}", Sha256::digest(value.to_string()))
}

pub fn operation_ref(origin: &Scope, target: &Scope, spec: &crate::catalog::ToolSpec) -> String {
    format!("op_{}", fingerprint(&json!([origin, target, spec])))
}

fn reference(origin: &Scope, tool: &CatalogTool) -> String {
    operation_ref(origin, &tool.target, &tool.spec)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Search {
    platform: Option<String>,
    category: Option<String>,
    query: Option<String>,
    operation: Option<String>,
    cursor: Option<String>,
}

pub(crate) fn docs(catalog: &Catalog, origin: &Scope, args: &Value) -> Effect {
    let Ok(search) = serde_json::from_value::<Search>(args.clone()) else {
        return Effect::Failed("invalid_arguments");
    };
    let Search {
        platform,
        category,
        query,
        operation,
        cursor,
    } = search;
    if [
        platform.as_ref(),
        category.as_ref(),
        query.as_ref(),
        operation.as_ref(),
        cursor.as_ref(),
    ]
    .into_iter()
    .flatten()
    .any(|value| value.len() > 256)
        || operation.is_some() && cursor.is_some()
    {
        return Effect::Failed("invalid_arguments");
    }
    let mut matches: Vec<_> = catalog
        .find(
            platform.as_deref(),
            category.as_deref(),
            None,
            None,
            query.as_deref().unwrap_or_default(),
        )
        .filter(|tool| tool.is_adapter())
        .map(|tool| (reference(origin, tool), tool))
        .collect();
    matches.sort_unstable_by(|(a_ref, a), (b_ref, b)| {
        (&a.platform, &a.spec.category, &a.spec.id, a_ref).cmp(&(
            &b.platform,
            &b.spec.category,
            &b.spec.id,
            b_ref,
        ))
    });

    if let Some(operation) = operation {
        return match matches.iter().find(|(id, _)| *id == operation) {
            Some((id, tool)) => details(id, tool, origin),
            None => Effect::Failed("stale_operation"),
        };
    }
    let categories = category.is_none() && query.as_deref().is_none_or(str::is_empty);
    let version = fingerprint(&json!([
        origin,
        platform,
        category,
        query,
        matches
            .iter()
            .map(|(id, tool)| (id, &tool.platform))
            .collect::<Vec<_>>()
    ]));
    let start = match cursor {
        None => 0,
        Some(cursor) => match cursor
            .split_once('.')
            .filter(|(version_tag, _)| *version_tag == version)
            .and_then(|(_, offset)| offset.parse::<usize>().ok())
        {
            Some(offset) if offset > 0 => offset,
            _ => return Effect::Failed("stale_cursor"),
        },
    };
    if !categories && matches.len() == 1 && start == 0 {
        let (id, tool) = &matches[0];
        return details(id, tool, origin);
    }
    if categories {
        let mut groups = BTreeMap::new();
        for (_, tool) in matches {
            *groups
                .entry((&tool.platform, &tool.spec.category))
                .or_insert(0usize) += 1;
        }
        page("categories", groups.into_iter().map(|((platform, category), count)|
            json!({"platform":platform,"category":category,"count":count})), &version, start)
    } else {
        page(
            "operations",
            matches
                .into_iter()
                .map(|(id, tool)| summary(&id, tool, origin)),
            &version,
            start,
        )
    }
}

fn page(key: &str, items: impl Iterator<Item = Value>, version: &str, start: usize) -> Effect {
    let mut results = Vec::new();
    let mut bytes = 256; // Envelope and cursor.
    let mut items = items.skip(start).peekable();
    while let Some(item) = items.peek() {
        bytes += item.to_string().len() + 1;
        if bytes > PAGE_BYTES || results.len() == MAX_ITEMS {
            break;
        }
        results.push(items.next().expect("peeked item"));
    }
    let next_cursor = items
        .peek()
        .map(|_| format!("{version}.{}", start + results.len()));
    Effect::Found(json!({(key):results,"next_cursor":next_cursor}))
}

fn summary(id: &str, tool: &CatalogTool, origin: &Scope) -> Value {
    let label = if &tool.target == origin {
        "current conversation".into()
    } else {
        format!("{} / {}", tool.target.account, tool.target.conversation)
    };
    json!({"operation":id,"id":tool.spec.id,"platform":tool.platform,"category":tool.spec.category,
        "target_label":label,"description":tool.spec.description,"effect":tool.spec.effect})
}

fn details(id: &str, tool: &CatalogTool, origin: &Scope) -> Effect {
    let mut entry = summary(id, tool, origin);
    entry["input_schema"] = tool.spec.input_schema.clone();
    entry["output_schema"] = tool.spec.output_schema.clone();
    entry["usage"] = json!(tool.spec.usage);
    if entry.to_string().len() > DETAIL_BYTES {
        return Effect::Failed("documentation_too_large");
    }
    Effect::Found(entry)
}

pub(crate) fn call(catalog: &Catalog, origin: &Scope, args: &Value) -> Effect {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Call {
        operation: String,
        arguments: Value,
    }
    let Ok(Call {
        operation,
        arguments,
    }) = serde_json::from_value::<Call>(args.clone())
    else {
        return Effect::Failed("invalid_arguments");
    };
    let Some(tool) = catalog
        .tools
        .iter()
        .filter(|tool| tool.is_adapter())
        .find(|tool| reference(origin, tool) == operation)
    else {
        return Effect::Failed("stale_operation");
    };
    if arguments.to_string().len() > DETAIL_BYTES
        || !matches_schema(&arguments, &tool.spec.input_schema)
    {
        return Effect::Failed("invalid_arguments");
    }
    Effect::External(Box::new((tool.clone(), arguments)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{EffectKind, ToolSpec};

    fn fixture() -> (Catalog, Scope) {
        let origin = Scope {
            client_id: "a".into(),
            account: "bot".into(),
            conversation: "source".into(),
        };
        let tools = (0..10)
            .map(|index| CatalogTool {
                model_name: format!("legacy_{index}"),
                platform: format!("adapter-{index}"),
                target: Scope {
                    client_id: format!("target-{index}"),
                    conversation: format!("room-{index}"),
                    ..origin.clone()
                },
                spec: ToolSpec {
                    activity_kind: None,
                    id: "poll.get".into(),
                    category: "poll".into(),
                    description: "Read poll result".into(),
                    input_schema: json!({"type":"object","properties":{"id":{"type":"string"}},
                        "required":["id"],"additionalProperties":false}),
                    output_schema: json!({"type":"string"}),
                    min_role: None,
                    effect: EffectKind::Read,
                    usage: "Example: {\"id\":\"p1\"}".into(),
                },
            })
            .collect();
        (
            Catalog {
                tools,
                ..Catalog::default()
            },
            origin,
        )
    }

    fn found(effect: Effect) -> Value {
        let Effect::Found(value) = effect else {
            panic!("expected documentation")
        };
        value
    }

    #[test]
    fn documentation_is_paginated_and_bound_to_the_query_and_catalog() {
        let (mut catalog, origin) = fixture();
        let first = found(docs(&catalog, &origin, &json!({})));
        assert_eq!(first["categories"].as_array().unwrap().len(), 8);
        assert_eq!(first["categories"][0]["count"], 1);
        let cursor = &first["next_cursor"];
        let second = found(docs(&catalog, &origin, &json!({"cursor":cursor})));
        assert_eq!(second["categories"].as_array().unwrap().len(), 2);
        assert!(second["next_cursor"].is_null());
        assert!(matches!(
            docs(
                &catalog,
                &origin,
                &json!({"cursor":cursor,"category":"poll"})
            ),
            Effect::Failed("stale_cursor")
        ));
        catalog.tools.pop();
        assert!(matches!(
            docs(&catalog, &origin, &json!({"cursor":cursor})),
            Effect::Failed("stale_cursor")
        ));
    }

    #[test]
    fn operation_references_bind_origin_target_permissions_and_schema() {
        let (mut catalog, origin) = fixture();
        let detail = found(docs(
            &catalog,
            &origin,
            &json!({"platform":"adapter-1","query":"poll"}),
        ));
        let reference = &detail["operation"];
        let args = json!({"operation":reference,"arguments":{"id":"p42"}});
        let Effect::External(call) = call(&catalog, &origin, &args) else {
            panic!("expected a call")
        };
        assert_eq!(call.0.target.conversation, "room-1");
        assert_eq!(call.1, json!({"id":"p42"}));
        let bad_args = json!({"operation":reference,"arguments":{"id":42}});
        assert!(matches!(
            super::call(&catalog, &origin, &bad_args),
            Effect::Failed("invalid_arguments")
        ));
        let elsewhere = Scope {
            conversation: "another-source".into(),
            ..origin.clone()
        };
        assert!(matches!(
            super::call(&catalog, &elsewhere, &args),
            Effect::Failed("stale_operation")
        ));
        catalog.tools[1].spec.effect = EffectKind::Write;
        assert!(matches!(
            super::call(&catalog, &origin, &args),
            Effect::Failed("stale_operation")
        ));
        catalog.tools.remove(1);
        assert!(matches!(
            super::call(&catalog, &origin, &args),
            Effect::Failed("stale_operation")
        ));
    }
}
