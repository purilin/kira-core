CREATE TABLE contact_preferences (
    person_key TEXT PRIMARY KEY,
    muted INTEGER NOT NULL DEFAULT 0 CHECK (muted IN (0,1)),
    snooze_until_ms INTEGER NOT NULL DEFAULT 0,
    interval_multiplier INTEGER NOT NULL DEFAULT 1 CHECK (interval_multiplier BETWEEN 1 AND 8)
);
CREATE TABLE contact_thoughts (
    source_seq INTEGER PRIMARY KEY REFERENCES events(seq),
    person_key TEXT NOT NULL,
    thought TEXT NOT NULL,
    expires_ms INTEGER NOT NULL,
    consumed INTEGER NOT NULL DEFAULT 0 CHECK (consumed IN (0,1))
);
CREATE INDEX contact_thought_person ON contact_thoughts(person_key, source_seq DESC) WHERE consumed = 0;
CREATE TABLE contact_claims (
    event_seq INTEGER PRIMARY KEY REFERENCES events(seq),
    person_key TEXT NOT NULL,
    inbound_seq INTEGER NOT NULL REFERENCES events(seq),
    thought_seq INTEGER REFERENCES contact_thoughts(source_seq),
    claimed_ms INTEGER NOT NULL
);
CREATE INDEX contact_claim_person ON contact_claims(person_key, claimed_ms DESC);

-- An incoming message, edit or cancellation during generation takes precedence.
-- Outbox checks this view again immediately before changing a pending action to in_flight.
CREATE VIEW blocked_contact_claims AS
SELECT c.event_seq FROM contact_claims c
JOIN events origin ON origin.seq = c.event_seq
LEFT JOIN contact_preferences pref USING(person_key)
LEFT JOIN contact_thoughts thought ON thought.source_seq = c.thought_seq
WHERE c.claimed_ms + 600000 <= CAST(unixepoch('subsec') * 1000 AS INTEGER)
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
