-- Use Core receipt days (UTC), including for historical rows. A message edit does
-- not create a second day of interaction on the basis of the same message.
CREATE VIEW direct_contact_messages AS
SELECT e.seq, e.client_id, e.account, json_extract(e.payload,'$.conversation') AS conversation,
       e.payload ->> '$.actor' AS actor, date(e.received_ms / 1000,'unixepoch') AS utc_day
FROM events e
WHERE e.received_ms > 0 AND e.payload ->> '$.kind' = 'message'
  AND e.payload ->> '$.conversation_kind' = 'direct'
  AND NOT EXISTS (SELECT 1 FROM invalidated_image_sources i WHERE i.seq=e.seq)
  AND NOT EXISTS (SELECT 1 FROM memory_suppressions s
      WHERE s.client_id=e.client_id AND s.account=e.account
        AND s.conversation=json_extract(e.payload,'$.conversation') AND s.actor=e.payload ->> '$.actor'
        AND s.through_seq>=e.seq);

-- One row per ordinary reply turn. Anchor its day and speaker to the inbound
-- trigger, even when a batch or a series of replies spans midnight.
CREATE VIEW direct_reply_turns AS
SELECT m.*, a.action_id
FROM direct_contact_messages m
JOIN turn_events trigger ON trigger.turn_id=m.seq AND trigger.event_seq=m.seq
JOIN actions a ON a.action_id=(
    SELECT sent.action_id FROM actions sent
    WHERE sent.event_seq=m.seq AND sent.status='succeeded' AND sent.payload ->> '$.tool' IS NULL
      AND sent.payload ->> '$.client_id'=m.client_id AND sent.payload ->> '$.account'=m.account
      AND sent.payload ->> '$.conversation'=m.conversation
    ORDER BY sent.step_no,sent.ordinal LIMIT 1)
WHERE NOT EXISTS (
    SELECT 1 FROM turn_events t JOIN events e ON e.seq=t.event_seq
    WHERE t.turn_id=m.seq AND (
        e.payload ->> '$.conversation_kind' IS NOT 'direct' OR e.payload ->> '$.actor' IS NOT m.actor
        OR EXISTS (SELECT 1 FROM invalidated_image_sources i WHERE i.seq=e.seq)
        OR EXISTS (SELECT 1 FROM memory_suppressions s WHERE s.client_id=m.client_id
            AND s.account=m.account AND s.conversation=m.conversation AND s.actor=m.actor AND s.through_seq>=e.seq)
    ));

CREATE VIEW contact_nomination_evidence AS
SELECT e.seq, e.client_id, e.account, json_extract(e.payload,'$.conversation') AS conversation,
       e.payload ->> '$.actor' AS actor, EXISTS (
           SELECT r.utc_day FROM direct_reply_turns r
           WHERE r.client_id=e.client_id AND r.account=e.account
             AND r.conversation=json_extract(e.payload,'$.conversation') AND r.actor=e.payload ->> '$.actor'
             AND r.seq<=e.seq
           GROUP BY r.utc_day LIMIT 1 OFFSET 1
       ) AS repeated
FROM events e WHERE e.payload ->> '$.conversation_kind'='direct'
  AND e.payload ->> '$.kind' IN ('message','message.edit')
  AND NOT EXISTS (SELECT 1 FROM invalidated_image_sources i WHERE i.seq=e.seq);

DROP VIEW eligible_contact_relationships;
CREATE VIEW eligible_contact_relationships AS
SELECT rel.person_key,n.client_id,n.account,n.conversation,n.actor,rel.evidence_seq
FROM contact_relationships rel JOIN contact_nomination_evidence n ON n.seq=rel.evidence_seq
WHERE rel.invited OR n.repeated;
