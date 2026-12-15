-- A short pause belongs to the latest event in one room. Advancing the
-- room pointer (including claiming a check) consumes it atomically.
CREATE TABLE chat_waits (
    anchor INTEGER PRIMARY KEY REFERENCES events(seq),
    turn_id INTEGER NOT NULL UNIQUE REFERENCES turns(event_seq),
    inbound_seq INTEGER NOT NULL REFERENCES events(seq),
    person_key TEXT,
    note TEXT NOT NULL,
    checks INTEGER NOT NULL,
    delay_ms INTEGER NOT NULL,
    due_ms INTEGER,
    expires_ms INTEGER NOT NULL
);
CREATE INDEX chat_wait_deadline ON chat_waits(due_ms);
CREATE TRIGGER chat_wait_cancel AFTER UPDATE OF last_seq ON conversation_scopes BEGIN
    DELETE FROM chat_waits WHERE anchor=OLD.last_seq;
END;

-- A multi-message reply starts its clock on the final confirmed receipt.
CREATE TRIGGER chat_wait_receipt AFTER UPDATE OF status ON actions
WHEN NEW.payload ->> '$.tool' IS NULL AND NEW.status IN ('succeeded','failed','rejected','unknown','superseded')
 AND EXISTS (SELECT 1 FROM chat_waits WHERE turn_id=NEW.event_seq)
BEGIN
    DELETE FROM chat_waits WHERE turn_id=NEW.event_seq AND NEW.status!='succeeded';
    UPDATE chat_waits SET due_ms=NEW.completed_ms+delay_ms,expires_ms=NEW.completed_ms+delay_ms+900000
      WHERE turn_id=NEW.event_seq AND NOT EXISTS (
        SELECT 1 FROM actions a WHERE a.event_seq=NEW.event_seq
          AND a.payload ->> '$.tool' IS NULL AND a.status!='succeeded');
END;

ALTER TABLE contact_claims ADD COLUMN check_no INTEGER NOT NULL DEFAULT 0;

-- Even an interaction during a check supersedes an unsent reply.
DROP VIEW blocked_contact_claims;
CREATE VIEW blocked_contact_claims AS
SELECT c.event_seq FROM contact_claims c
JOIN events origin ON origin.seq = c.event_seq
LEFT JOIN contact_preferences pref USING(person_key)
LEFT JOIN contact_thoughts thought ON thought.source_seq = c.thought_seq
WHERE c.claimed_ms + 600000 <= CAST(unixepoch('subsec') * 1000 AS INTEGER)
   OR (c.check_no>0 AND NOT EXISTS (SELECT 1 FROM conversation_scopes s WHERE s.last_seq=c.event_seq))
   OR pref.muted = 1 OR pref.snooze_until_ms > CAST(unixepoch('subsec') * 1000 AS INTEGER)
   OR thought.expires_ms <= CAST(unixepoch('subsec') * 1000 AS INTEGER)
   OR EXISTS (
       SELECT 1 FROM events newer
       WHERE newer.client_id = origin.client_id AND newer.account = origin.account
         AND json_extract(newer.payload,'$.conversation') = json_extract(origin.payload,'$.conversation')
         AND newer.seq > c.event_seq
         AND (newer.payload ->> '$.conversation_kind' != 'direct'
              OR newer.payload ->> '$.kind' IN ('message','message.edit','message.retract','interaction.cancel'))
   );
