CREATE TABLE self_activity (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    turn_id INTEGER NOT NULL REFERENCES events(seq),
    action_id INTEGER UNIQUE REFERENCES actions(action_id),
    source_seq INTEGER REFERENCES events(seq),
    client_id TEXT NOT NULL,
    account TEXT NOT NULL,
    conversation TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('viewed','sent','published','commented','reacted')),
    at_ms INTEGER NOT NULL
);

CREATE UNIQUE INDEX self_activity_viewed ON self_activity(turn_id) WHERE kind='viewed';
CREATE INDEX self_activity_time ON self_activity(at_ms DESC,id DESC);
CREATE INDEX self_activity_scope ON self_activity(client_id,account,conversation,at_ms DESC,id DESC);
CREATE INDEX self_activity_turn ON self_activity(turn_id);

-- A receipt and its footprint become visible together, including after a retry.
CREATE TRIGGER self_activity_confirmed AFTER UPDATE OF status ON actions
WHEN OLD.status='in_flight' AND NEW.status='succeeded' AND NEW.completed_ms IS NOT NULL
    AND NEW.payload ->> '$.client_id' IS NOT NULL
    AND NEW.payload ->> '$.account' IS NOT NULL
    AND NEW.payload ->> '$.conversation' IS NOT NULL
    AND (NEW.payload ->> '$.tool' IS NULL OR (
        NEW.payload ->> '$.effect'='write'
        AND NEW.payload ->> '$.activity_kind' IN ('published','commented','reacted')
    ))
BEGIN
    INSERT INTO self_activity(turn_id,action_id,source_seq,client_id,account,conversation,kind,at_ms)
    VALUES (NEW.event_seq,NEW.action_id,
        (SELECT e.seq FROM events e
         WHERE e.client_id=NEW.payload ->> '$.client_id' AND e.account=NEW.payload ->> '$.account'
           AND e.external_id=CAST(NEW.payload ->> '$.reply_to' AS TEXT)
           AND e.payload ->> '$.conversation'=NEW.payload ->> '$.conversation'),
        NEW.payload ->> '$.client_id',NEW.payload ->> '$.account',NEW.payload ->> '$.conversation',
        coalesce(NEW.payload ->> '$.activity_kind','sent'),NEW.completed_ms);
END;

CREATE VIEW visible_self_activity AS
SELECT a.* FROM self_activity a
WHERE NOT EXISTS (
    SELECT 1 FROM blocked_conversations b
    WHERE (b.client_id,b.account,b.conversation)=(a.client_id,a.account,a.conversation)
)
AND (a.source_seq IS NULL OR EXISTS (
    SELECT 1 FROM searchable_memory_events e WHERE e.seq=a.source_seq
))
AND (a.kind<>'viewed' OR (
    EXISTS (SELECT 1 FROM turn_events t JOIN events e ON e.seq=t.event_seq
        WHERE t.turn_id=a.turn_id AND e.payload ->> '$.kind' IN ('message','message.edit','interaction'))
    AND NOT EXISTS (
        SELECT 1 FROM turn_events t JOIN events e ON e.seq=t.event_seq
        WHERE t.turn_id=a.turn_id AND e.payload ->> '$.kind' IN ('message','message.edit','interaction')
          AND NOT EXISTS (SELECT 1 FROM searchable_memory_events s WHERE s.seq=e.seq)
    )
));

CREATE TABLE turn_self_activity_sources (
    turn_id INTEGER NOT NULL REFERENCES turns(event_seq),
    activity_id INTEGER NOT NULL REFERENCES self_activity(id) ON DELETE CASCADE,
    PRIMARY KEY(turn_id,activity_id)
);
CREATE INDEX turn_self_activity_by_source ON turn_self_activity_sources(activity_id);

DROP VIEW invalid_turn_global_memory;
CREATE VIEW invalid_turn_global_memory AS
SELECT d.turn_id FROM turn_global_memory_sources d
WHERE (d.kind='event' AND NOT EXISTS (SELECT 1 FROM searchable_memory_events e WHERE e.seq=d.source_id))
   OR (d.kind='episode' AND NOT EXISTS (SELECT 1 FROM live_memory_episodes e WHERE e.id=d.source_id))
   OR (d.kind='fact' AND NOT EXISTS (
       SELECT 1 FROM memory_facts f JOIN searchable_memory_events e ON e.seq=f.source_seq
       WHERE f.fact_id=d.source_id AND f.value<>'' AND f.ended_ms IS NULL
         AND (f.valid_until_ms IS NULL OR f.valid_until_ms>CAST(unixepoch('subsec')*1000 AS INTEGER))
   ))
UNION ALL
SELECT d.turn_id FROM turn_self_activity_sources d
WHERE NOT EXISTS (SELECT 1 FROM visible_self_activity a WHERE a.id=d.activity_id);
