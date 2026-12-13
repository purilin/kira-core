-- The retention trigger only removes old entries, never the newest row.
-- SQLite can allocate the next cursor from that row without also dirtying
-- sqlite_sequence on every event. Copy the bounded log with its original IDs.
CREATE TEMP TABLE saved_admin_events AS SELECT * FROM admin_events;
DROP TABLE admin_events;
CREATE TABLE admin_events (
    id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL,
    object_id INTEGER,
    state TEXT NOT NULL,
    recorded_ms INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);
INSERT INTO admin_events SELECT * FROM temp.saved_admin_events;
DROP TABLE temp.saved_admin_events;

CREATE TRIGGER admin_event_retention AFTER INSERT ON admin_events
WHEN NEW.id % 64 = 0 BEGIN
    DELETE FROM admin_events WHERE id <= NEW.id - 4096;
END;
