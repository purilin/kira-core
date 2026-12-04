CREATE TABLE dialogue_guidance (
    id INTEGER PRIMARY KEY,
    client_id TEXT NOT NULL,
    account TEXT NOT NULL,
    conversation TEXT NOT NULL,
    actor TEXT NOT NULL,
    revision INTEGER NOT NULL,
    body TEXT,
    updated_ms INTEGER NOT NULL,
    UNIQUE(client_id,account,conversation,actor,revision)
);

CREATE TABLE turn_dialogue_guidance (
    turn_id INTEGER NOT NULL REFERENCES turns(event_seq),
    guidance_id INTEGER NOT NULL REFERENCES dialogue_guidance(id),
    PRIMARY KEY(turn_id,guidance_id)
);

CREATE VIEW invalid_turn_guidance AS
SELECT d.turn_id FROM turn_dialogue_guidance d JOIN dialogue_guidance g ON g.id=d.guidance_id
WHERE EXISTS (
    SELECT 1 FROM dialogue_guidance newer WHERE newer.client_id=g.client_id AND newer.account=g.account
      AND newer.conversation=g.conversation AND newer.actor=g.actor AND newer.revision>g.revision
) OR NOT EXISTS (
    SELECT 1 FROM events observed WHERE observed.seq=(
        SELECT e.seq FROM events e WHERE e.client_id=g.client_id AND e.account=g.account
          AND e.payload ->> '$.conversation'=g.conversation
          AND e.payload ->> '$.conversation_kind' IS NOT NULL
          AND e.payload ->> '$.kind' != 'host.contact'
        ORDER BY e.seq DESC LIMIT 1
    ) AND observed.payload ->> '$.conversation_kind'='direct'
      AND observed.payload ->> '$.actor'=g.actor
);

CREATE INDEX events_shared_recent ON events(received_ms DESC,seq DESC)
WHERE payload ->> '$.share_memory'=1;

CREATE VIEW shareable_recent_observations AS
SELECT e.* FROM events e
WHERE e.payload ->> '$.share_memory'=1 AND e.payload ->> '$.kind' IN ('message','message.edit','interaction')
  AND EXISTS (SELECT 1 FROM turn_events seen WHERE seen.event_seq=e.seq)
  AND NOT EXISTS (SELECT 1 FROM invalidated_image_sources invalid WHERE invalid.seq=e.seq)
  AND NOT EXISTS (
      SELECT 1 FROM memory_suppressions s WHERE s.client_id=e.client_id AND s.account=e.account
        AND s.conversation=e.payload ->> '$.conversation' AND s.actor=e.payload ->> '$.actor'
        AND s.through_seq>=e.seq
  );

CREATE TABLE turn_recent_observations (
    turn_id INTEGER NOT NULL REFERENCES turns(event_seq),
    source_seq INTEGER NOT NULL REFERENCES events(seq),
    PRIMARY KEY(turn_id,source_seq)
);

CREATE VIEW invalid_turn_observations AS
SELECT d.turn_id FROM turn_recent_observations d
WHERE NOT EXISTS (
    SELECT 1 FROM shareable_recent_observations e WHERE e.seq=d.source_seq
      AND e.received_ms>CAST(unixepoch('subsec')*1000 AS INTEGER)-7200000
);

-- Private contact claims use a host event, so verify the live conversation actor.
DROP VIEW invalid_turn_memory;

CREATE VIEW invalid_turn_memory AS
SELECT d.turn_id FROM turn_memory_facts d
JOIN memory_facts f ON f.fact_id=d.fact_id
JOIN events target ON target.seq=d.turn_id
WHERE f.value=''
   OR EXISTS (
      SELECT 1 FROM events observed WHERE observed.client_id=target.client_id AND observed.account=target.account
        AND json_extract(observed.payload,'$.conversation')=json_extract(target.payload,'$.conversation')
        AND observed.seq>target.seq AND observed.payload ->> '$.conversation_kind'='group'
   )
   OR (f.ended_ms IS NOT NULL AND NOT EXISTS (
      SELECT 1 FROM memory_facts correction WHERE correction.supersedes=f.fact_id
        AND correction.ended_ms IS NULL AND correction.value<>''
        AND NOT EXISTS (SELECT 1 FROM invalidated_image_sources invalid WHERE invalid.seq=correction.source_seq)
        AND (correction.source_seq=d.turn_id OR (f.topic_key GLOB 'dialogue.*' AND EXISTS (
           SELECT 1 FROM turn_events seen WHERE seen.turn_id=d.turn_id AND seen.event_seq=correction.source_seq
        )))
   ))
   OR f.valid_until_ms<=CAST(unixepoch('subsec')*1000 AS INTEGER)
   OR EXISTS (SELECT 1 FROM invalidated_image_sources invalid WHERE invalid.seq=f.source_seq)
   OR NOT (
       (f.client_id=target.client_id AND f.account=target.account AND f.conversation=target.payload ->> '$.conversation'
         AND (f.actor=target.payload ->> '$.actor' OR (
             target.payload ->> '$.kind'='host.contact' AND f.audience='conversation'
             AND f.actor=(SELECT CASE WHEN last.payload ->> '$.conversation_kind'='direct'
                 THEN last.payload ->> '$.actor' END
                 FROM events last WHERE last.client_id=f.client_id AND last.account=f.account
                 AND last.payload ->> '$.conversation'=f.conversation
                 AND last.payload ->> '$.kind' IN ('message','message.edit')
                 ORDER BY last.seq DESC LIMIT 1)
         )))
       OR (f.audience='linked_private' AND EXISTS (
         SELECT 1 FROM memory_identities origin JOIN memory_identities current USING(person_id)
         WHERE origin.client_id=f.client_id AND origin.account=f.account
           AND origin.conversation=f.conversation AND origin.actor=f.actor
           AND current.client_id=target.client_id AND current.account=target.account
           AND current.conversation=target.payload ->> '$.conversation' AND current.actor=target.payload ->> '$.actor'
       ))
   )
UNION ALL
SELECT d.turn_id FROM turn_memory_summaries d
LEFT JOIN memory_summaries s ON s.job_id=d.job_id AND s.through_seq=d.through_seq
JOIN memory_jobs j ON j.job_id=d.job_id
JOIN events target ON target.seq=d.turn_id
WHERE EXISTS (
       SELECT 1 FROM events observed WHERE observed.client_id=target.client_id AND observed.account=target.account
         AND json_extract(observed.payload,'$.conversation')=json_extract(target.payload,'$.conversation')
         AND observed.seq>target.seq AND observed.payload ->> '$.conversation_kind'='group'
   ) OR s.job_id IS NULL
   OR EXISTS (SELECT 1 FROM json_each(s.source_seqs) ids JOIN invalidated_image_sources invalid ON invalid.seq=ids.value)
   OR EXISTS (SELECT 1 FROM memory_suppressions suppressed WHERE
       suppressed.client_id=j.client_id AND suppressed.account=j.account
       AND suppressed.conversation=j.conversation AND suppressed.actor=s.actor
       AND EXISTS (SELECT 1 FROM json_each(s.source_seqs) ids WHERE ids.value<=suppressed.through_seq));
