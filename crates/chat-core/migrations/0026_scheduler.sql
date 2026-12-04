-- Keep the small scheduling fields indexed for unread events only. The event
-- payload stays authoritative and is projected only after choosing a batch.
CREATE TABLE pending_inputs (
    seq INTEGER PRIMARY KEY REFERENCES pending_events(seq) ON DELETE CASCADE,
    client_id TEXT NOT NULL, account TEXT NOT NULL, room TEXT NOT NULL,
    actor TEXT, kind TEXT, conversation_kind TEXT, hint TEXT, delivery TEXT
);
CREATE VIEW event_scheduling_fields AS
    SELECT seq, client_id, account, payload ->> '$.conversation' AS room,
        payload ->> '$.actor' AS actor, payload ->> '$.kind' AS kind,
        payload ->> '$.conversation_kind' AS conversation_kind,
        COALESCE(payload ->> '$.hint','background') AS hint, payload ->> '$.delivery' AS delivery
    FROM events;
INSERT INTO pending_inputs
    SELECT e.* FROM pending_events p CROSS JOIN event_scheduling_fields e WHERE e.seq=p.seq;
CREATE TRIGGER index_pending_input AFTER INSERT ON pending_events BEGIN
    INSERT INTO pending_inputs SELECT * FROM event_scheduling_fields WHERE seq=NEW.seq;
END;
CREATE INDEX pending_input_room ON pending_inputs(client_id,account,room,seq);
CREATE INDEX pending_urgent_room ON pending_inputs(client_id,account,room)
    WHERE hint IN ('interactive','wake') OR (kind IN ('message','interaction') AND conversation_kind='direct');

ALTER TABLE actions ADD COLUMN claimed_ms INTEGER;
CREATE INDEX in_flight_claims ON actions(claimed_ms) WHERE status='in_flight';
-- Keep the receipt and its tool-call status atomic, including bulk cancellations.
CREATE TRIGGER sync_action_status AFTER UPDATE OF status ON actions
WHEN OLD.status <> NEW.status AND NEW.status <> 'in_flight' BEGIN
    UPDATE tool_calls SET status=NEW.status
    WHERE event_seq=NEW.event_seq AND step_no=NEW.step_no AND ordinal=NEW.ordinal;
END;
