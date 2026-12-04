-- Familiarity in a room is separate from eligibility for proactive private contact.
CREATE TABLE group_familiarity (
    source_seq INTEGER PRIMARY KEY REFERENCES events(seq)
);

CREATE VIEW group_person_messages AS
SELECT e.seq, e.client_id, e.account, e.external_id,
       json_extract(e.payload,'$.conversation') AS conversation,
       e.payload ->> '$.actor' AS actor, date(e.received_ms / 1000,'unixepoch') AS utc_day
FROM events e
WHERE e.payload ->> '$.conversation_kind'='group'
  AND e.payload ->> '$.kind' IN ('message','message.edit')
  AND NOT EXISTS (SELECT 1 FROM invalidated_image_sources i WHERE i.seq=e.seq)
  AND NOT EXISTS (SELECT 1 FROM memory_suppressions s
      WHERE s.client_id=e.client_id AND s.account=e.account
        AND s.conversation=json_extract(e.payload,'$.conversation')
        AND s.actor=e.payload ->> '$.actor' AND s.through_seq>=e.seq);

CREATE VIEW group_reply_days AS
SELECT DISTINCT m.client_id,m.account,m.conversation,m.actor,m.utc_day,m.seq,a.action_id
FROM group_person_messages m
JOIN turn_events t ON t.event_seq=m.seq
JOIN actions a ON a.event_seq=t.turn_id AND a.status='succeeded'
WHERE m.utc_day IS NOT NULL
  AND a.payload ->> '$.tool' IS NULL
  AND a.payload ->> '$.client_id'=m.client_id AND a.payload ->> '$.account'=m.account
  AND a.payload ->> '$.conversation'=m.conversation
  AND (
      a.payload ->> '$.reply_to'=m.external_id
      OR (a.payload ->> '$.reply_to' IS NULL
          AND (SELECT count(DISTINCT p.value ->> '$.actor') FROM json_each(a.payload,'$.parts') p
               WHERE p.value ->> '$.type'='mention')=1
          AND EXISTS (SELECT 1 FROM json_each(a.payload,'$.parts') p
               WHERE p.value ->> '$.type'='mention' AND p.value ->> '$.actor'=m.actor))
  );

CREATE VIEW eligible_group_familiarity AS
SELECT m.* FROM group_familiarity f JOIN group_person_messages m ON m.seq=f.source_seq
WHERE EXISTS (
    SELECT r.utc_day FROM group_reply_days r
    WHERE r.client_id=m.client_id AND r.account=m.account
      AND r.conversation=m.conversation AND r.actor=m.actor AND r.seq<=m.seq
    GROUP BY r.utc_day LIMIT 1 OFFSET 1
);

CREATE VIEW familiar_people AS
SELECT identity.person_id FROM memory_identities identity JOIN eligible_contact_relationships r
  ON (identity.client_id,identity.account,identity.conversation,identity.actor)
    =(r.client_id,r.account,r.conversation,r.actor)
UNION ALL
SELECT identity.person_id FROM memory_identities identity JOIN eligible_group_familiarity r
  ON (identity.client_id,identity.account,identity.conversation,identity.actor)
    =(r.client_id,r.account,r.conversation,r.actor);

DROP VIEW invalid_turn_memory;

CREATE VIEW invalid_turn_memory AS
SELECT d.turn_id FROM turn_memory_facts d
JOIN memory_facts f ON f.fact_id=d.fact_id
JOIN events target ON target.seq=d.turn_id
WHERE (target.payload ->> '$.conversation_kind'='group' AND (
       f.value='' OR f.ended_ms IS NOT NULL OR f.audience<>'conversation'
       OR f.valid_until_ms<=CAST(unixepoch('subsec')*1000 AS INTEGER)
       OR NOT EXISTS (SELECT 1 FROM group_person_messages source WHERE source.seq=f.source_seq)
       OR f.client_id<>target.client_id OR f.account<>target.account
       OR f.conversation<>target.payload ->> '$.conversation'
       OR NOT EXISTS (SELECT 1 FROM turn_events t JOIN events member ON member.seq=t.event_seq
           WHERE t.turn_id=d.turn_id AND member.payload ->> '$.actor'=f.actor)
   )) OR (target.payload ->> '$.conversation_kind' IS NOT 'group' AND (f.value=''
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
   )))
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
