ALTER TABLE memory_facts ADD COLUMN operator_revision INTEGER NOT NULL DEFAULT 0;
ALTER TABLE memory_episodes ADD COLUMN operator_revision INTEGER NOT NULL DEFAULT 0;
ALTER TABLE memory_relationship_edges ADD COLUMN operator_revision INTEGER NOT NULL DEFAULT 0;
ALTER TABLE memory_relationship_edges ADD COLUMN retired_by_admin INTEGER NOT NULL DEFAULT 0 CHECK(retired_by_admin IN (0,1));

CREATE TABLE memory_admin_edits (
    id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL CHECK(kind IN ('fact','episode')),
    source_id INTEGER NOT NULL
);
CREATE INDEX memory_admin_edits_source ON memory_admin_edits(kind,source_id,id);

CREATE TABLE turn_memory_admin_snapshot (
    turn_id INTEGER PRIMARY KEY REFERENCES turns(event_seq),
    revision INTEGER NOT NULL
);

CREATE VIEW invalid_turn_admin_memory AS
SELECT s.turn_id FROM turn_memory_admin_snapshot s
WHERE EXISTS (
    SELECT 1 FROM turn_memory_facts d JOIN memory_admin_edits e
      ON e.kind='fact' AND e.source_id=d.fact_id AND e.id>s.revision
    WHERE d.turn_id=s.turn_id
    UNION ALL
    SELECT 1 FROM turn_memory_episodes d JOIN memory_admin_edits e
      ON e.kind='episode' AND e.source_id=d.episode_id AND e.id>s.revision
    WHERE d.turn_id=s.turn_id
    UNION ALL
    SELECT 1 FROM turn_global_memory_sources d JOIN memory_admin_edits e
      ON e.kind=d.kind AND e.source_id=d.source_id AND e.id>s.revision
    WHERE d.turn_id=s.turn_id
);
