#[cfg(test)]
mod tests;

use super::SemanticEvidence;
use serde::Serialize;
use sqlx::SqliteConnection;

#[derive(Debug, Serialize)]
pub(super) struct PrivateInteraction {
    speaker_days: i64,
    replied_turns: i64,
    mutual_days: i64,
    examples: Vec<Exchange>,
}

#[derive(Debug, Serialize)]
struct Exchange {
    source_seq: i64,
    speaker: String,
    assistant: String,
}

impl PrivateInteraction {
    pub(super) async fn load(
        conn: &mut SqliteConnection,
        actor: &str,
        through_seq: i64,
        evidence: &[SemanticEvidence],
    ) -> Result<Self, sqlx::Error> {
        // The cumulative counts include earlier consolidation windows. The database
        // view is also used to validate both foreground and idle nominations.
        let speaker_days = sqlx::query_scalar(
            "SELECT count(DISTINCT m.utc_day) FROM events boundary JOIN direct_contact_messages m
             ON m.client_id=boundary.client_id AND m.account=boundary.account
               AND m.conversation=json_extract(boundary.payload,'$.conversation')
             WHERE boundary.seq=? AND m.actor=? AND m.seq<=boundary.seq",
        )
        .bind(through_seq)
        .bind(actor)
        .fetch_one(&mut *conn)
        .await?;
        let (replied_turns, mutual_days) = sqlx::query_as(
            "SELECT count(*),count(DISTINCT r.utc_day) FROM events boundary JOIN direct_reply_turns r
             ON r.client_id=boundary.client_id AND r.account=boundary.account
               AND r.conversation=json_extract(boundary.payload,'$.conversation')
             WHERE boundary.seq=? AND r.actor=? AND r.seq<=boundary.seq",
        )
        .bind(through_seq)
        .bind(actor)
        .fetch_one(&mut *conn)
        .await?;

        // Only pair replies with excerpts already cleared for this request. A
        // multi-message turn whose other inputs were omitted is ambiguous.
        let sources: Vec<_> = evidence.iter().map(|e| e.seq).collect();
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT r.seq,substr(a.payload ->> '$.text',1,160)
             FROM direct_reply_turns r JOIN actions a USING(action_id)
             WHERE r.seq IN (SELECT value FROM json_each(?1))
               AND NOT EXISTS (SELECT 1 FROM turn_events t WHERE t.turn_id=r.seq
                   AND t.event_seq NOT IN (SELECT value FROM json_each(?1)))
               AND length(trim(a.payload ->> '$.text'))>0
             ORDER BY r.seq DESC LIMIT 2",
        )
        .bind(serde_json::json!(sources).to_string())
        .fetch_all(conn)
        .await?;
        let examples = rows
            .into_iter()
            .rev()
            .filter_map(|(seq, assistant)| {
                let excerpt = evidence.iter().find(|item| item.seq == seq)?;
                Some(Exchange {
                    source_seq: seq,
                    speaker: excerpt.text.chars().take(160).collect(),
                    assistant,
                })
            })
            .collect();
        Ok(Self {
            speaker_days,
            replied_turns,
            mutual_days,
            examples,
        })
    }
}
