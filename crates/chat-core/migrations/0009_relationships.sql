CREATE TABLE contact_relationships (
    person_key TEXT PRIMARY KEY,
    evidence_seq INTEGER NOT NULL REFERENCES events(seq),
    reason TEXT NOT NULL,
    invited INTEGER NOT NULL CHECK (invited IN (0, 1))
);

CREATE TABLE web_search_usage (
    action_id INTEGER PRIMARY KEY REFERENCES actions(action_id),
    utc_day TEXT NOT NULL
);
CREATE INDEX web_search_usage_day ON web_search_usage(utc_day);

CREATE VIEW eligible_contact_relationships AS
SELECT rel.person_key, e.client_id, e.account, e.payload ->> '$.conversation' AS conversation,
       e.payload ->> '$.actor' AS actor, rel.evidence_seq
FROM contact_relationships rel JOIN events e ON e.seq = rel.evidence_seq
WHERE NOT EXISTS (SELECT 1 FROM invalidated_image_sources i WHERE i.seq = rel.evidence_seq)
  AND json_extract(e.payload, '$.conversation_kind') = 'direct'
  AND (rel.invited OR (
      SELECT count(DISTINCT date(peer.received_ms / 1000, 'unixepoch'))
      FROM events peer
      WHERE peer.client_id = e.client_id AND peer.account = e.account
        AND json_extract(peer.payload, '$.conversation') = json_extract(e.payload, '$.conversation')
        AND peer.payload ->> '$.actor' = e.payload ->> '$.actor'
        AND peer.payload ->> '$.kind' = 'message' AND peer.received_ms > 0
        AND peer.payload ->> '$.conversation_kind' = 'direct'
        AND NOT EXISTS (SELECT 1 FROM invalidated_image_sources i WHERE i.seq = peer.seq)
  ) >= 2);
