-- Keep the existing processing order (turn_events.rowid), including delayed
-- batches, without repeating three variable-length strings on every entry.
CREATE TABLE history_rooms (
    id INTEGER PRIMARY KEY,
    client_id TEXT NOT NULL, account TEXT NOT NULL, room TEXT NOT NULL,
    UNIQUE(client_id,account,room)
);
ALTER TABLE turn_events ADD COLUMN history_room INTEGER REFERENCES history_rooms(id);
INSERT INTO history_rooms(client_id,account,room)
SELECT DISTINCT e.client_id,e.account,json_extract(e.payload,'$.conversation')
FROM events e JOIN turn_events t ON t.event_seq=e.seq
WHERE json_type(e.payload,'$.conversation')='text';

UPDATE turn_events SET history_room=(
    SELECT r.id FROM events e JOIN history_rooms r
        ON r.client_id=e.client_id AND r.account=e.account AND r.room=json_extract(e.payload,'$.conversation')
    WHERE e.seq=turn_events.event_seq
);
CREATE INDEX history_room_position ON turn_events(history_room);
CREATE TRIGGER history_room_insert AFTER INSERT ON turn_events BEGIN
    INSERT INTO history_rooms(client_id,account,room)
    SELECT client_id,account,json_extract(payload,'$.conversation') FROM events
        WHERE seq=NEW.event_seq AND json_type(payload,'$.conversation')='text'
    ON CONFLICT DO NOTHING;
    UPDATE turn_events SET history_room=(
        SELECT r.id FROM events e JOIN history_rooms r
            ON r.client_id=e.client_id AND r.account=e.account AND r.room=json_extract(e.payload,'$.conversation')
        WHERE e.seq=NEW.event_seq
    ) WHERE rowid=NEW.rowid;
END;

-- Idle workers only need the small subset that still has work.
DROP INDEX memory_jobs_waiting;
CREATE INDEX memory_jobs_waiting ON memory_jobs(processed_seq,job_id) WHERE through_seq>processed_seq;
CREATE INDEX memory_jobs_semantic ON memory_jobs(semantic_seq,job_id)
    WHERE processed_seq>semantic_seq AND attempts<3 AND through_seq=processed_seq;
CREATE INDEX expiring_thoughts ON contact_thoughts(expires_ms) WHERE consumed=0;
