-- Start at the sparse familiarity markers. Seek each actor's messages by scope
-- and cutoff before checking delivery, retractions and memory suppressions.
CREATE INDEX group_actor_messages ON events(
    client_id,account,json_extract(payload,'$.conversation'),payload ->> '$.actor',seq
) WHERE payload ->> '$.conversation_kind'='group'
    AND payload ->> '$.kind' IN ('message','message.edit');

DROP VIEW eligible_group_familiarity;
DROP VIEW group_reply_days;

-- turn_events.event_seq is UNIQUE, so (seq, action_id) is already unique.
-- DISTINCT would block SQLite from flattening this view into scoped lookups.
CREATE VIEW group_reply_days AS
SELECT m.client_id,m.account,m.conversation,m.actor,m.utc_day,m.seq,a.action_id
FROM group_person_messages m
JOIN turn_events t ON t.event_seq=m.seq
CROSS JOIN actions a ON a.event_seq=t.turn_id AND a.status='succeeded'
WHERE m.utc_day IS NOT NULL
  AND a.payload ->> '$.tool' IS NULL
  AND a.payload ->> '$.client_id'=m.client_id AND a.payload ->> '$.account'=m.account
  AND a.payload ->> '$.conversation'=m.conversation
  AND (
      a.payload ->> '$.reply_to'=m.external_id
      OR (a.payload ->> '$.reply_to' IS NULL
          AND (SELECT count(DISTINCT p.value ->> '$.actor') FROM json_each(a.payload,'$.parts') p
               WHERE p.value ->> '$.type'='mention')=1
          AND EXISTS (SELECT 1 FROM json_each(a.payload,'$.parts') p
               WHERE p.value ->> '$.type'='mention' AND p.value ->> '$.actor'=m.actor))
  );

CREATE VIEW eligible_group_familiarity AS
SELECT m.* FROM group_familiarity f CROSS JOIN group_person_messages m ON m.seq=f.source_seq
WHERE EXISTS (
    -- Stop at the second distinct day even for a very active speaker.
    SELECT DISTINCT r.utc_day FROM group_reply_days r
    WHERE r.client_id=m.client_id AND r.account=m.account
      AND r.conversation=m.conversation AND r.actor=m.actor AND r.seq<=m.seq
    LIMIT 1 OFFSET 1
);

PRAGMA user_version=38;
