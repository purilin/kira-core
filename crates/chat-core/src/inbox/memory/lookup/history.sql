WITH terms AS (SELECT value AS term FROM json_each(?3)),
incoming AS (
   SELECT e.*, CASE WHEN json_type(e.payload,'$.sent_at_ms')='integer'
        AND e.payload ->> '$.sent_at_ms' BETWEEN 1 AND e.received_ms+300000
        THEN e.payload ->> '$.sent_at_ms' END AS sent_at
   FROM searchable_memory_events e
),
hits(kind,source_id,client_id,account,room,speaker,speaker_name,text,at,owner,time_source,record_type,record_id) AS (
   SELECT 'event',e.seq,e.client_id,e.account,json_extract(e.payload,'$.conversation'),
       e.payload ->> '$.actor',e.payload ->> '$.actor_name',
       COALESCE(CASE WHEN json_type(e.payload,'$.content.parts')='array' THEN (SELECT group_concat(CASE WHEN p.type='object' THEN
          CASE WHEN p.value ->> 'type'='text' THEN p.value ->> 'text' END END, ' ')
        FROM json_each(e.payload,'$.content.parts') p WHERE p.key<32) END,
        e.payload ->> '$.content.text',e.payload ->> '$.content.summary',''),
       coalesce(e.sent_at,e.received_ms),e.payload ->> '$.actor',
       CASE WHEN e.sent_at IS NULL THEN 'core_received' ELSE 'platform' END,1,e.seq
   FROM incoming e
   WHERE ?1 /*event_candidates*/ AND e.payload ->> '$.kind' IN ('message','message.edit','interaction')
   UNION ALL
   SELECT 'event',e.seq,e.client_id,e.account,json_extract(e.payload,'$.conversation'),'assistant',NULL,
       a.payload ->> '$.text',coalesce(a.completed_ms,e.received_ms),e.payload ->> '$.actor',
       CASE WHEN a.completed_ms IS NULL THEN 'turn_trigger' ELSE 'receipt' END,2,a.action_id
   FROM actions a CROSS JOIN searchable_memory_events e ON a.event_seq=e.seq
   WHERE ?1 /*reply_candidates*/ AND a.status='succeeded' AND a.payload ->> '$.tool' IS NULL
     AND a.payload ->> '$.client_id'=e.client_id AND a.payload ->> '$.account'=e.account
     AND a.payload ->> '$.conversation'=json_extract(e.payload,'$.conversation')
   UNION ALL
   SELECT 'episode',e.id,j.client_id,j.account,j.conversation,e.actor,NULL,
       e.topic || ' — ' || e.summary,e.created_ms,e.actor,'memory_recorded',3,e.id
   FROM live_memory_episodes e JOIN memory_jobs j USING(job_id) WHERE ?2 AND NOT e.relationship_only
   UNION ALL
   SELECT 'fact',f.fact_id,f.client_id,f.account,f.conversation,f.actor,NULL,
       f.topic || ' — ' || f.value,f.valid_from_ms,f.actor,'memory_recorded',4,f.fact_id
   FROM memory_facts f CROSS JOIN searchable_memory_events e ON e.seq=f.source_seq
   WHERE ?2 AND f.ended_ms IS NULL AND f.value<>''
     AND (f.valid_until_ms IS NULL OR f.valid_until_ms>CAST(unixepoch('subsec')*1000 AS INTEGER))
),
ranked AS (
SELECT h.*,coalesce(c.label,h.client_id) AS platform,
   (SELECT count(*) FROM terms WHERE instr(lower(h.text),terms.term)>0) AS matches
FROM hits h LEFT JOIN clients c ON c.id=h.client_id
WHERE trim(h.text)<>''
  AND (?4 IS NULL OR h.client_id=?4 OR c.label=?4)
  AND (?5 IS NULL OR h.account=?5) AND (?6 IS NULL OR h.room=?6)
AND (?7 IS NULL OR h.speaker=?7 OR lower(h.speaker_name)=lower(?7))
AND (NOT ?9 OR NOT EXISTS (
   SELECT 1 FROM events current
   WHERE current.seq=?10 AND current.client_id=h.client_id AND current.account=h.account
       AND current.payload ->> '$.conversation'=h.room
))
AND (?11 IS NULL OR h.at BETWEEN ?11 AND ?19)
AND (?13 IS NULL OR h.at>=?13) AND (?14 IS NULL OR h.at<?14)
AND (NOT ?12 OR EXISTS (
   SELECT 1 FROM events current
   JOIN memory_identities origin ON origin.client_id=current.client_id AND origin.account=current.account
       AND origin.conversation=current.payload ->> '$.conversation' AND origin.actor=current.payload ->> '$.actor'
   JOIN memory_identities linked USING(person_id)
   WHERE current.seq=?10 AND current.payload ->> '$.conversation_kind'='direct'
       AND linked.client_id=h.client_id AND linked.account=h.account
       AND linked.conversation=h.room AND linked.actor=h.owner
)))
SELECT kind,source_id,platform,account,room,speaker,speaker_name,text,at,
   time_source,matches,record_type,record_id,client_id,owner
FROM ranked
WHERE (matches>0 OR NOT EXISTS (SELECT 1 FROM terms))
  AND (?15 IS NULL OR (matches,at,record_type,record_id)<(?15,?16,?17,?18))
ORDER BY matches DESC,at DESC,record_type DESC,record_id DESC LIMIT ?8
