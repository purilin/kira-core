use super::Inbox;
use crate::{
    media::MAX_PARTS_PER_EVENT,
    turn::{Action, ActionStatus},
};
use serde_json::Value;

impl Inbox {
    pub async fn recover_actions(&self) -> Result<(), sqlx::Error> {
        let mut txn = self.0.begin().await?;
        sqlx::query("UPDATE actions SET status = 'unknown' WHERE status = 'in_flight'")
            .execute(&mut *txn)
            .await?;
        Self::sync_action_results(&mut txn).await?;
        txn.commit().await
    }

    pub(crate) async fn claim_action(
        &self,
    ) -> Result<Option<(i64, i64, i64, Action)>, sqlx::Error> {
        let pending: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM actions WHERE status = 'pending')")
                .fetch_one(&self.0)
                .await?;
        if !pending {
            return Ok(None);
        }
        let mut txn = self.0.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query(
            "UPDATE actions AS a SET status = 'superseded'
            WHERE a.status = 'pending'
              AND (json_extract(a.payload, '$.effect') IS NULL OR json_extract(a.payload, '$.effect') = 'write')
              AND (EXISTS (
                SELECT 1 FROM turn_events te JOIN events original ON original.seq = te.event_seq
                JOIN events newer ON newer.client_id = original.client_id AND newer.account = original.account
                  AND json_extract(newer.payload, '$.conversation') = json_extract(original.payload, '$.conversation')
                WHERE te.turn_id = a.event_seq
                  AND newer.seq > (SELECT max(event_seq) FROM turn_events WHERE turn_id = te.turn_id)
                  AND (
                    (json_extract(newer.payload, '$.relates_to') = original.external_id
                      AND json_extract(newer.payload, '$.kind') IN ('message.edit','message.retract','interaction.cancel'))
                    OR (json_extract(newer.payload, '$.actor') = json_extract(original.payload, '$.actor')
                      AND json_extract(newer.payload, '$.kind') = 'message'
                      AND json_extract(newer.payload, '$.hint') IN ('wake','interactive')
                      AND trim(COALESCE((
                        SELECT group_concat(text, ' ' ORDER BY part_index)
                        FROM (
                          SELECT part.key AS part_index,
                            CASE WHEN part.type = 'object' THEN
                              CASE WHEN part.value ->> 'type' = 'text'
                                AND json_type(part.value, '$.text') = 'text'
                                THEN trim(part.value ->> 'text', char(9, 10, 13, 32))
                              END
                            END AS text
                          FROM json_each(newer.payload, '$.content.parts') part
                          WHERE json_type(newer.payload, '$.content.parts') = 'array' AND part.key < ?
                        ) WHERE text <> ''
                      ), json_extract(newer.payload, '$.content.text'))) IN ('算了','不用了','先别发','cancel','never mind'))
                  )
              ) OR EXISTS (
                SELECT 1 FROM turn_image_sources source
                JOIN invalidated_image_sources invalid ON invalid.seq = source.source_seq
                WHERE source.turn_id = a.event_seq AND source.used
              ))",
        ).bind(MAX_PARTS_PER_EVENT as i64).execute(&mut *txn).await?;
        sqlx::query(
            "UPDATE actions AS a SET status = 'skipped_predecessor'
            WHERE a.status = 'pending' AND json_extract(a.payload, '$.tool') IS NULL AND EXISTS (
                SELECT 1 FROM actions p WHERE p.event_seq = a.event_seq AND p.step_no = a.step_no
                    AND p.ordinal < a.ordinal AND json_extract(p.payload, '$.tool') IS NULL
                    AND p.status IN ('rejected', 'unknown', 'skipped_predecessor'))",
        )
        .execute(&mut *txn)
        .await?;
        sqlx::query(
            "UPDATE actions AS a SET status = 'skipped_predecessor'
             WHERE a.status = 'pending' AND json_extract(a.payload, '$.client_id') = 'host:workspace'
               AND json_extract(a.payload, '$.tool') = 'workspace.upload'
               AND (SELECT p.status FROM actions p WHERE p.event_seq = a.event_seq
                   AND (p.step_no, p.ordinal) < (a.step_no, a.ordinal)
                   AND json_extract(p.payload, '$.client_id') = 'host:workspace'
                   AND json_extract(p.payload, '$.tool') = 'workspace.write'
                   AND json_extract(p.payload, '$.arguments.path') = json_extract(a.payload, '$.arguments.path')
                   ORDER BY p.step_no DESC, p.ordinal DESC LIMIT 1)
                   NOT IN ('succeeded', 'pending', 'in_flight')",
        )
        .execute(&mut *txn)
        .await?;
        Self::sync_action_results(&mut txn).await?;
        let row: Option<(i64, i64, i64, String)> = sqlx::query_as(
            "UPDATE actions SET status = 'in_flight' WHERE action_id = (
                SELECT a.action_id FROM actions a
                WHERE a.status = 'pending' AND NOT EXISTS (
                    SELECT 1 FROM actions p WHERE p.event_seq = a.event_seq AND p.step_no = a.step_no
                      AND p.ordinal < a.ordinal AND p.status IN ('pending', 'in_flight'))
                ORDER BY a.action_id LIMIT 1
            ) RETURNING event_seq, step_no, ordinal, json_set(payload, '$.action_id', action_id)")
            .fetch_optional(&mut *txn).await?;
        let parsed = row
            .map(|(turn_id, step, ordinal, payload)| {
                serde_json::from_str(&payload)
                    .map(|action| (turn_id, step, ordinal, action))
                    .map_err(|error| sqlx::Error::Decode(Box::new(error)))
            })
            .transpose()?;
        txn.commit().await?;
        Ok(parsed)
    }

    pub(crate) async fn record_action(
        &self,
        id: i64,
        status: &ActionStatus,
    ) -> Result<(), sqlx::Error> {
        let mut txn = self.0.begin().await?;
        sqlx::query("UPDATE actions SET status = ?, result_data = ? WHERE action_id = ? AND status = 'in_flight'")
            .bind(status.as_str())
            .bind(status.data().map(Value::to_string))
            .bind(id)
            .execute(&mut *txn)
            .await?;
        Self::sync_action_results(&mut txn).await?;
        txn.commit().await
    }

    async fn sync_action_results(
        txn: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE tool_calls AS t SET status = a.status FROM actions a
            WHERE t.event_seq = a.event_seq AND t.step_no = a.step_no AND t.ordinal = a.ordinal
                AND t.status != a.status AND a.status != 'in_flight'",
        )
        .execute(&mut **txn)
        .await?;
        Ok(())
    }
}
