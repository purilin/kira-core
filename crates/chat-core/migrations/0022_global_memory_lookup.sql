CREATE VIEW searchable_memory_events AS
SELECT e.* FROM events e
WHERE NOT EXISTS (SELECT 1 FROM invalidated_image_sources invalid WHERE invalid.seq=e.seq)
  AND NOT EXISTS (
      SELECT 1 FROM memory_suppressions s WHERE s.client_id=e.client_id AND s.account=e.account
        AND s.conversation=e.payload ->> '$.conversation' AND s.actor=e.payload ->> '$.actor'
        AND s.through_seq>=e.seq
  );

CREATE TABLE turn_global_memory_sources (
    turn_id INTEGER NOT NULL REFERENCES turns(event_seq),
    kind TEXT NOT NULL CHECK(kind IN ('event','episode','fact')),
    source_id INTEGER NOT NULL,
    PRIMARY KEY(turn_id,kind,source_id)
);
CREATE VIEW invalid_turn_global_memory AS
SELECT d.turn_id FROM turn_global_memory_sources d
WHERE (d.kind='event' AND NOT EXISTS (SELECT 1 FROM searchable_memory_events e WHERE e.seq=d.source_id))
   OR (d.kind='episode' AND NOT EXISTS (SELECT 1 FROM live_memory_episodes e WHERE e.id=d.source_id))
   OR (d.kind='fact' AND NOT EXISTS (
       SELECT 1 FROM memory_facts f JOIN searchable_memory_events e ON e.seq=f.source_seq
       WHERE f.fact_id=d.source_id AND f.value<>'' AND f.ended_ms IS NULL
         AND (f.valid_until_ms IS NULL OR f.valid_until_ms>CAST(unixepoch('subsec')*1000 AS INTEGER))
   ));
