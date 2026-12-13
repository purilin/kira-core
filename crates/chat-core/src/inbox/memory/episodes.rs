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
    #[serde(default)]
    peer: String,
    #[serde(default)]
    with_kira: bool,
    relation: String,
    source_seq: i64,
    #[serde(default)]
    confidence: Confidence,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Confidence {
    Inferred,
    #[default]
    Confirmed,
}

impl Confidence {
    fn as_str(self) -> &'static str {
        match self {
            Self::Inferred => "inferred",
            Self::Confirmed => "confirmed",
        }
    }
}

const RELATION_CUES: &[&str] = &[
    "开发",
    "维护",
    "主人",
    "朋友",
    "熟人",
    "同学",
    "同事",
    "室友",
    "邻居",
    "老师",
    "学生",
    "家人",
    "兄弟",
    "姐妹",
    "小号",
    "搭档",
    "队友",
    "同伴",
    "developer",
    "maintainer",
    "owner",
    "friend",
    "colleague",
    "classmate",
    "roommate",
    "partner",
    "teammate",
    "alternate account",
];

struct GroupEdge<'a> {
    actor: &'a str,
    peer: &'a str,
    relation: &'a str,
    supporting_name_seq: Option<i64>,
}

fn group_edge<'a>(
    claim: &'a SemanticMemoryClaim,
    edge: &'a Relationship,
    sources: &[i64],
) -> Option<GroupEdge<'a>> {
    if edge.peer.is_empty() || edge.peer.len() > 256 || edge.peer.chars().any(char::is_control) {
        return None;
    }
    let source = claim
        .evidence
        .iter()
        .find(|e| e.seq == edge.source_seq && sources.contains(&e.seq))?;
    let person = source.group.as_ref()?;
    if person.actor == edge.peer {
        return None;
    }
    let relation = edge.relation.trim();
    if relation.is_empty() || relation.len() > 64 || relation.chars().any(char::is_control) {
        return None;
    }
    let peer = claim.group_people.iter().find(|p| p.actor == edge.peer);
    let identifiable_name = peer.filter(|candidate| {
        claim
            .group_people
            .iter()
            .filter(|p| p.name == candidate.name)
            .count()
            == 1
    });
    let references_peer = |entry: &super::SemanticEvidence| {
        entry.group.as_ref().is_some_and(|group| {
            group.mentions.contains(&edge.peer)
                || group.quoted_actor.as_deref() == Some(edge.peer.as_str())
                || identifiable_name
                    .is_some_and(|p| grounded_excerpt(&entry.text, &p.name).is_some())
        })
    };
    let (relation, supporting_name_seq) = if edge.confidence == Confidence::Confirmed {
        if !references_peer(source) {
            return None;
        }
        let explicitly_mentioned = person.mentions.contains(&edge.peer);
        let via_name =
            !explicitly_mentioned && person.quoted_actor.as_deref() != Some(edge.peer.as_str());
        let relation = grounded_excerpt(&source.text, relation)?;
        let proposed = relation.to_lowercase();
        let text = source.text.to_lowercase();
        if !explicitly_mentioned
            && !RELATION_CUES.iter().any(|cue| proposed.contains(cue))
            && !["是我的", "是我以前的", "是我们", "is my ", "are my "]
                .iter()
                .any(|cue| text.contains(cue))
        {
            return None;
        }
        (
            relation,
            identifiable_name.filter(|_| via_name).map(|p| p.seq),
        )
    } else {
        let related: Vec<_> = claim
            .evidence
            .iter()
            .filter(|e| sources.contains(&e.seq))
            .collect();
        let peer_spoke = related
            .iter()
            .any(|e| e.group.as_ref().is_some_and(|g| g.actor == edge.peer));
        let linked_messages = related
            .iter()
            .filter(|e| {
                e.group.as_ref().is_some_and(|g| {
                    (g.actor == person.actor && references_peer(e))
                        || (g.actor == edge.peer
                            && (g.mentions.contains(&person.actor)
                                || g.quoted_actor.as_deref() == Some(person.actor.as_str())))
                })
            })
            .count();
        let card = identifiable_name.filter(|p| {
            person.name.as_ref().is_some_and(|name| {
                let lowered = name.to_lowercase();
                let proposed = relation.to_lowercase();
                name != &p.name
                    && grounded_excerpt(name, &p.name).is_some()
                    && RELATION_CUES
                        .iter()
                        .any(|cue| lowered.contains(cue) && proposed.contains(cue))
            })
        });
        let corroborated =
            related.len() >= 2 && (linked_messages >= 2 || (linked_messages >= 1 && peer_spoke));
        if !corroborated && card.is_none() {
            return None;
        }
        (relation, card.or(identifiable_name).map(|p| p.seq))
    };
    Some(GroupEdge {
        actor: &person.actor,
        peer: &edge.peer,
        relation,
        supporting_name_seq,
    })
}

fn kira_edge<'a>(
    claim: &'a SemanticMemoryClaim,
    edge: &'a Relationship,
    sources: &[i64],
) -> Option<GroupEdge<'a>> {
    if !edge.peer.is_empty()
        || edge.confidence != Confidence::Confirmed
        || !sources.contains(&edge.source_seq)
    {
        return None;
    }
    let evidence = claim
        .evidence
        .iter()
        .find(|item| item.seq == edge.source_seq)?;
    let relation = grounded_excerpt(&evidence.text, &edge.relation)?;
    let text = evidence.text.to_lowercase();
    let label = relation.to_lowercase();
    let names_kira = text.contains("kira") || text.contains("琪拉");
    let addresses_kira = claim.direct
        && ["你", "you ", "your "]
            .iter()
            .any(|word| text.contains(word));
    let role = RELATION_CUES.iter().any(|word| label.contains(word))
        || ["用户", "管理员", "user", "admin"]
            .iter()
            .any(|word| label.contains(word));
    if relation.len() > 64 || !role || !(evidence.mentions_kira || names_kira || addresses_kira) {
        return None;
    }
    let actor = evidence
        .group
        .as_ref()
        .map_or(claim.actor.as_str(), |group| group.actor.as_str());
    Some(GroupEdge {
        actor,
        peer: "",
        relation,
        supporting_name_seq: None,
    })
}

async fn save_edge(
    conn: &mut SqliteConnection,
    job: i64,
    edge: GroupEdge<'_>,
    episode: i64,
    source: i64,
    confidence: Confidence,
) -> Result<(), sqlx::Error> {
    let previous: Vec<i64> = sqlx::query_scalar(
        "SELECT episode_id FROM memory_relationship_edges
         WHERE job_id=? AND actor=? AND peer=? AND ended_at_seq IS NULL AND NOT retired_by_admin",
    )
    .bind(job)
    .bind(edge.actor)
    .bind(edge.peer)
    .fetch_all(&mut *conn)
    .await?;
    let inserted = sqlx::query(
        "INSERT INTO memory_relationship_edges(job_id,actor,peer,relation,episode_id,source_seq,confidence)
         SELECT ?1,?2,?3,?4,?5,?6,?7
         WHERE NOT EXISTS (SELECT 1 FROM memory_relationship_overrides o
                           WHERE (o.job_id,o.actor,o.peer)=(?1,?2,?3))
           AND NOT EXISTS (
               SELECT 1 FROM memory_relationship_edges r
               LEFT JOIN live_memory_episodes e ON e.id=r.episode_id
               WHERE (r.job_id,r.actor,r.peer)=(?1,?2,?3)
                 AND (r.operator_revision>0 OR
                     (r.ended_at_seq IS NULL AND NOT r.retired_by_admin AND e.id IS NOT NULL
                      AND ((r.confidence='confirmed' AND ?7='inferred')
                           OR (r.confidence=?7 AND (r.source_seq>=?6 OR r.relation=?4)))))
           )
         ON CONFLICT(job_id,actor,peer,source_seq) DO UPDATE SET
             confidence=excluded.confidence,relation=excluded.relation,episode_id=excluded.episode_id,
             ended_at_seq=NULL
         WHERE memory_relationship_edges.confidence='inferred' AND excluded.confidence='confirmed'
           AND memory_relationship_edges.operator_revision=0 AND NOT memory_relationship_edges.retired_by_admin",
    ).bind(job).bind(edge.actor).bind(edge.peer).bind(edge.relation).bind(episode).bind(source).bind(confidence.as_str())
        .execute(&mut *conn).await?;
    if inserted.rows_affected() != 0 {
        sqlx::query(
            "UPDATE memory_relationship_edges SET ended_at_seq=?4
             WHERE job_id=?1 AND actor=?2 AND peer=?3 AND source_seq<>?4 AND ended_at_seq IS NULL",
        )
        .bind(job)
        .bind(edge.actor)
        .bind(edge.peer)
        .bind(source)
        .execute(&mut *conn)
        .await?;
        for replaced in previous {
            sqlx::query("INSERT INTO memory_admin_edits(kind,source_id) VALUES ('episode',?)")
                .bind(replaced)
                .execute(&mut *conn)
                .await?;
        }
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
            let Some(last) = sources
                .last()
                .copied()
                .filter(|last| direct || *last > claim.previous_cursor)
            else {
                continue;
            };
            let group_relationship = item.relationship.as_ref().and_then(|edge| {
                if edge.with_kira {
                    kira_edge(claim, edge, &sources)
                } else if !direct {
                    group_edge(claim, edge, &sources)
                } else {
                    None
                }
            });
            let inferred = item
                .relationship
                .as_ref()
                .is_some_and(|edge| edge.confidence == Confidence::Inferred);
            let with_kira = item
                .relationship
                .as_ref()
                .is_some_and(|edge| edge.with_kira);
            if (inferred || with_kira) && group_relationship.is_none() {
                continue;
            }
            if let Some(seq) = group_relationship
                .as_ref()
                .and_then(|edge| edge.supporting_name_seq)
                && !sources.contains(&seq)
            {
                let valid: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM group_person_messages WHERE seq=?)",
                )
                .bind(seq)
                .fetch_one(&mut *conn)
                .await?;
                if !valid {
                    continue;
                }
                sources.push(seq);
                sources.sort_unstable();
            }
            let (topic, summary) = if inferred || with_kira {
                let edge = group_relationship
                    .as_ref()
                    .expect("validated inferred relationship");
                let key = json!([edge.actor, edge.peer, sources]).to_string();
                (
                    format!("relationship:{:x}", Sha256::digest(key)),
                    if with_kira {
                        "Relationship with Kira"
                    } else {
                        "Group relationship impression (unconfirmed)"
                    },
                )
            } else {
                (topic, summary)
            };
            let source_ms: i64 = sqlx::query_scalar("SELECT received_ms FROM events WHERE seq=?")
                .bind(last)
                .fetch_one(&mut *conn)
                .await?;
            let Some(id) = sqlx::query_scalar::<_, i64>(
                "INSERT INTO memory_episodes(job_id,actor,topic,summary,importance,created_ms,source_seqs,source_seq,shareable,relationship_only)
                 VALUES (?,?,?,?,?,?,?7,?8,NOT ?9 AND NOT EXISTS (
                    SELECT 1 FROM json_each(?7) s JOIN events e ON e.seq=s.value
                    WHERE COALESCE(e.payload ->> '$.share_memory', 0) <> 1
                 ),?9) ON CONFLICT(job_id,actor,topic,source_seq) DO UPDATE SET id=memory_episodes.id
                     WHERE ?10 AND NOT EXISTS (
                        SELECT 1 FROM json_each(?7) proposed
                        WHERE NOT EXISTS (SELECT 1 FROM json_each(memory_episodes.source_seqs) existing
                                          WHERE existing.value=proposed.value)
                     ) RETURNING id")
                .bind(claim.job_id).bind(&claim.actor).bind(topic).bind(summary)
                .bind(item.importance).bind(if source_ms > 0 { source_ms } else { now_ms })
                .bind(json!(sources).to_string()).bind(last).bind(inferred || with_kira).bind(item.relationship.is_some()).fetch_optional(&mut *conn).await?
            else { continue; };
            if let (Some(edge), Some(relationship)) = (group_relationship, &item.relationship) {
                save_edge(
                    conn,
                    claim.job_id,
                    edge,
                    id,
                    relationship.source_seq,
                    relationship.confidence,
                )
                .await?;
            }
            if inferred || with_kira {
                continue;
            }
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
                    && !edge.with_kira
                    && let Some(source) = source_text(edge.source_seq)
                    && let Some(peer) = grounded_excerpt(source, &edge.peer)
                    && let Some(relation) = grounded_excerpt(source, &edge.relation)
                    && peer.len() <= 64
                    && relation.len() <= 64
                {
                    save_edge(
                        conn,
                        claim.job_id,
                        GroupEdge {
                            actor: &claim.actor,
                            peer,
                            relation,
                            supporting_name_seq: None,
                        },
                        id,
                        edge.source_seq,
                        Confidence::Confirmed,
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
                    if seq <= claim.previous_cursor || !sources.contains(&seq) {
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
            let mut rows: Vec<(i64, String, String, i64, bool, i64)> = sqlx::query_as(
                "SELECT e.id,e.topic,e.summary,e.created_ms,EXISTS(SELECT 1 FROM memory_interests i
                    WHERE i.episode_id=e.id AND ((i.label GLOB '~*' AND instr(?7,substr(i.label,2))>0) OR EXISTS(
                        SELECT 1 FROM memory_labels l JOIN memory_label_aliases a ON a.label_id=l.id
                        WHERE l.id=i.label AND l.enabled AND instr(?7,a.alias)>0))), e.importance
                    FROM live_memory_episodes e JOIN memory_jobs j USING(job_id)
                 WHERE j.client_id=?1 AND j.account=?2 AND j.conversation=?3 AND e.actor=?4 AND NOT e.relationship_only
                 AND (e.created_ms>=?5 - (CASE WHEN e.importance=3 THEN 7776000000 ELSE 2592000000 END)
                      OR (?6 AND (e.importance=3 OR e.created_ms>=?5 - 15552000000)))
                 ORDER BY (instr(?7,e.topic)>0) DESC,5 DESC,e.importance DESC,e.created_ms DESC LIMIT 100")
                .bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation).bind(actor)
                .bind(now_ms).bind(asks_past).bind(&input).fetch_all(&self.0).await?;
            // Explicit recall can still reach older material. Never promote an unrelated episode.
            rows.sort_by_cached_key(|(_, topic, _, time, _, importance)| {
                let age = now_ms.saturating_sub(*time).max(0) as f64 / DAY as f64;
                let half_life = match importance {
                    3 => 60.,
                    2 => 21.,
                    _ => 7.,
                };
                let retention = (-age / half_life).exp2();
                std::cmp::Reverse((
                    input.contains(topic),
                    ((*importance as f64 + 2.) * retention * 10000.) as u32,
                ))
            });
            for (id, topic, summary, time, topic_match, _) in rows {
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
            let rows: Vec<(i64, String, String, String)> = sqlx::query_as(
                "SELECT e.id,r.peer,r.relation,r.confidence FROM memory_relationship_edges r
                 JOIN live_memory_episodes e ON r.episode_id=e.id JOIN memory_jobs j ON j.job_id=r.job_id
                 WHERE j.client_id=? AND j.account=? AND j.conversation=? AND r.actor=? AND r.ended_at_seq IS NULL AND NOT r.retired_by_admin
                 AND r.peer<>'' AND instr(?,lower(r.peer))>0 ORDER BY r.source_seq DESC LIMIT 1")
                .bind(&scope.client_id).bind(&scope.account).bind(&scope.conversation)
                .bind(actor).bind(&input).fetch_all(&self.0).await?;
            for (id, peer, relation, confidence) in rows {
                if !deps.contains(&id) {
                    context.push(HistoryItem { role: "remembered_relationship",
                        content: json!({"person":peer,"relationship":relation,"confidence":confidence,"usage":"A relationship reported by the current user."}) });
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
                     WHERE target.client_id=?1 AND target.account=?2 AND json_extract(target.payload,'$.conversation')=?3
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
        let mut alias = query("今晚天很清");
        alias.actor = "friend".into();
        let (matched, _) = inbox
            .episodic_context(&original, &[alias], 10, now)
            .await
            .unwrap();
        assert_eq!(matched[0].role, "remembered_episode");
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
