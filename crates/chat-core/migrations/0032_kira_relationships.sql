CREATE VIEW kira_familiarity AS
SELECT n.seq AS source_seq,r.client_id,r.account,r.conversation,r.actor,
       CASE WHEN rel.invited THEN 'invited_contact' ELSE 'familiar' END AS relation,
       CASE WHEN rel.invited THEN 'confirmed' ELSE 'inferred' END AS confidence,
       0 AS group_room
FROM eligible_contact_relationships r
JOIN contact_relationships rel USING(person_key)
JOIN searchable_memory_events n ON n.seq=r.evidence_seq
UNION ALL
SELECT r.seq,r.client_id,r.account,r.conversation,r.actor,'familiar','inferred',1
FROM eligible_group_familiarity r;
