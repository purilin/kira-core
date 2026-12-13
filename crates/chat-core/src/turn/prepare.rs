//! Build the snapshot once for the whole batch. It is rebuilt only when resuming a durable turn.
use super::*;
use crate::inbox::PendingEvent;
pub(super) struct Prepared {
    pub timezone: String,
    pub recent: Vec<HistoryItem>,
    pub unread: Vec<crate::event::Event>,
    pub origin: Scope,
    pub private_context: bool,
    pub direct_chat: bool,
    pub memory_dependencies: MemoryDependencies,
    pub contact_person: Option<String>,
    pub presented_thought: Option<i64>,
    pub catalog: Catalog,
    pub allow_send: bool,
    pub replies: ReplyOptions,
    pub has_life: bool,
}
pub(super) async fn build(
    inbox: &Inbox,
    config: &RunConfig<'_>,
    catalog_for: &impl CatalogProvider,
    pending: &PendingEvent,
    batch: &[PendingEvent],
    proactive: bool,
    initial: bool,
) -> Result<Prepared, String> {
    let timezone = catalog_for.timezone();
    let mut recent = inbox
        .recent_context(
            pending,
            &timezone,
            config.turn,
            !proactive,
            config.attention,
        )
        .await
        .map_err(|e| e.to_string())?;
    if crate::context::repeating_opening(&recent) {
        recent.push(HistoryItem {
            role: "style_hint",
            content: json!("最近几条回复开头相似，合适时自然换个说法，不必刻意加语气词。"),
        });
    }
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
    let private_context = pending.event.is_conversational_event()
        && batch.iter().all(|entry| {
            entry.event.actor == pending.event.actor
                && matches!(
                    entry.event.conversation_options.conversation_kind,
                    Some(crate::event::ConversationKind::Direct)
                )
        });
    // Interactions can use the same speaker's profile, but only a message
    // can anchor durable private writes and proactive contact decisions.
    let direct_chat = private_context && pending.event.kind == "message";
    if private_context
        && !proactive
        && unread.iter().any(asks_conversation_status)
        && let Some(status) = inbox
            .conversation_status(pending, &timezone)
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
            .matching_observations(
                &origin,
                pending.seq,
                now,
                &tools::reply_topic(&unread),
                &mut memory_dependencies,
            )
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
            .group_people_context(&origin, batch, now, &mut memory_dependencies)
            .await
            .map_err(|error| error.to_string())?,
    );
    if private_context {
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
    let thought = if let Some(person) = contact_person.as_deref().filter(|_| initial) {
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
    let mut linked_thought = None;
    let mut catalog = catalog_for.for_turn(&origin, &unread).await?;
    let global_memory = catalog.tools.iter().any(|tool| {
        tool.target.client_id == crate::inbox::GLOBAL_MEMORY_TARGET
            && tool.spec.id == crate::inbox::GLOBAL_MEMORY_TOOL
    });
    if private_context && !proactive && global_memory {
        recent.extend(
            inbox
                .current_self_state(pending.seq, now, &timezone, &mut memory_dependencies)
                .await
                .map_err(|e| e.to_string())?,
        );
        if let Some(recall) = inbox
            .recall_experience(
                pending,
                &tools::reply_topic(&unread),
                now,
                &timezone,
                &mut memory_dependencies,
            )
            .await
            .map_err(|err| err.to_string())?
        {
            linked_thought = recall.thought;
            recent.push(recall.item);
        } else {
            recent.extend(
                inbox
                    .recent_own_activity(pending, now, &timezone, &mut memory_dependencies)
                    .await
                    .map_err(|err| err.to_string())?,
            );
        }
    }
    let allow_send = catalog_for
        .permits_builtin(&origin, &unread, "message_send")
        .await;
    let mut replies = ReplyOptions::default();
    if allow_send {
        let caps = catalog_for.reply_capabilities(&origin, &unread).await;
        if let Some(reason) = caps.voice_block {
            catalog.blocked.insert("voice".into(), reason);
        }
        let text = if caps.stickers {
            tools::reply_topic(&unread)
        } else {
            String::new()
        };
        replies = ReplyOptions::load(inbox, &origin, caps, &text, now).await;
        replies.context(&mut recent);
    }
    let life = if catalog_for.daily_life() {
        inbox
            .life_context(now, &timezone, global_memory, &mut memory_dependencies)
            .await
    } else {
        None
    };
    let has_life = life.is_some();
    recent.extend(life);

    Ok(Prepared {
        timezone,
        recent,
        unread,
        origin,
        private_context,
        direct_chat,
        memory_dependencies,
        contact_person,
        presented_thought: thought.map(|(id, _)| id).or(linked_thought),
        catalog,
        allow_send,
        replies,
        has_life,
    })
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
