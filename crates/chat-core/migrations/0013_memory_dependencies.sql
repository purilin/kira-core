CREATE TABLE turn_memory_facts (
    turn_id INTEGER NOT NULL REFERENCES turns(event_seq),
    fact_id INTEGER NOT NULL REFERENCES memory_facts(fact_id),
    PRIMARY KEY(turn_id, fact_id)
);

CREATE TABLE turn_memory_summaries (
    turn_id INTEGER NOT NULL REFERENCES turns(event_seq),
    job_id INTEGER NOT NULL REFERENCES memory_jobs(job_id),
    through_seq INTEGER NOT NULL REFERENCES events(seq),
    PRIMARY KEY(turn_id, job_id, through_seq)
);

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
      SELECT 1 FROM memory_facts correction WHERE correction.supersedes=f.fact_id AND correction.source_seq=d.turn_id
        AND correction.ended_ms IS NULL
   ))
   OR f.valid_until_ms<=CAST(unixepoch('subsec')*1000 AS INTEGER)
   OR EXISTS (SELECT 1 FROM invalidated_image_sources invalid WHERE invalid.seq=f.source_seq)
   OR NOT (
       (f.client_id=target.client_id AND f.account=target.account AND f.conversation=target.payload ->> '$.conversation'
         AND f.actor=target.payload ->> '$.actor')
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
