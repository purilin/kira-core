use super::{AdminState, ApiError, ApiResponse, now_ms};
use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

#[derive(Deserialize)]
pub(super) struct Activity {
    days: Option<i64>,
    client_id: Option<String>,
    account: Option<String>,
    conversation: Option<String>,
    slot: Option<i64>,
    until: Option<i64>,
}

pub(super) async fn activity(
    State(state): State<AdminState>,
    Query(q): Query<Activity>,
) -> ApiResponse {
    let (days, bucket) = match q.days.unwrap_or(1) {
        1 => (1, 3_600_000),
        7 => (7, 21_600_000),
        30 => (30, 86_400_000),
        _ => return Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid_range")),
    };
    let latest = (now_ms() / bucket + 1) * bucket;
    let until = q.until.unwrap_or(latest);
    let span = days * 86_400_000;
    if until > latest
        || until < span
        || until % bucket != 0
        || q.slot
            .is_some_and(|slot| !(0..span / bucket).contains(&slot))
    {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid_range"));
    }
    let scope = [
        q.client_id.as_deref(),
        q.account.as_deref(),
        q.conversation.as_deref(),
    ];
    if scope.iter().flatten().any(|value| value.len() > 256) {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid_filter"));
    }
    let _permit = state
        .report_reads
        .acquire()
        .await
        .map_err(ApiError::internal)?;
    state
        .inbox
        .admin_activity(until - span, until, bucket, scope, q.slot)
        .await
        .map(Json)
        .map_err(ApiError::internal)
}

pub(super) async fn models(State(state): State<AdminState>) -> ApiResponse {
    let _permit = state
        .model_probe
        .try_acquire()
        .map_err(|_| ApiError::new(StatusCode::TOO_MANY_REQUESTS, "agy_busy"))?;
    kira_capabilities::ai::google_acp_models_with_auth(state.models.auth())
        .await
        .map(|items| Json(json!({"items":items})))
        .map_err(|code| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, code))
}

#[derive(Deserialize)]
pub(super) struct AcpModel {
    model: String,
}

pub(super) async fn thinking_levels(
    State(state): State<AdminState>,
    Query(q): Query<AcpModel>,
) -> ApiResponse {
    if q.model.is_empty() || !chat_core::config::valid_google_model_id(&q.model) {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid_acp_model"));
    }
    let _permit = state
        .model_probe
        .try_acquire()
        .map_err(|_| ApiError::new(StatusCode::TOO_MANY_REQUESTS, "agy_busy"))?;
    kira_capabilities::ai::google_acp_thinking_levels(&q.model, state.models.auth())
        .await
        .map(Json)
        .map_err(|code| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, code))
}

#[derive(Deserialize)]
pub(super) struct LogFilter {
    cursor: Option<String>,
    client_id: Option<String>,
    account: Option<String>,
    conversation: Option<String>,
    level: Option<String>,
    module: Option<String>,
    query: Option<String>,
    since: Option<String>,
    until: Option<String>,
}

pub(super) async fn logs(
    State(state): State<AdminState>,
    Query(q): Query<LogFilter>,
) -> ApiResponse {
    if [&q.level, &q.module, &q.query, &q.since, &q.until, &q.cursor]
        .into_iter()
        .flatten()
        .any(|s| s.len() > 128)
    {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid_filter"));
    }
    let scope = [
        q.client_id.clone(),
        q.account.clone(),
        q.conversation.clone(),
    ];
    if scope.iter().flatten().any(|s| s.len() > 256) {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid_filter"));
    }
    let permit = state
        .logs_read
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError::new(StatusCode::TOO_MANY_REQUESTS, "logs_busy"))?;
    let page = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        read_logs(&state.log_path, &q)
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(ApiError::internal)?;
    let (mut items, cursor) = page;
    let links = Value::Array(items.iter().map(|item| item["links"].clone()).collect());
    if !items.is_empty() {
        for (index, seq, client, platform, account, room, title) in state
            .inbox
            .admin_log_contexts(&links)
            .await
            .map_err(ApiError::internal)?
        {
            if let Some(item) = items.get_mut(index as usize) {
                item["context"] = json!({"event_seq":seq,"client_id":client,
                    "platform":platform,"account":account,"conversation":room,"title":title});
            }
        }
    }
    items.retain(|item| {
        ["client_id", "account", "conversation"]
            .into_iter()
            .zip(&scope)
            .all(|(key, value)| {
                value
                    .as_deref()
                    .is_none_or(|value| item["context"][key].as_str() == Some(value))
            })
    });
    Ok(Json(json!({"items":items,"next_cursor":cursor})))
}

fn read_logs(directory: &Path, q: &LogFilter) -> std::io::Result<(Vec<Value>, Option<String>)> {
    let mut files = Vec::new();
    for file in fs::read_dir(directory)? {
        let file = file?;
        let name = file.file_name().to_string_lossy().into_owned();
        if name
            .strip_prefix("chatd.")
            .and_then(|s| s.strip_suffix(".jsonl"))
            .is_some_and(|date| {
                date.len() == 10 && date.bytes().all(|c| c.is_ascii_digit() || c == b'-')
            })
            && file.file_type()?.is_file()
        {
            files.push(name);
        }
    }
    files.sort_unstable_by(|a, b| b.cmp(a));
    let cursor = q
        .cursor
        .as_deref()
        .and_then(|s| s.split_once(':'))
        .and_then(|(file, offset)| Some((file, offset.parse::<u64>().ok()?)));
    let keyword = q.query.as_deref().unwrap_or("").to_lowercase();
    let mut items = Vec::new();
    let mut budget = 512 * 1024;
    for name in files {
        if cursor.is_some_and(|(file, _)| name.as_str() > file) {
            continue;
        }
        let mut file = match fs::File::open(directory.join(&name)) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err),
        };
        let len = file.metadata()?.len();
        let end = cursor
            .filter(|(file, _)| *file == name)
            .map_or(len, |(_, at)| at.min(len));
        if end == 0 {
            continue;
        }
        if budget == 0 {
            return Ok((items, Some(format!("{name}:{end}"))));
        }
        let start = end.saturating_sub(budget);
        budget -= end - start;
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        file.take(end - start).read_to_end(&mut bytes)?;
        let boundary = if start == 0 {
            0
        } else {
            bytes
                .iter()
                .position(|b| *b == b'\n')
                .map_or(bytes.len(), |index| index + 1)
        };
        let mut offset = start + bytes.len() as u64;
        let mut lines = bytes[boundary..].rsplit(|byte| *byte == b'\n');
        if let Some(partial) = lines.next() {
            offset -= partial.len() as u64;
        }
        for line in lines {
            offset -= line.len() as u64 + 1;
            if let Some(item) = log_entry(line, q, &keyword) {
                items.push(item);
                if items.len() == 50 {
                    return Ok((items, Some(format!("{name}:{offset}"))));
                }
            }
        }
        if start > 0 {
            let next = if boundary < bytes.len() {
                start + boundary as u64
            } else {
                start
            };
            return Ok((items, Some(format!("{name}:{next}"))));
        }
    }
    Ok((items, None))
}

fn log_entry(line: &[u8], q: &LogFilter, keyword: &str) -> Option<Value> {
    let row: Value = serde_json::from_slice(line).ok()?;
    let at = row["timestamp"].as_str()?;
    let level = row["level"].as_str()?;
    let module = row["target"].as_str().unwrap_or("");
    let fields = &row["fields"];
    let event = fields["event"].as_str().unwrap_or(module);
    if q.level.as_deref().is_some_and(|v| v != level)
        || q.module.as_deref().is_some_and(|v| !module.contains(v))
        || q.since.as_deref().is_some_and(|v| at < v)
        || q.until.as_deref().is_some_and(|v| at >= v)
        || (!keyword.is_empty()
            && !format!("{event} {module} {level}")
                .to_lowercase()
                .contains(keyword))
    {
        return None;
    }
    // Raw messages, config snapshots and provider errors can contain secrets.
    let links: serde_json::Map<String, Value> = ["event_seq", "turn_id", "action_id"]
        .into_iter()
        .filter_map(|key| fields[key].as_i64().map(|value| (key.into(), json!(value))))
        .collect();
    Some(json!({"time":at,"level":level,"module":module,"event":event,"links":links}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logs_page_backwards_without_leaking_raw_fields() {
        let temp = tempfile::tempdir().unwrap();
        let mut log = String::new();
        for id in 1..=55 {
            log.push_str(&format!(
                "{}\n",
                json!({
                    "timestamp":"2026-12-04T12:00:00Z","level":"WARN","target":"chatd::worker",
                    "fields":{"event":"turn.failed","action_id":id,"reason":"private-key"}
                })
            ));
        }
        log.push_str("{\"partial\":true}");
        fs::write(temp.path().join("chatd.2026-12-04.jsonl"), log).unwrap();
        let mut filter: LogFilter =
            serde_json::from_value(json!({"level":"WARN","query":"turn.failed"})).unwrap();
        let (first, next) = read_logs(temp.path(), &filter).unwrap();
        assert_eq!(first.len(), 50);
        assert_eq!(first[0]["links"]["action_id"], 55);
        assert!(!first[0].to_string().contains("private-key"));
        filter.cursor = next;
        let (last, next) = read_logs(temp.path(), &filter).unwrap();
        assert_eq!(last.len(), 5);
        assert_eq!(last[0]["links"]["action_id"], 5);
        assert!(next.is_none());
    }
}
