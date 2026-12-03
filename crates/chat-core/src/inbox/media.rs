use super::{Inbox, PendingEvent};
use crate::{
    catalog::Scope,
    media::{AttachmentSource, ImageSource, parse_attachment_id},
};

impl Inbox {
    pub(crate) async fn referenced_media(
        &self,
        scope: &Scope,
        target: &str,
        before: i64,
    ) -> Result<Option<PendingEvent>, sqlx::Error> {
        let row: Option<(i64, String, i64)> = sqlx::query_as(
            "SELECT seq, payload, received_ms FROM events
             WHERE client_id = ? AND account = ? AND external_id = ? AND seq < ?
               AND json_extract(payload, '$.conversation') = ?
               AND EXISTS (SELECT 1 FROM json_each(payload, '$.content.parts') part
                           WHERE part.key < 32 AND CASE WHEN part.type = 'object' THEN
                               part.value ->> 'type' = 'image' OR
                               (part.value ->> 'type' NOT IN ('text','mention')
                                AND json_type(part.value, '$.media_ref') = 'text') END)",
        )
        .bind(&scope.client_id)
        .bind(&scope.account)
        .bind(target)
        .bind(before)
        .bind(&scope.conversation)
        .fetch_optional(&self.0)
        .await?;
        row.map(|(seq, payload, received)| {
            Self::decode_pending(seq, scope.client_id.clone(), &payload, received)
        })
        .transpose()
    }

    pub(crate) async fn image_source_invalidated(&self, seq: i64) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM invalidated_image_sources WHERE seq = ?)")
            .bind(seq)
            .fetch_one(&self.0)
            .await
    }

    pub(crate) async fn invalidated_image_sources(
        &self,
        mut sources: impl Iterator<Item = i64> + Send,
    ) -> Result<Vec<i64>, sqlx::Error> {
        let Some(first) = sources.next() else {
            return Ok(Vec::new());
        };
        let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
            "SELECT DISTINCT seq FROM invalidated_image_sources WHERE seq IN (",
        );
        let mut arguments = query.separated(", ");
        arguments.push_bind(first);
        for seq in sources {
            arguments.push_bind(seq);
        }
        arguments.push_unseparated(")");
        query.build_query_scalar().fetch_all(&self.0).await
    }

    pub(crate) async fn turn_image_sources(
        &self,
        turn_id: i64,
    ) -> Result<Vec<ImageSource>, sqlx::Error> {
        let rows: Vec<(i64, i64, bool)> = sqlx::query_as(
            "SELECT source_seq AS seq, part_index, used FROM turn_image_sources WHERE turn_id = ?",
        )
        .bind(turn_id)
        .fetch_all(&self.0)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(seq, part_index, used)| ImageSource {
                seq,
                part_index,
                used,
            })
            .collect())
    }

    pub(crate) async fn turn_images_invalidated(&self, turn_id: i64) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM turn_image_sources source
                JOIN invalidated_image_sources invalid ON invalid.seq = source.source_seq
                WHERE source.turn_id = ? AND source.used
            )",
        )
        .bind(turn_id)
        .fetch_one(&self.0)
        .await
    }
}

impl Inbox {
    /// Resolve a bounded part in this conversation, rechecking edits and withdrawals at lookup time.
    pub async fn attachment_source(
        &self,
        scope: &Scope,
        id: &str,
        through: i64,
    ) -> Result<Option<AttachmentSource>, sqlx::Error> {
        let Some((seq, index)) = parse_attachment_id(id) else {
            return Ok(None);
        };
        Ok(self
            .media_source(scope, seq, through)
            .await?
            .and_then(|event| AttachmentSource::from_event(scope, &event, index as usize, id)))
    }

    /// The action's originating turn fixes both the conversation and the latest visible event.
    pub async fn action_attachment_source(
        &self,
        origin: &Scope,
        id: &str,
        action_id: i64,
    ) -> Result<Option<AttachmentSource>, sqlx::Error> {
        let through: Option<i64> = sqlx::query_scalar(
            "SELECT max(te.event_seq) FROM actions a
             JOIN events e ON e.seq = a.event_seq
             JOIN turn_events te ON te.turn_id = a.event_seq
             WHERE a.action_id = ? AND e.client_id = ? AND e.account = ?
               AND e.payload ->> '$.conversation' = ?",
        )
        .bind(action_id)
        .bind(&origin.client_id)
        .bind(&origin.account)
        .bind(&origin.conversation)
        .fetch_one(&self.0)
        .await?;
        match through {
            Some(seq) => self.attachment_source(origin, id, seq).await,
            None => Ok(None),
        }
    }

    pub(crate) async fn media_source(
        &self,
        scope: &Scope,
        seq: i64,
        through: i64,
    ) -> Result<Option<PendingEvent>, sqlx::Error> {
        let payload: Option<(String, i64)> = sqlx::query_as(
            "SELECT payload, received_ms FROM events WHERE seq = ?1 AND seq <= ?2
              AND client_id = ?3 AND account = ?4 AND payload ->> '$.conversation' = ?5
              AND NOT EXISTS (SELECT 1 FROM invalidated_image_sources WHERE seq = ?1)",
        )
        .bind(seq)
        .bind(through)
        .bind(&scope.client_id)
        .bind(&scope.account)
        .bind(&scope.conversation)
        .fetch_optional(&self.0)
        .await?;
        payload
            .map(|(payload, received)| {
                Self::decode_pending(seq, scope.client_id.clone(), &payload, received)
            })
            .transpose()
    }
}
