-- Automatic continuations and explicitly identity-filtered searches rely on
-- a binding, even when the underlying message itself remains visible.
CREATE TABLE turn_linked_identities (
    turn_id INTEGER NOT NULL REFERENCES turns(event_seq),
    client_id TEXT NOT NULL,
    account TEXT NOT NULL,
    conversation TEXT NOT NULL,
    actor TEXT NOT NULL,
    PRIMARY KEY(turn_id,client_id,account,conversation,actor)
) WITHOUT ROWID;

CREATE VIEW invalid_turn_context AS
SELECT turn_id FROM invalid_turn_memory
UNION ALL SELECT turn_id FROM invalid_turn_episodes
UNION ALL SELECT turn_id FROM invalid_turn_guidance
UNION ALL SELECT turn_id FROM invalid_turn_observations
UNION ALL SELECT turn_id FROM invalid_turn_global_memory
UNION ALL SELECT turn_id FROM invalid_turn_admin_memory
UNION ALL
SELECT d.turn_id FROM turn_linked_identities d
WHERE NOT EXISTS (
    SELECT 1 FROM events e
    JOIN memory_identities origin ON (origin.client_id,origin.account,origin.conversation,origin.actor)
        =(e.client_id,e.account,e.payload ->> '$.conversation',e.payload ->> '$.actor')
    JOIN memory_identities peer USING(person_id)
    WHERE e.seq=d.turn_id AND e.payload ->> '$.conversation_kind'='direct'
      AND (peer.client_id,peer.account,peer.conversation,peer.actor)
        =(d.client_id,d.account,d.conversation,d.actor)
);
PRAGMA user_version=45;
