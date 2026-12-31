//! Visible tool selection is independent of dispatch and rechecked when evaluating calls.
use super::*;
use crate::{catalog::OfferedTool, event::Event, inbox::PendingEvent};
pub(super) struct Menu<'a> {
    pub catalog: &'a Catalog,
    pub unread: &'a [Event],
    pub recent: &'a [HistoryItem],
    pub batch: &'a [PendingEvent],
    pub replies: &'a ReplyOptions,
    pub private: &'a [OfferedTool],
    pub limit: usize,
    pub allow_focus: bool,
    pub allow_disengage: bool,
    pub on_demand: bool,
    pub allow_send: bool,
    pub allow_wait: bool,
    pub has_adapter: bool,
    pub has_local: bool,
}
impl Menu<'_> {
    pub fn offer(
        &self,
        selection: &[CatalogTool],
        exchanges: &[ToolExchange],
        final_step: bool,
    ) -> (Vec<OfferedTool>, usize) {
        let limit = self.limit;
        let Self {
            catalog,
            unread,
            recent,
            batch,
            replies,
            private,
            ..
        } = *self;
        if final_step {
            let mut offered = offer_tools(&[], 1, false);
            offered.retain(|t| self.allow_send && t.name == "message_send");
            replies.decorate(&mut offered);
            if offered.len() < limit {
                offered.push(OfferedTool {
                    name: "turn_silent".into(),
                    description: "结束本轮并保持沉默。单独使用，不发送文字。".into(),
                    schema: json!({"type":"object","properties":{},"additionalProperties":false}),
                });
            }
            return (offered, 0);
        }
        let offer_image = self.on_demand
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
        let show_attention = limit.saturating_sub(usize::from(offer_image)) >= 4
            && (self.allow_disengage || self.allow_focus);
        let slots = limit - usize::from(offer_image) - usize::from(show_attention);
        let legacy_platform_step = selection.iter().any(CatalogTool::is_adapter);
        let offer_platform = self.has_adapter
            && slots >= 3 + usize::from(!selection.is_empty())
            && !legacy_platform_step;
        let local_slots = slots - 2 * usize::from(offer_platform);
        let hidden_local = catalog.tools.iter().any(|tool| {
            !tool.is_adapter()
                && !selection
                    .iter()
                    .any(|selected| selected.model_name == tool.model_name)
                && !private.iter().any(|p| {
                    !crate::inbox::life::is_tool(&p.name) && p.name == tool.model_name
                })
        });
        let private_extra = private
            .iter()
            .filter(|p| {
                !crate::inbox::life::is_tool(&p.name)
                    && !selection
                        .iter()
                        .any(|selected| selected.model_name == p.name)
            })
            .count();
        let fixed_core = usize::from(self.allow_send) + usize::from(self.allow_wait);
        let all_local_fit = !hidden_local
            && catalog.blocked.is_empty()
            && selection.len() + private_extra + fixed_core <= local_slots;
        let discover = (self.has_local && !all_local_fit)
            || (!private.is_empty() && private.len() + fixed_core > local_slots);
        // Hints must not displace discovery, core reply/watch tools, or inline private tools.
        // Explicit search results still receive all available slots on the next step.
        let reserved = usize::from(discover) + fixed_core + private_extra;
        let candidates = if exchanges.is_empty() && local_slots > reserved {
            &selection[..selection.len().min(local_slots - reserved)]
        } else if exchanges.is_empty() && discover && local_slots >= 3 {
            &selection[..selection.len().min(local_slots - 2)]
        } else {
            selection
        };
        let mut offered = offer_tools(candidates, local_slots, discover);
        replies.decorate(&mut offered);
        tools::access_hints(catalog, unread, &mut offered);
        if offer_platform {
            offered.extend(platform_api::offered_tools());
        }
        if offer_image {
            offered.push(crate::catalog::OfferedTool {
                name: "image_open".into(),
                description: "Open one or more images by ID from the current conversation or history_search (use id for one, or ids for multiple in one call). Use this only when visual information is relevant.".into(),
                schema: json!({"type":"object","properties":{"id":{"type":"string"},"ids":{"type":"array","maxItems":crate::media::MAX_IMAGES_PER_TURN,"items":{"type":"string"}}},"additionalProperties":false}),
            });
        }
        if !self.allow_send {
            offered.retain(|tool| tool.name != "message_send");
        }
        if !self.allow_wait {
            offered.retain(|tool| tool.name != "attention_watch");
        }
        if show_attention {
            offered.push(crate::catalog::attention_tool(self.allow_disengage));
        }
        for tool in private {
            if crate::inbox::life::is_tool(&tool.name) {
                continue;
            }
            if offered.len() < limit && !offered.iter().any(|other| other.name == tool.name) {
                offered.push(tool.clone());
            }
        }
        tools::discovery_hints(catalog, &mut offered);

        (offered, local_slots)
    }
}
