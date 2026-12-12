-- Events are append-only. Keep just the pointer to the latest event per room.
-- Names, blocking state and platform labels are resolved at read time.
CREATE TABLE conversation_scopes (
    client_id TEXT NOT NULL,
    account TEXT NOT NULL,
    conversation TEXT NOT NULL,
    last_seq INTEGER NOT NULL UNIQUE REFERENCES events(seq),
    PRIMARY KEY(client_id, account, conversation)
) WITHOUT ROWID;

-- Inbox::open runs this once in the same write transaction as the trigger.
INSERT INTO conversation_scopes
SELECT client_id,account,json_extract(payload,'$.conversation'),max(seq)
FROM events WHERE json_type(payload,'$.conversation')='text'
GROUP BY client_id,account,json_extract(payload,'$.conversation');

CREATE TRIGGER remember_conversation_scope AFTER INSERT ON events
WHEN json_type(NEW.payload,'$.conversation')='text'
BEGIN
    INSERT INTO conversation_scopes VALUES (
        NEW.client_id,NEW.account,json_extract(NEW.payload,'$.conversation'),NEW.seq
    ) ON CONFLICT(client_id,account,conversation) DO UPDATE SET last_seq=excluded.last_seq
      WHERE excluded.last_seq>conversation_scopes.last_seq;
END;

CREATE INDEX events_received_ms ON events(received_ms);
CREATE INDEX pending_inputs_bg_group ON pending_inputs(seq)
    WHERE conversation_kind='group' AND hint='background' AND kind IN ('message','interaction');
PRAGMA user_version=40;
