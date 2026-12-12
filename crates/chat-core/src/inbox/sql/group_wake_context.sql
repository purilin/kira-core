-- Seek backwards in events_scope, bounding the scan before applying the
-- visibility rules. The window is relative to receipt of the wake, not to
-- model latency or an adapter-supplied clock.
WITH nearby AS MATERIALIZED (
    SELECT seq FROM events
    WHERE client_id=?1 AND account=?2 AND json_extract(payload,'$.conversation')=?3
      AND seq<?4 AND seq>coalesce((
          SELECT background_after FROM history_rooms
          WHERE client_id=?1 AND account=?2 AND room=?3
      ),0)
    ORDER BY seq DESC LIMIT ?5
)
SELECT e.seq, json_set(json_remove(e.payload,'$.authz'),
        '$.source_seq',e.seq,'$.received_ms',e.received_ms,'$.background_context',json('true'))
FROM nearby n CROSS JOIN searchable_memory_events e ON e.seq=n.seq
WHERE e.received_ms BETWEEN max(1,?6-300000) AND ?6
  AND e.payload ->> '$.conversation_kind'='group'
  AND e.payload ->> '$.kind' IN ('message','interaction')
  AND coalesce(e.payload ->> '$.hint','background')='background'
  AND NOT EXISTS (SELECT 1 FROM turn_events t WHERE t.event_seq=e.seq)
ORDER BY e.seq DESC
