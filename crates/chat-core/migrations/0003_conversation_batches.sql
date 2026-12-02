ALTER TABLE events ADD COLUMN received_ms INTEGER NOT NULL DEFAULT 0;
CREATE INDEX events_scope ON events(client_id, account, json_extract(payload, '$.conversation'), seq);
CREATE TABLE turn_events (
    turn_id INTEGER NOT NULL REFERENCES turns(event_seq),
    event_seq INTEGER NOT NULL UNIQUE REFERENCES events(seq)
);
CREATE INDEX turn_events_turn ON turn_events(turn_id);
INSERT INTO turn_events SELECT event_seq, event_seq FROM turns ORDER BY event_seq;
ALTER TABLE watches ADD COLUMN event_kind TEXT;
