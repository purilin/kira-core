CREATE TABLE turn_attempts (
    turn_id INTEGER NOT NULL REFERENCES events(seq),
    attempt INTEGER NOT NULL,
    step_no INTEGER NOT NULL,
    ended_ms INTEGER NOT NULL,
    result TEXT NOT NULL,
    PRIMARY KEY(turn_id,attempt)
);

ALTER TABLE turn_events ADD COLUMN model_seen INTEGER NOT NULL DEFAULT 1 CHECK(model_seen IN (0,1));
UPDATE turn_events SET model_seen=0 WHERE turn_id IN (
    SELECT event_seq FROM turns WHERE outcome IN ('provider_failed','incomplete','superseded')
);

DROP VIEW shareable_recent_observations;
CREATE VIEW shareable_recent_observations AS
SELECT e.* FROM events e
WHERE e.payload ->> '$.share_memory'=1 AND e.payload ->> '$.kind' IN ('message','message.edit','interaction')
  AND EXISTS (SELECT 1 FROM turn_events seen WHERE seen.event_seq=e.seq AND seen.model_seen=1)
  AND NOT EXISTS (SELECT 1 FROM invalidated_image_sources invalid WHERE invalid.seq=e.seq)
  AND NOT EXISTS (
      SELECT 1 FROM memory_suppressions s WHERE s.client_id=e.client_id AND s.account=e.account
        AND s.conversation=e.payload ->> '$.conversation' AND s.actor=e.payload ->> '$.actor'
        AND s.through_seq>=e.seq
  );
