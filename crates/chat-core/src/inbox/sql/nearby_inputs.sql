-- Keep the trigger and its nearest compatible neighbours. Each side can
-- contribute at most 31 entries, even after hours of unattended group chatter.
-- Use only the pending room index until we have the final 32 sequence numbers.
WITH eligible AS NOT MATERIALIZED (
    SELECT seq FROM pending_inputs
    WHERE client_id=?1 AND account=?2 AND room=?3
      AND delivery IS NOT 'immediate'
      AND (?6 OR conversation_kind IS NOT 'group' OR hint<>'background')
      AND (hint='background' OR delivery='conversational'
           OR (delivery IS NULL AND ?5 AND kind IN ('message','interaction')))
), earlier AS (
    SELECT seq FROM eligible WHERE seq<?4 ORDER BY seq DESC LIMIT 31
), later AS (
    SELECT seq FROM eligible WHERE seq>?4 ORDER BY seq LIMIT 31
), nearby AS (
    SELECT ?4 AS seq UNION ALL SELECT seq FROM earlier UNION ALL SELECT seq FROM later
), chosen AS MATERIALIZED (
    SELECT seq FROM nearby ORDER BY abs(seq-?4), seq LIMIT 32
)
SELECT e.seq,e.client_id,e.projected_payload,e.received_ms
FROM chosen CROSS JOIN events_model_projection e ON e.seq=chosen.seq
