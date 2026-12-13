//! Explicit global search, offered by the host only while the operator enables it.

use super::Inbox;

pub(super) mod experience;
mod self_activity;
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub const GLOBAL_MEMORY_TOOL: &str = "memory_search";
pub const GLOBAL_MEMORY_TARGET: &str = "host:memory";

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GlobalMemoryQuery {
    pub include_context: bool,
    pub query: Option<String>,
    pub platform: Option<String>,
    pub account: Option<String>,
    pub conversation: Option<String>,
    pub actor: Option<String>,
    pub limit: Option<u32>,
    pub kind: Option<MemoryLookupKind>,
    pub other_conversations: bool,
    pub recent_minutes: Option<u32>,
    pub linked_identity_only: bool,
    pub since: Option<String>,
    pub until: Option<String>,
    pub before_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryLookupKind {
    History,
    Memory,
    SelfActivity,
    Experience,
}

#[derive(Default)]
struct LookupSources {
    revision: i64,
    global: Vec<(String, i64)>,
    activities: Vec<i64>,
    peers: BTreeSet<(String, String, String, String)>,
}

type LookupRow = (
    String,
    i64,
    String,
    String,
    String,
    String,
    Option<String>,
    String,
    i64,
    String,
    i64,
    i64,
    i64,
    String,
    Option<String>,
);

#[derive(Clone, Copy)]
struct Position {
    matches: i64,
    time: i64,
    record_type: i64,
    record_id: i64,
    as_of: i64,
}

impl Position {
    fn parse(cursor: &str) -> Result<Self, &'static str> {
        let mut values = cursor.split(':').map(str::parse::<i64>);
        if let [
            Some(Ok(matches)),
            Some(Ok(time)),
            Some(Ok(record_type)),
            Some(Ok(record_id)),
            Some(Ok(as_of)),
        ] = std::array::from_fn(|_| values.next())
            && values.next().is_none()
            && (0..=32).contains(&matches)
            && (1..=5).contains(&record_type)
            && (record_id > 0 || (record_type == 5 && record_id < 0))
            && Timestamp::from_millisecond(time).is_ok()
            && Timestamp::from_millisecond(as_of).is_ok()
        {
            Ok(Self {
                matches,
                time,
                record_type,
                record_id,
                as_of,
            })
        } else {
            Err("before_id")
        }
    }

    fn cursor(self) -> String {
        format!(
            "{}:{}:{}:{}:{}",
            self.matches, self.time, self.record_type, self.record_id, self.as_of
        )
    }
}

struct SearchBounds {
    since: Option<i64>,
    until: Option<i64>,
    before: Option<Position>,
}

impl GlobalMemoryQuery {
    fn terms(&self) -> BTreeSet<String> {
        self.query
            .as_deref()
            .unwrap_or("")
            .split_whitespace()
            .map(str::to_ascii_lowercase)
            .collect()
    }

    fn bounds(&self, zone: &str) -> Result<SearchBounds, &'static str> {
        let before = self.before_id.as_deref().map(Position::parse).transpose()?;
        let anchor = before.map_or_else(Timestamp::now, |p| {
            Timestamp::from_millisecond(p.as_of).unwrap()
        });
        let parse_date = |date: Option<&str>| -> Result<Option<i64>, jiff::Error> {
            date.map(|value| {
                if matches!(value, "today" | "yesterday" | "tomorrow") {
                    let tz = crate::model::resolve_timezone(zone);
                    let today = anchor.to_zoned(tz.clone()).date();
                    let date = match value {
                        "yesterday" => today.yesterday()?,
                        "tomorrow" => today.tomorrow()?,
                        _ => today,
                    };
                    return Ok(date
                        .at(0, 0, 0, 0)
                        .to_zoned(tz)?
                        .timestamp()
                        .as_millisecond());
                }
                value
                    .parse::<Timestamp>()
                    .map(|stamp| stamp.as_millisecond())
            })
            .transpose()
        };
        let since = parse_date(self.since.as_deref()).map_err(|_| "since")?;
        let until = parse_date(self.until.as_deref()).map_err(|_| "until")?;
        if since
            .zip(until)
            .is_some_and(|(since, until)| since >= until)
        {
            return Err("until");
        }
        Ok(SearchBounds {
            since,
            until,
            before,
        })
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        self.validate_in_timezone("system")
    }
    pub fn validate_in_timezone(&self, zone: &str) -> Result<(), &'static str> {
        self.validated_bounds(zone).map(|_| ())
    }
    fn validated_bounds(&self, zone: &str) -> Result<SearchBounds, &'static str> {
        let bounds = self.bounds(zone)?;
        let activity = matches!(
            self.kind,
            Some(MemoryLookupKind::SelfActivity | MemoryLookupKind::Experience)
        );
        if bounds
            .before
            .is_some_and(|position| (position.record_type == 5) != activity)
        {
            return Err("before_id");
        }
        if activity && self.actor.is_some() {
            return Err("actor");
        }
        if self.terms().len() > 32 {
            return Err("query");
        }
        if self.include_context && !activity {
            return Err("include_context");
        }
        Ok(bounds)
    }
}

// FTS only narrows the candidate ids. The ordinary visibility, literal substring
// and ranking predicates remain authoritative, including for quoted operators.
fn history_statement(terms: &BTreeSet<String>) -> (&'static str, Option<String>) {
    use std::sync::LazyLock;
    const FULL: &str = include_str!("lookup/history.sql");
    fn restrict(predicate: &str) -> String {
        let candidates = format!(
            "candidates AS MATERIALIZED (SELECT rowid AS id FROM history_fts WHERE ?1 AND {predicate}),"
        );
        FULL.replacen("WITH ", &format!("WITH {candidates} "), 1)
            .replace(
                "/*event_candidates*/",
                "AND e.seq IN (SELECT id FROM candidates WHERE id>0)",
            )
            .replace(
                "/*reply_candidates*/",
                "AND a.action_id IN (SELECT -id FROM candidates WHERE id<0)",
            )
    }
    static LONG: LazyLock<String> = LazyLock::new(|| restrict("history_fts MATCH ?20"));
    static SHORT: LazyLock<String> =
        LazyLock::new(|| restrict("EXISTS (SELECT 1 FROM terms WHERE instr(lower(body),term)>0)"));
    if terms.is_empty() {
        return (FULL, None);
    }
    if terms
        .iter()
        .any(|t| t.chars().count() < 3 || t.contains('\0'))
    {
        return (&SHORT, None);
    }
    // The compact index stores no positions. A bounded sample of trigrams
    // is necessary for each term, the final instr() checks the entire phrase.
    let escaped = terms
        .iter()
        .map(|term| {
            let chars = term.chars().collect::<Vec<_>>();
            let end = chars.len() - 3;
            let grams = [0, end / 2, end]
                .into_iter()
                .map(|i| {
                    let gram = chars[i..i + 3].iter().collect::<String>();
                    format!("\"{}\"", gram.replace('"', "\"\""))
                })
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
                .join(" AND ");
            format!("({grams})")
        })
        .collect::<Vec<_>>()
        .join(" OR ");
    (&LONG, Some(escaped))
}

impl Inbox {
    pub async fn global_memory_search(
        &self,
        action_id: i64,
        filters: &GlobalMemoryQuery,
    ) -> Result<Value, sqlx::Error> {
        self.global_memory_search_in_timezone(action_id, filters, "system")
            .await
    }

    pub async fn global_memory_search_in_timezone(
        &self,
        action_id: i64,
        filters: &GlobalMemoryQuery,
        timezone: &str,
    ) -> Result<Value, sqlx::Error> {
        let bounds = filters
            .validated_bounds(timezone)
            .map_err(|field| sqlx::Error::Protocol(format!("invalid memory search {field}")))?;
        let terms = filters.terms();
        let as_of = bounds.before.map_or_else(
            || Timestamp::now().as_millisecond(),
            |position| position.as_of,
        );
        let recent_start = filters
            .recent_minutes
            .map(|minutes| as_of - i64::from(minutes.clamp(1, 120)) * 60_000);
        let limit = filters.limit.unwrap_or(6).clamp(1, 8) as usize;
        // A long read holds a WAL snapshot, never the writer reservation.
        let mut tx = self.0.begin().await?;
        let revision = sqlx::query_scalar("SELECT coalesce(max(id),0) FROM memory_admin_edits")
            .fetch_one(&mut *tx)
            .await?;
        let mut sources = LookupSources {
            revision,
            ..Default::default()
        };
        let turn: i64 = sqlx::query_scalar(
            "SELECT event_seq FROM actions WHERE action_id=? AND status='in_flight'
             AND payload ->> '$.client_id'='host:memory' AND payload ->> '$.tool'='memory_search'",
        )
        .bind(action_id)
        .fetch_one(&mut *tx)
        .await?;
        if matches!(
            filters.kind,
            Some(MemoryLookupKind::SelfActivity | MemoryLookupKind::Experience)
        ) {
            let result =
                Self::search_self_activity(&mut tx, turn, filters, bounds, timezone, &mut sources)
                    .await?;
            tx.commit().await?;
            self.register_lookup(action_id, turn, sources).await?;
            return Ok(result);
        }
        let history = !matches!(filters.kind, Some(MemoryLookupKind::Memory));
        let memory = !matches!(filters.kind, Some(MemoryLookupKind::History));
        let (statement, pattern) = history_statement(&terms);
        let mut query = sqlx::query_as(statement)
            .bind(history)
            .bind(memory)
            .bind(json!(terms).to_string())
            .bind(&filters.platform)
            .bind(&filters.account)
            .bind(&filters.conversation)
            .bind(&filters.actor)
            .bind((limit + 1) as u32)
            .bind(filters.other_conversations)
            .bind(turn)
            .bind(recent_start)
            .bind(filters.linked_identity_only)
            .bind(bounds.since)
            .bind(bounds.until)
            .bind(bounds.before.map(|position| position.matches))
            .bind(bounds.before.map(|position| position.time))
            .bind(bounds.before.map(|position| position.record_type))
            .bind(bounds.before.map(|position| position.record_id))
            .bind(as_of);
        if let Some(pattern) = pattern {
            query = query.bind(pattern);
        }
        let rows: Vec<LookupRow> = query.fetch_all(&mut *tx).await?;
        let mut entries = Vec::new();
        let mut remaining = 12 * 1024;
        let mut cursor = None;
        let mut more = false;
        for (
            kind,
            id,
            platform,
            account,
            room,
            actor,
            actor_name,
            text,
            at,
            time_source,
            matches,
            record_type,
            record_id,
            client,
            owner,
        ) in rows
        {
            if entries.len() == limit {
                more = true;
                break;
            }
            let excerpt = &text[..text.floor_char_boundary(text.len().min(640))];
            let entry = json!({"kind":kind, "source_id":id, "platform":platform,
                "account":account,"conversation":room,"actor":actor,"actor_name":actor_name,"time_ms":at,"text":excerpt,
                "message_time":crate::model::time_value(Some(at), &time_source, timezone),
                "match_count":matches,"text_truncated":text.len()>excerpt.len()});
            let bytes = entry.to_string().len() + 1;
            if bytes > remaining {
                more = true;
                break;
            }
            remaining -= bytes;
            if filters.linked_identity_only {
                sources.peers.insert((
                    client,
                    account,
                    room,
                    owner.ok_or(sqlx::Error::RowNotFound)?,
                ));
            }
            sources.global.push((kind, id));
            entries.push(entry);
            cursor = Some(
                Position {
                    matches,
                    time: at,
                    record_type,
                    record_id,
                    as_of,
                }
                .cursor(),
            );
        }
        tx.commit().await?;
        self.register_lookup(action_id, turn, sources).await?;
        Ok(json!({"entries":entries,"next_before_id":cursor.filter(|_| more)}))
    }

    async fn register_lookup(
        &self,
        action: i64,
        turn: i64,
        sources: LookupSources,
    ) -> Result<(), sqlx::Error> {
        if sources.global.is_empty() && sources.activities.is_empty() {
            return Ok(());
        }
        let mut tx = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let active:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM actions WHERE action_id=? AND event_seq=? AND status='in_flight'
        AND payload ->> '$.client_id'='host:memory' AND payload ->> '$.tool'='memory_search')")
          .bind(action).bind(turn).fetch_one(&mut *tx).await?;
        if !active {
            return Err(sqlx::Error::RowNotFound);
        }
        for (client, account, room, actor) in sources.peers {
            sqlx::query("INSERT OR IGNORE INTO turn_linked_identities VALUES (?,?,?,?,?)")
                .bind(turn)
                .bind(client)
                .bind(account)
                .bind(room)
                .bind(actor)
                .execute(&mut *tx)
                .await?;
        }
        for (kind, id) in sources.global {
            sqlx::query("INSERT OR IGNORE INTO turn_global_memory_sources VALUES (?,?,?)")
                .bind(turn)
                .bind(kind)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        for id in sources.activities {
            sqlx::query("INSERT OR IGNORE INTO turn_self_activity_sources VALUES (?,?)")
                .bind(turn)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        Self::record_admin_memory_snapshot(&mut tx, turn, sources.revision).await?;
        // Recheck under the writer lock, also covering edits during the read.
        if Self::has_invalid_memory(&mut tx, turn).await? {
            return Err(sqlx::Error::Protocol("memory changed during lookup".into()));
        }
        tx.commit().await
    }

    pub async fn action_uses_global_memory(&self, action_id: i64) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM actions a JOIN turn_global_memory_sources d
            ON d.turn_id=a.event_seq WHERE a.action_id=?1
            UNION ALL SELECT 1 FROM actions a JOIN turn_self_activity_sources d
            ON d.turn_id=a.event_seq WHERE a.action_id=?1)",
        )
        .bind(action_id)
        .fetch_one(&self.0)
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Event;

    async fn publish(db: &Inbox, client: &str, id: &str, text: &str) -> i64 {
        let event: Event = serde_json::from_value(json!({
            "account":"account","conversation":"room","actor":"member",
            "external_event_id":id,"kind":"message","conversation_kind":"direct","content":{"text":text}
        }))
        .unwrap();
        db.publish(client, &event).await.unwrap().seq
    }

    #[tokio::test]
    async fn lookup_reads_other_unshared_chats_and_rechecks_withdrawal() {
        let dir = tempfile::tempdir().unwrap();
        let db = Inbox::open(&dir.path().join("db")).await.unwrap();
        let foreign = publish(&db, "remote", "foreign", "keyboard delivered").await;
        let local = publish(&db, "local", "local", "what did we say?").await;
        sqlx::query("INSERT INTO turns(event_seq,outcome) VALUES (?, 'action_recorded'), (?, 'action_recorded')")
            .bind(foreign).bind(local).execute(&db.0).await.unwrap();
        let reply = json!({"client_id":"remote","account":"account","conversation":"room","text":"the keyboard looks good"});
        sqlx::query("INSERT INTO actions(event_seq,step_no,ordinal,payload,status) VALUES (?,0,0,?,'succeeded')")
            .bind(foreign).bind(reply.to_string()).execute(&db.0).await.unwrap();
        let action: i64 = sqlx::query_scalar(
            "INSERT INTO actions(event_seq,step_no,ordinal,payload,status) VALUES (?,0,0,?,'in_flight') RETURNING action_id"
        ).bind(local).bind(json!({"client_id":GLOBAL_MEMORY_TARGET,"tool":GLOBAL_MEMORY_TOOL}).to_string())
          .fetch_one(&db.0).await.unwrap();
        let filters = GlobalMemoryQuery {
            query: Some("keyboard".into()),
            platform: Some("remote".into()),
            kind: Some(MemoryLookupKind::History),
            ..Default::default()
        };
        let data = db.global_memory_search(action, &filters).await.unwrap();
        let entries = data["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().all(|entry| entry["platform"] == "remote"));
        assert!(entries.iter().any(|entry| entry["actor"] == "assistant"));
        assert!(db.action_uses_global_memory(action).await.unwrap());
        assert!(!db.turn_memory_invalidated(local).await.unwrap());

        let unrelated = publish(&db, "unrelated", "third", "a different person").await;
        let window = GlobalMemoryQuery {
            kind: Some(MemoryLookupKind::History),
            other_conversations: true,
            recent_minutes: Some(15),
            linked_identity_only: true,
            ..Default::default()
        };
        assert_eq!(
            db.global_memory_search(action, &window).await.unwrap()["entries"],
            json!([])
        );
        sqlx::raw_sql(
            "INSERT INTO memory_identities VALUES ('remote','account','room','member','person');
             INSERT INTO memory_identities VALUES ('local','account','room','member','person');",
        )
        .execute(&db.0)
        .await
        .unwrap();
        let data = db.global_memory_search(action, &window).await.unwrap();
        let entries = data["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().all(|entry| entry["source_id"] == foreign));
        assert!(entries.iter().all(|entry| entry["source_id"] != unrelated));
        sqlx::query("DELETE FROM memory_identities WHERE client_id='local'")
            .execute(&db.0)
            .await
            .unwrap();
        assert!(db.turn_memory_invalidated(local).await.unwrap());
        sqlx::query(
            "INSERT INTO memory_identities VALUES ('local','account','room','member','person')",
        )
        .execute(&db.0)
        .await
        .unwrap();
        assert!(!db.turn_memory_invalidated(local).await.unwrap());
        sqlx::query("UPDATE events SET received_ms=0 WHERE seq=?")
            .bind(foreign)
            .execute(&db.0)
            .await
            .unwrap();
        assert_eq!(
            db.global_memory_search(action, &window).await.unwrap()["entries"],
            json!([])
        );

        let retract: Event = serde_json::from_value(json!({
            "account":"account","conversation":"room","actor":"member","external_event_id":"withdraw",
            "kind":"message.retract","relates_to":"foreign","content":{}
        })).unwrap();
        db.publish("remote", &retract).await.unwrap();
        assert!(db.turn_memory_invalidated(local).await.unwrap());
        assert_eq!(
            db.global_memory_search(action, &filters).await.unwrap()["entries"],
            json!([])
        );
    }

    #[tokio::test]
    async fn literal_index_and_interleaved_retraction() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Inbox::open(&tmp.path().join("test")).await.unwrap();
        let source = publish(&db, "other", "one", "测试中文关键词 a\"bc-123").await;
        let turn = publish(&db, "local", "q", "找一找").await;
        sqlx::query("INSERT INTO turns(event_seq,outcome) VALUES (?, 'action_recorded')")
            .bind(turn)
            .execute(&db.0)
            .await
            .unwrap();
        let id=sqlx::query_scalar("INSERT INTO actions(event_seq,step_no,ordinal,payload,status) VALUES (?,0,0,?,'in_flight') RETURNING action_id")
         .bind(turn).bind(json!({"client_id":GLOBAL_MEMORY_TARGET,"tool":GLOBAL_MEMORY_TOOL}).to_string()).fetch_one(&db.0).await.unwrap();
        for (term, hits) in [
            ("中文关键词", 1),
            ("a\"bc-123", 1),
            ("中文 a\"bc", 1),
            ("中文关问题键词", 0),
            ("NEAR(*)", 0),
        ] {
            let filters = GlobalMemoryQuery {
                query: Some(term.into()),
                ..Default::default()
            };
            let found = db.global_memory_search(id, &filters).await.unwrap();
            assert_eq!(found["entries"].as_array().unwrap().len(), hits, "{term}");
        }
        // Simulate the interval between finishing a read and recording its sources.
        let snapshot = LookupSources {
            global: vec![("event".into(), source)],
            ..Default::default()
        };
        let mut read = db.0.begin().await.unwrap();
        sqlx::query("SELECT count(*) FROM events")
            .fetch_one(&mut *read)
            .await
            .unwrap();
        let retract=serde_json::from_value(json!({"account":"account","conversation":"room","actor":"member","external_event_id":"del","kind":"message.retract","relates_to":"one","content":{}})).unwrap();
        db.publish("other", &retract).await.unwrap();
        read.commit().await.unwrap();
        assert!(db.register_lookup(id, turn, snapshot).await.is_err());
    }

    #[tokio::test]
    async fn time_window_and_ranked_cursor_preserve_messages_and_distinct_replies() {
        let dir = tempfile::tempdir().unwrap();
        let db = Inbox::open(&dir.path().join("db")).await.unwrap();
        let send = |text: &str, at: &str| {
            let stamp = at.parse::<Timestamp>().unwrap().as_millisecond();
            serde_json::from_value::<Event>(json!({
                "account":"account","conversation":"room","actor":"member","external_event_id":at,
                "kind":"message","content":{"text":text},"sent_at_ms":stamp
            }))
            .unwrap()
        };
        let first = "2026-12-03T23:58:00+08:00";
        let since = "2026-12-03T18:00:00+08:00";
        let until = "2026-12-04T06:00:00+08:00";
        let top = db
            .publish("remote", &send("晚安，我现在睡觉", first))
            .await
            .unwrap()
            .seq;
        db.publish("remote", &send("晚安", "2026-12-04T00:15:00+08:00"))
            .await
            .unwrap();
        db.publish("remote", &send("晚安 我要睡觉", until))
            .await
            .unwrap();
        db.publish("remote", &send("没关系", "2026-12-03T20:00:00+08:00"))
            .await
            .unwrap();
        db.publish(
            "remote",
            &send("晚安 我要睡觉", "2026-12-03T17:00:00+08:00"),
        )
        .await
        .unwrap();
        let local = publish(&db, "local", "query", "昨晚我什么时候睡的？").await;
        sqlx::query("INSERT INTO turns(event_seq,outcome) VALUES (?, 'silent'), (?, 'silent')")
            .bind(top)
            .bind(local)
            .execute(&db.0)
            .await
            .unwrap();
        for (ordinal, text) in ["晚安，早点睡觉", "晚安，记得睡觉"].into_iter().enumerate()
        {
            sqlx::query(
                "INSERT INTO actions(event_seq,step_no,ordinal,payload,status,completed_ms)
                 VALUES (?1,0,?2,?3,'succeeded',?4)",
            )
            .bind(top)
            .bind(ordinal as i64)
            .bind(
                json!({"client_id":"remote","account":"account","conversation":"room","text":text})
                    .to_string(),
            )
            .bind(first.parse::<Timestamp>().unwrap().as_millisecond())
            .execute(&db.0)
            .await
            .unwrap();
        }
        let action: i64 = sqlx::query_scalar(
            "INSERT INTO actions(event_seq,step_no,ordinal,payload,status) VALUES (?,0,0,?,'in_flight') RETURNING action_id"
        ).bind(local).bind(json!({"client_id":GLOBAL_MEMORY_TARGET,"tool":GLOBAL_MEMORY_TOOL}).to_string())
          .fetch_one(&db.0).await.unwrap();
        let mut filters = GlobalMemoryQuery {
            kind: Some(MemoryLookupKind::History),
            query: Some("睡觉 晚安\t晚安".into()),
            since: Some(since.into()),
            until: Some(until.into()),
            limit: Some(1),
            ..Default::default()
        };
        let mut entries = Vec::new();
        for _ in 0..4 {
            let data = db
                .global_memory_search_in_timezone(action, &filters, "Asia/Shanghai")
                .await
                .unwrap();
            assert_eq!(data["entries"].as_array().unwrap().len(), 1);
            entries.push(data["entries"][0].clone());
            filters.before_id = data["next_before_id"].as_str().map(str::to_owned);
        }
        assert!(filters.before_id.is_none());
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry["text"].as_str().unwrap())
                .collect::<Vec<_>>(),
            [
                "晚安，记得睡觉",
                "晚安，早点睡觉",
                "晚安，我现在睡觉",
                "晚安"
            ]
        );
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry["match_count"].as_i64().unwrap())
                .collect::<Vec<_>>(),
            [2, 2, 2, 1]
        );
        assert_eq!(entries[2]["message_time"]["source"], "platform");
        assert!(
            entries[2]["message_time"]["local"]
                .as_str()
                .unwrap()
                .contains("+08:00")
        );
        assert_eq!(entries[0]["source_id"], entries[1]["source_id"]);
    }

    #[test]
    fn search_validates_bounds_and_cursor() {
        let mut query = GlobalMemoryQuery {
            since: Some("2026-12-03T18:00:00".into()),
            ..Default::default()
        };
        assert_eq!(query.validate(), Err("since"));
        query.since = Some("2026-12-03T18:00:00+08:00".into());
        query.until = Some("2026-12-03T09:00:00Z".into());
        assert_eq!(query.validate(), Err("until"));
        query.until = None;
        query.before_id = Some("0:0:9:1:0".into());
        assert_eq!(query.validate(), Err("before_id"));
    }
}
