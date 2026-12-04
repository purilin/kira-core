use super::{Inbox, MemoryProposal, SemanticMemoryClaim};
use crate::{catalog::Scope, context::HistoryItem, event::Event};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::SqliteConnection;

const DAY: i64 = 86_400_000;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Consolidation {
    pub items: Vec<Episode>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Episode {
    topic: String,
    summary: String,
    importance: u8,
    source_seqs: Vec<i64>,
    interest: Option<String>,
    fact: Option<Fact>,
    familiar: Option<bool>,
    group_familiar_source: Option<i64>,
    follow_up_closed: Option<i64>,
    relationship: Option<Relationship>,
    personal_interest: Option<Fact>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fact {
    topic: String,
    value: String,
    source_seq: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Relationship {
    peer: String,
    relation: String,
    source_seq: i64,
}

async fn save_edge(
    conn: &mut SqliteConnection,
    job: i64,
    actor: &str,
    peer: &str,
    relation: &str,
    episode: i64,
    source: i64,
) -> Result<(), sqlx::Error> {
    let inserted = sqlx::query(
        "INSERT INTO memory_relationship_edges(job_id,actor,peer,relation,episode_id,source_seq,ended_at_seq)
         VALUES (?1,?2,?3,?4,?5,?6,(SELECT min(source_seq) FROM memory_relationship_edges
             WHERE job_id=?1 AND actor=?2 AND peer=?3 AND source_seq>?6))
         ON CONFLICT DO NOTHING",
    ).bind(job).bind(actor).bind(peer).bind(relation).bind(episode).bind(source)
        .execute(&mut *conn).await?;
    if inserted.rows_affected() != 0 {
        sqlx::query(
            "UPDATE memory_relationship_edges SET ended_at_seq=?4
             WHERE job_id=?1 AND actor=?2 AND peer=?3 AND source_seq<?4 AND ended_at_seq IS NULL",
        )
        .bind(job)
        .bind(actor)
        .bind(peer)
        .bind(source)
        .execute(conn)
        .await?;
    }
    Ok(())
}

/// Return the actual excerpt, even when the model changed its typography.
pub(super) fn grounded_excerpt<'a>(source: &'a str, proposed: &str) -> Option<&'a str> {
    let proposed = proposed.trim();
    if !proposed.chars().any(char::is_alphanumeric) {
        return None;
    }
    if let Some(start) = source.find(proposed) {
        return Some(&source[start..start + proposed.len()]);
    }
    if proposed.contains(['\r', '\n']) {
        return None;
    }
    let needle: String = typography(proposed).map(|(_, ch)| ch).collect();
    for line in source.lines() {
        let (offsets, normalized): (Vec<_>, String) = typography(line).unzip();
        if let Some(start) = normalized.find(&needle) {
            let first = normalized[..start].chars().count();
            let after = first + needle.chars().count();
            let end = offsets.get(after).copied().unwrap_or(line.len());
            return Some(line[offsets[first]..end].trim_end());
        }
    }
    None
}

fn is_han(ch: char) -> bool {
    matches!(ch, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{20000}'..='\u{323af}')
}

/// Fold presentation differences without removing punctuation or joining Latin words or numbers.
fn typography(text: &str) -> impl Iterator<Item = (usize, char)> + '_ {
    let mut chars = text.char_indices().peekable();
    let mut previous = None;
    std::iter::from_fn(move || {
        while let Some((offset, ch)) = chars.next() {
            let ch = if ch.is_whitespace() {
                while chars.next_if(|(_, next)| next.is_whitespace()).is_some() {}
                if previous.is_some_and(is_han)
                    && chars.peek().is_some_and(|(_, next)| is_han(*next))
                {
                    continue;
                }
                ' '
            } else {
                match ch {
                    '，' => ',',
                    '．' => '.',
                    '：' => ':',
                    '；' => ';',
                    '！' => '!',
                    '？' => '?',
                    _ => ch.to_ascii_lowercase(),
                }
            };
            previous = Some(ch);
            return Some((offset, ch));
        }
        None
    })
}

impl Inbox {
    pub(super) async fn apply_consolidation(
        conn: &mut SqliteConnection,
        claim: &SemanticMemoryClaim,
        output: &Consolidation,
        now_ms: i64,
        direct: bool,
    ) -> Result<(), sqlx::Error> {
        for item in output.items.iter().take(3) {
            let topic = item.topic.trim().to_lowercase();
            let summary = item.summary.trim();
            let mut sources = item.source_seqs.clone();
            sources.sort_unstable();
            sources.dedup();
            if topic.is_empty()
                || topic.len() > 96
                || summary.is_empty()
                || summary.len() > 512
                || !(1..=3).contains(&item.importance)
                || sources.len() > 8
                || sources
                    .iter()
                    .any(|seq| !claim.evidence.iter().any(|evidence| evidence.seq == *seq))
            {
                continue;
            }
            let Some(last) = sources.last().copied() else {
                continue;
            };
            let source_ms: i64 = sqlx::query_scalar("SELECT received_ms FROM events WHERE seq=?")
                .bind(last)
                .fetch_one(&mut *conn)
                .await?;
            let Some(id) = sqlx::query_scalar::<_, i64>(
                "INSERT INTO memory_episodes(job_id,actor,topic,summary,importance,created_ms,source_seqs,source_seq,shareable)
                 VALUES (?,?,?,?,?,?,?7,?8,NOT EXISTS (
                    SELECT 1 FROM json_each(?7) s JOIN events e ON e.seq=s.value
                    WHERE COALESCE(e.payload ->> '$.share_memory', 0) <> 1
                 )) ON CONFLICT DO NOTHING RETURNING id")
                .bind(claim.job_id).bind(&claim.actor).bind(topic).bind(summary)
                .bind(item.importance).bind(if source_ms > 0 { source_ms } else { now_ms })
                .bind(json!(sources).to_string()).bind(last).fetch_optional(&mut *conn).await?
            else { continue; };
            if direct {
                let source_text = |seq| {
                    if !sources.contains(&seq) {
                        return None;
                    }
                    claim
                        .evidence
                        .iter()
                        .find(|e| e.seq == seq)
                        .map(|e| e.text.as_str())
                };
                if item.familiar == Some(true) {
                    let scope: (String, String, String) = sqlx::query_as(
                        "SELECT client_id,account,conversation FROM memory_jobs WHERE job_id=?",
                    )
                    .bind(claim.job_id)
                    .fetch_one(&mut *conn)
                    .await?;
                    let origin = Scope {
                        client_id: scope.0,
                        account: scope.1,
                        conversation: scope.2,
                    };
                    let identity = json!([origin, claim.actor]).to_string();
                    let key = format!("relationship:{:x}", Sha256::digest(identity));
                    Inbox::save_relationship(conn, &key, last, "repeated conversation", false)
                        .await?;
                }
                if let Some(edge) = &item.relationship
                    && let Some(source) = source_text(edge.source_seq)
                    && let Some(peer) = grounded_excerpt(source, &edge.peer)
                    && let Some(relation) = grounded_excerpt(source, &edge.relation)
                    && peer.len() <= 64
                    && relation.len() <= 64
                {
                    save_edge(
                        conn,
                        claim.job_id,
                        &claim.actor,
                        peer,
                        relation,
                        id,
                        edge.source_seq,
                    )
                    .await?;
                }
                if let Some(fact) = &item.fact
                    && let Some(source) = source_text(fact.source_seq)
                    && let Some(value) = grounded_excerpt(source, &fact.value)
                {
                    Inbox::save_memory_fact(
                        conn,
                        fact.source_seq,
                        &MemoryProposal {
                            topic: fact.topic.clone(),
                            value: value.to_owned(),
                            share_with_linked_dm: false,
                            ttl_days: None,
                        },
                        now_ms,
                    )
                    .await?;
                }
                if let Some(follow_up) = item.follow_up_closed
                    && claim.follow_ups.iter().any(|(id, _)| *id == follow_up)
                {
                    Inbox::complete_follow_up(conn, last, follow_up, now_ms).await?;
                }
            }
            if !direct {
                let group_source = |seq| {
                    if !sources.contains(&seq) {
                        return None;
                    }
                    let evidence = claim.evidence.iter().find(|entry| entry.seq == seq)?;
                    Some((evidence.group.as_ref()?, evidence.text.as_str()))
                };
                if let Some(seq) = item.group_familiar_source
                    && let Some((person, _)) = group_source(seq)
                    && person.mutual_days >= 2
                {
                    sqlx::query(
                        "INSERT INTO group_familiarity(source_seq)
                         SELECT m.seq FROM group_person_messages m WHERE m.seq=?1
                         AND NOT EXISTS (SELECT 1 FROM eligible_group_familiarity r
                             WHERE (r.client_id,r.account,r.conversation,r.actor)
                                  =(m.client_id,m.account,m.conversation,m.actor))
                         ON CONFLICT DO NOTHING",
                    )
                    .bind(seq)
                    .execute(&mut *conn)
                    .await?;
                }
                if let Some(edge) = &item.relationship
                    && let Some((person, text)) = group_source(edge.source_seq)
                    && person.actor != edge.peer
                    && person.mentions.contains(&edge.peer)
                    && let Some(relation) = grounded_excerpt(text, &edge.relation)
                    && relation.len() <= 64
                {
                    save_edge(
                        conn,
                        claim.job_id,
                        &person.actor,
                        &edge.peer,
                        relation,
                        id,
                        edge.source_seq,
                    )
                    .await?;
                }
                if let Some(fact) = &item.fact
                    && let Some((_, text)) = group_source(fact.source_seq)
                    && let Some(value) = grounded_excerpt(text, &fact.value)
                    && value.len() <= 160
                {
                    Inbox::save_scoped_memory_fact(
                        conn,
                        fact.source_seq,
                        &MemoryProposal {
                            topic: fact.topic.clone(),
                            value: value.to_owned(),
                            share_with_linked_dm: false,
                            ttl_days: None,
                        },
                        now_ms,
                        true,
                    )
                    .await?;
                }
            }
            let evidence: Vec<_> = claim
                .evidence
                .iter()
                .filter(|entry| sources.contains(&entry.seq))
                .map(|entry| entry.text.as_str())
                .collect();
            if let Some(proposed) = &item.interest
                && let Some(label) = super::labels::resolve_label(conn, proposed, &evidence).await?
            {
                sqlx::query("INSERT INTO memory_interests VALUES (?,?)")
                    .bind(id)
                    .bind(label)
                    .execute(&mut *conn)
                    .await?;
            }
            if let Some(interest) = &item.personal_interest
                && sources.contains(&interest.source_seq)
                && let Some(source) = claim.evidence.iter().find(|e| e.seq == interest.source_seq)
                && let Some(value) = grounded_excerpt(&source.text, &interest.value)
                && (direct || value.len() <= 160)
                && let Some(label) =
                    super::labels::resolve_label(conn, &interest.topic, &[value]).await?
            {
                Inbox::save_scoped_memory_fact(
                    conn,
                    interest.source_seq,
                    &MemoryProposal {
                        topic: format!("interest: {}", label.trim_start_matches('~')),
                        value: value.to_owned(),
                        share_with_linked_dm: false,
                        ttl_days: None,
                    },
                    now_ms,
                    !direct,
                )
                .await?;
            }
        }
        Ok(())
    }

    pub(crate) async fn episodic_context(
        &self,
        scope: &Scope,
        events: &[Event],
        turn_id: i64,
        now_ms: i64,
    ) -> Result<(Vec<HistoryItem>, Vec<i64>), sqlx::Error> {
        let input = events
            .iter()
            .filter_map(|event| {
                crate::media::history_content(&event.content)
                    .map(|content| content.to_string())
                    .or_else(|| event.content["text"].as_str().map(str::to_owned))
            })
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        if input.is_empty() {
            return Ok((vec![], vec![]));
        }
        let asks_past = ["记得", "哪次", "以前", "remember", "last time"]
            .iter()
            .any(|cue| input.contains(cue));
        let Some(event) = events.last() else {
            return Ok((vec![], vec![]));
        };
        let direct = event.conversation_options.conversation_kind
            == Some(crate::event::ConversationKind::Direct);
        let group = event.conversation_options.conversation_kind
            == Some(crate::event::ConversationKind::Group);
        let actor = if direct { event.actor.as_str() } else { "" };
        let mut context = Vec::new();
        let mut deps = Vec::new();
        if (direct || group)
            && events.iter().all(|e| {
                e.conversation_options.conversation_kind
                    == event.conversation_options.conversation_kind
                    && (!direct || e.actor == event.actor)
            })
        {
            let rows: Vec<(i64, String, String, i64, bool)> = sqlx::query_as(
                "SELECT e.id,e.topic,e.summary,e.created_ms,EXISTS(SELECT 1 FROM memory_interests i
                    WHERE i.episode_id=e.id AND ((i.label GLOB '~*' AND instr(?7,substr(i.label,2))>0) OR EXISTS(
                        SELECT 1 FROM memory_labels l JOIN memory_label_aliases a ON a.label_id=l.id
                        WHERE l.id=i.label AND l.enabled AND instr(?7,a.alias)>0)))
                    FROM live_memory_episodes e JOIN memory_jobs j USING(job_id)
                 WHERE j.client_id=?1 AND j.account=?2 AND j.conversation=?3 AND e.actor=?4
                 AND (e.created_ms>=?5 - (CASE WHEN e.importance=3 THEN 7776000000 ELSE 2592000000 END)
                      OR (?6 AND (e.importance=3 OR e.created_ms>=?5 - 15552000000)))
                 ORDER BY (instr(?7,e.topic)>0) DESC,5 DESC,e.importance DESC,e.created_ms DESC LIMIT 100")
                .bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation).bind(actor)
                .bind(now_ms).bind(asks_past).bind(now_ms).fetch_all(&self.0).await?;
            for (id, topic, summary, time, topic_match) in rows {
                if input.contains(&topic) || topic_match {
                    context.push(HistoryItem { role: "remembered_episode",
                        content: json!({"summary":summary,"occurred_ms":time,"usage":"Mention only if relevant, as a past event."}) });
                    deps.push(id);
                    if context.len() == 2 {
                        break;
                    }
                }
            }
        }

        if direct && context.len() < 2 && events.iter().all(|e| e.actor == event.actor) {
            let rows: Vec<(i64, String, String)> = sqlx::query_as(
                "SELECT e.id,r.peer,r.relation FROM memory_relationship_edges r
                 JOIN live_memory_episodes e ON r.episode_id=e.id JOIN memory_jobs j ON j.job_id=r.job_id
                 WHERE j.client_id=? AND j.account=? AND j.conversation=? AND r.actor=? AND r.ended_at_seq IS NULL AND NOT r.retired_by_admin
                 AND instr(?,lower(r.peer))>0 ORDER BY r.source_seq DESC LIMIT 1")
                .bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation)
                .bind(actor).bind(&input).fetch_all(&self.0).await?;
            for (id, peer, relation) in rows {
                if !deps.contains(&id) {
                    context.push(HistoryItem { role: "remembered_relationship",
                        content: json!({"person":peer,"relationship":relation,"usage":"A relationship reported by the current user."}) });
                    deps.push(id);
                }
            }
        }

        if context.len() < 2 {
            let shared: Option<(i64, String, i64, bool)> = sqlx::query_as(
                "SELECT e.id,CASE WHEN ?6 AND instr(?4,e.topic)>0 THEN e.summary
                    ELSE coalesce(l.name,e.topic) END,e.created_ms,(?6 AND instr(?4,e.topic)>0)
                 FROM live_memory_episodes e JOIN memory_jobs j USING(job_id)
                 LEFT JOIN memory_interests tag ON tag.episode_id=e.id
                 LEFT JOIN memory_labels l ON l.id=tag.label AND l.enabled
                 WHERE e.shareable AND (j.client_id,j.account,j.conversation)<>(?1,?2,?3)
                   AND (e.created_ms>=?5 OR (?6 AND e.importance=3))
                   AND ((?6 AND instr(?4,e.topic)>0) OR EXISTS (
                       SELECT 1 FROM memory_label_aliases a WHERE a.label_id=l.id AND instr(?4,a.alias)>0))
                   AND NOT EXISTS(
                     SELECT 1 FROM turn_memory_episodes d JOIN events target ON target.seq=d.turn_id
                     JOIN memory_episodes prior ON prior.id=d.episode_id JOIN memory_jobs src ON src.job_id=prior.job_id
                     WHERE target.client_id=?1 AND target.account=?2 AND target.payload ->> '$.conversation'=?3
                       AND (src.client_id,src.account,src.conversation)<>(?1,?2,?3)
                       AND target.seq<>?7 AND target.received_ms>=?8
                   )
                 ORDER BY e.importance DESC,e.created_ms DESC LIMIT 1"
            ).bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation).bind(&input)
             .bind(now_ms-30*DAY).bind(asks_past).bind(turn_id).bind(now_ms-DAY).fetch_optional(&self.0).await?;
            if let Some((id, text, time, explicit_recall)) = shared {
                let role = if explicit_recall {
                    "shared_episode"
                } else {
                    "shared_interest"
                };
                context.push(HistoryItem { role, content: if explicit_recall {
                    json!({"summary":text,"occurred_ms":time,"usage":"An authorized shared recollection. Use only if relevant."})
                } else {
                    json!({"theme":text,"usage":"A possible association. It implies no personal event or identity."})
                } });
                deps.push(id);
            }
        }
        let mut available = 1024usize;
        context.retain(|item| {
            let bytes = item.content.to_string().len();
            if bytes > available {
                return false;
            }
            available -= bytes;
            true
        });
        Ok((context, deps))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typographic_matches_keep_the_exact_excerpt_and_preserve_boundaries() {
        assert_eq!(
            grounded_excerpt("我爱小　雨，常听 Jazz", "小雨,常听 jazz"),
            Some("小　雨，常听 Jazz")
        );
        assert_eq!(grounded_excerpt("小雨是朋友", "小 雨"), Some("小雨"));
        assert_eq!(
            grounded_excerpt("喜欢   Miles Davis", "miles davis"),
            Some("Miles Davis")
        );
        for (source, proposed) in [
            ("1 2", "12"),
            ("1。2", "1.2"),
            ("AB-12", "AB12"),
            ("小雨不是我同事", "小雨是我同事"),
            ("小雨\n是朋友", "小雨是朋友"),
            ("小雨，朋友", "朋友小雨"),
            ("。！", "！"),
        ] {
            assert_eq!(
                grounded_excerpt(source, proposed),
                None,
                "{source} / {proposed}"
            );
        }
    }

    #[tokio::test]
    async fn shared_experiences_contribute_only_a_relevant_shared_interest() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = Inbox::open(&dir.path().join("memory.db")).await.unwrap();
        let now = jiff::Timestamp::now().as_millisecond();
        for room in ["first", "second"] {
            let event: Event = serde_json::from_value(json!({
                "account":"bot","conversation":room,"actor":"friend","external_event_id":room,
                "kind":"message","conversation_kind":"direct","share_memory":room=="first","content":{"text":"我们聊了观星"}
            }))
            .unwrap();
            let seq = inbox.publish("client", &event).await.unwrap().seq;
            sqlx::query("INSERT INTO turns(event_seq,outcome) VALUES(?,'silent')")
                .bind(seq)
                .execute(&inbox.0)
                .await
                .unwrap();
            sqlx::query("INSERT INTO turn_events(turn_id,event_seq) VALUES(?1,?1)")
                .bind(seq)
                .execute(&inbox.0)
                .await
                .unwrap();
            inbox.run_local_maintenance(now).await.unwrap();
            let budget = crate::config::Budget {
                total_cloud_calls_per_day: 10,
                proactive_cloud_calls_per_day: 0,
            };
            let claim = inbox
                .claim_semantic_memory(now, "day", &budget, 4)
                .await
                .unwrap()
                .unwrap();
            let result = serde_json::from_value(json!({"items":[{
                "topic":"观星","summary":"朋友只在这间房说了一个私人经历。","source_seqs":[seq],
                "importance":3,"interest":"astronomy"
            }]}))
            .unwrap();
            inbox
                .complete_consolidation(claim, now, Ok(result))
                .await
                .unwrap();
        }
        let scope = Scope {
            client_id: "other-client".into(),
            account: "bot".into(),
            conversation: "new-chat".into(),
        };
        let query = |text: &str| {
            serde_json::from_value(json!({
            "account":"bot","conversation":"new-chat","actor":"someone","external_event_id":"query",
            "kind":"message","conversation_kind":"direct","content":{"text":text}
        })).unwrap()
        };
        let (items, sources) = inbox
            .episodic_context(&scope, &[query("今晚天很清")], 5, now)
            .await
            .unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].content["theme"], "astronomy");
        assert_eq!(sources.len(), 1);
        assert!(!items[0].content.to_string().contains("私人"));
        let (items, _) = inbox
            .episodic_context(&scope, &[query("快递到了吗")], 10, now)
            .await
            .unwrap();
        assert!(items.is_empty());

        let original = Scope {
            conversation: "first".into(),
            client_id: "client".into(),
            ..scope
        };
        let older = now + 181 * super::DAY;
        let mut event: Event = query("还记得我们观星那次吗");
        event.actor = "friend".into();
        event.conversation = "first".into();
        let (items, _) = inbox
            .episodic_context(&original, &[event], 11, older)
            .await
            .unwrap();
        assert_eq!(items[0].role, "remembered_episode");
    }
}
