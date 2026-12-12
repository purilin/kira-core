WITH eligible_rooms(client_id, account, room) AS MATERIALIZED (
    SELECT client_id,account,room FROM pending_inputs WHERE ?2
    UNION SELECT client_id,account,room FROM pending_inputs
        WHERE hint IN ('interactive','wake') OR (kind IN ('message','interaction') AND conversation_kind='direct')
    UNION SELECT client_id,account,conversation FROM focus WHERE expires_at>unixepoch()
    UNION SELECT client_id,account,conversation FROM watches WHERE expires_at>unixepoch()
    UNION SELECT client_id,account,conversation FROM conversation_attention WHERE focus_until_ms>unixepoch('subsec')*1000
), available_rooms AS MATERIALIZED (
    SELECT * FROM eligible_rooms
    EXCEPT SELECT value ->> '$.client_id', value ->> '$.account', value ->> '$.conversation'
           FROM json_each(?6)
), busy_rooms AS MATERIALIZED (
    SELECT DISTINCT origin.client_id, origin.account, origin.payload ->> '$.conversation' AS room
    FROM turn_continuations active CROSS JOIN events origin ON origin.seq=active.turn_id
    WHERE origin.payload ->> '$.kind'='message'
       OR (origin.payload ->> '$.kind'='interaction' AND origin.payload ->> '$.delivery' IS NOT 'immediate')
       OR (origin.payload ->> '$.kind'='attachment' AND json_type(origin.payload,'$.content.parts')='array')
), messages AS MATERIALIZED (
    SELECT p.seq, p.client_id, p.account, p.room, p.actor, p.kind, p.conversation_kind, e.received_ms,
        CASE WHEN p.kind IN ('message','interaction') AND p.conversation_kind='direct' AND p.hint='background'
             THEN 'interactive' ELSE p.hint END AS hint,
        COALESCE(p.delivery, CASE WHEN p.kind IN ('message','interaction') AND
            (?1 OR (p.conversation_kind IN ('direct','group') AND p.hint='background')
                OR a.focus_until_ms>unixepoch('subsec')*1000)
            THEN 'conversational' ELSE 'immediate' END)='conversational' AS batchable,
        COALESCE(a.focus_until_ms,0)>unixepoch('subsec')*1000 AS attention_focus
    FROM available_rooms r CROSS JOIN pending_inputs p USING(client_id,account,room)
    CROSS JOIN events e ON e.seq=p.seq
    LEFT JOIN conversation_attention a ON a.client_id=p.client_id AND a.account=p.account AND a.conversation=p.room
    WHERE (?7 OR p.conversation_kind IS NOT 'group' OR p.hint<>'background')
      AND (p.kind NOT IN ('message','interaction') OR p.delivery='immediate'
       OR NOT EXISTS (SELECT 1 FROM busy_rooms b WHERE b.client_id=p.client_id AND b.account=p.account AND b.room=p.room))
), room_windows AS MATERIALIZED (
    -- One summary per room, only for chat that can wait. Use the latest
    -- sequence for the quiet-time policy even when timestamps are out of order.
    SELECT client_id,account,room, max(seq) AS latest, max(received_ms) AS last_ms, count(*) AS batch_size
    FROM messages WHERE batchable GROUP BY client_id,account,room
), candidates AS (
    SELECT m.*,
        ((m.attention_focus AND m.hint='background') OR EXISTS(SELECT 1 FROM focus f WHERE f.client_id=m.client_id
            AND f.account=m.account AND f.conversation=m.room AND f.expires_at>unixepoch() AND m.seq>f.after_seq)) AS focused,
        EXISTS(SELECT 1 FROM watches w WHERE w.client_id=m.client_id AND w.account=m.account AND w.conversation=m.room
            AND w.actor=m.actor AND (w.event_kind IS NULL OR w.event_kind=m.kind)
            AND m.seq>w.after_seq AND w.expires_at>unixepoch()) AS watched,
        s.last_ms,s.batch_size,CASE WHEN last.conversation_kind='direct' THEN ?3 ELSE ?4 END AS quiet_time
    FROM messages m
    LEFT JOIN room_windows s USING(client_id,account,room)
    LEFT JOIN pending_inputs last ON last.seq=s.latest
)
SELECT seq,focused,watched,batchable FROM candidates
WHERE (?2 OR focused OR watched OR hint IN ('wake','interactive'))
  AND (NOT batchable OR batch_size>=32 OR received_ms=0
      OR min(last_ms+quiet_time,received_ms+?5)<=CAST(unixepoch('subsec')*1000 AS INTEGER))
ORDER BY CASE WHEN NOT batchable AND hint IN ('wake','interactive') THEN 0
              WHEN hint IN ('wake','interactive') THEN 1 WHEN watched THEN 2 WHEN focused THEN 3 ELSE 4 END, seq
LIMIT 1
