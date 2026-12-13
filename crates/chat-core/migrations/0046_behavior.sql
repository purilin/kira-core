-- Keep previous domain tables authoritative for contact and attention.
CREATE TABLE intentions (
 id INTEGER PRIMARY KEY AUTOINCREMENT,
 action_id INTEGER UNIQUE REFERENCES actions(action_id),
 source_seq INTEGER REFERENCES events(seq),
 kind TEXT NOT NULL, title TEXT NOT NULL, url TEXT,
 status TEXT NOT NULL CHECK(status IN ('waiting','running','paused','done','cancelled','failed')),
 due_ms INTEGER NOT NULL, updated_ms INTEGER NOT NULL,
 interval_min INTEGER NOT NULL DEFAULT 0,
 revision INTEGER NOT NULL DEFAULT 0, attempts INTEGER NOT NULL DEFAULT 0,
 evidence TEXT, fingerprint TEXT, result TEXT, reason TEXT NOT NULL DEFAULT 'created',
 notify INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX intention_due ON intentions(status,due_ms);
CREATE INDEX intention_source ON intentions(source_seq);
CREATE INDEX intention_recent ON intentions(updated_ms DESC);
CREATE TABLE behavior_log(
 id INTEGER PRIMARY KEY, intent INTEGER NOT NULL REFERENCES intentions(id) ON DELETE CASCADE,
 at_ms INTEGER NOT NULL, status TEXT NOT NULL, reason TEXT NOT NULL
);
CREATE TRIGGER intention_created AFTER INSERT ON intentions BEGIN
 INSERT INTO behavior_log(intent,at_ms,status,reason) VALUES(NEW.id,NEW.updated_ms,NEW.status,NEW.reason);
END;
CREATE TRIGGER intention_changed AFTER UPDATE OF revision ON intentions BEGIN
 INSERT INTO behavior_log(intent,at_ms,status,reason) VALUES(NEW.id,NEW.updated_ms,NEW.status,NEW.reason);
 DELETE FROM behavior_log WHERE id <= (SELECT max(id)-500 FROM behavior_log);
END;
CREATE VIEW current_intentions AS
 SELECT i.* FROM intentions i
 WHERE i.source_seq IS NULL OR EXISTS(SELECT 1 FROM searchable_memory_events e WHERE e.seq=i.source_seq);
CREATE VIEW social_intents AS
 SELECT 'follow_up' kind,f.id,f.source_seq,f.topic title,f.due_ms,f.expires_ms FROM direct_follow_ups f
 CROSS JOIN searchable_memory_events e ON e.seq=f.source_seq WHERE f.state='open'
 UNION ALL
 SELECT 'contact',t.source_seq,t.source_seq,t.thought,NULL,t.expires_ms FROM contact_thoughts t
 CROSS JOIN searchable_memory_events e ON e.seq=t.source_seq WHERE t.consumed=0;
CREATE INDEX thought_open ON contact_thoughts(expires_ms) WHERE consumed=0;
CREATE TABLE self_preferences(label_id TEXT PRIMARY KEY REFERENCES memory_labels(id) ON DELETE CASCADE, affinity INTEGER NOT NULL CHECK(affinity BETWEEN -1 AND 1));
PRAGMA user_version=46;
CREATE TABLE turn_intent_sources (
 turn_id INTEGER NOT NULL REFERENCES turns(event_seq),
 source_seq INTEGER NOT NULL REFERENCES events(seq),
 PRIMARY KEY(turn_id,source_seq)
) WITHOUT ROWID;
CREATE VIEW invalid_context AS
 SELECT turn_id FROM invalid_turn_context
 UNION ALL SELECT t.turn_id FROM turn_intent_sources t
 WHERE NOT EXISTS(SELECT 1 FROM searchable_memory_events e WHERE e.seq=t.source_seq);
