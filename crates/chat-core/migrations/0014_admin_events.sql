CREATE TABLE admin_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL,
    object_id INTEGER,
    state TEXT NOT NULL,
    recorded_ms INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);

CREATE TRIGGER admin_event_retention AFTER INSERT ON admin_events
WHEN NEW.id % 64 = 0 BEGIN
    DELETE FROM admin_events WHERE id <= NEW.id - 4096;
END;

CREATE TRIGGER admin_event_received AFTER INSERT ON pending_events BEGIN
    INSERT INTO admin_events(kind, object_id, state) VALUES ('event', NEW.seq, 'waiting');
END;

CREATE TRIGGER admin_event_turn_started AFTER INSERT ON turns BEGIN
    INSERT INTO admin_events(kind, object_id, state) VALUES ('turn', NEW.event_seq, NEW.outcome);
END;

CREATE TRIGGER admin_event_turn_changed AFTER UPDATE OF outcome ON turns
WHEN OLD.outcome <> NEW.outcome BEGIN
    INSERT INTO admin_events(kind, object_id, state) VALUES ('turn', NEW.event_seq, NEW.outcome);
END;

CREATE TRIGGER admin_event_action_queued AFTER INSERT ON actions BEGIN
    INSERT INTO admin_events(kind, object_id, state) VALUES ('action', NEW.action_id, NEW.status);
END;

CREATE TRIGGER admin_event_action_changed AFTER UPDATE OF status ON actions
WHEN OLD.status <> NEW.status BEGIN
    INSERT INTO admin_events(kind, object_id, state) VALUES ('action', NEW.action_id, NEW.status);
END;
