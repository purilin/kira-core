-- Reuse the visibility rules at lookup and again at delivery.
DROP VIEW searchable_memory_events;
CREATE VIEW searchable_memory_events AS
SELECT e.* FROM events e
WHERE NOT EXISTS (SELECT 1 FROM invalidated_image_sources i WHERE i.seq=e.seq)
  AND NOT EXISTS (SELECT 1 FROM memory_suppressions s
    WHERE (s.client_id,s.account,s.conversation,s.actor)=
          (e.client_id,e.account,json_extract(e.payload,'$.conversation'),e.payload ->> '$.actor')
      AND s.through_seq>=e.seq)
  AND NOT EXISTS (SELECT 1 FROM blocked_conversations b
    WHERE (b.client_id,b.account,b.conversation)=
          (e.client_id,e.account,json_extract(e.payload,'$.conversation')));
DROP VIEW shareable_recent_observations;
CREATE VIEW shareable_recent_observations AS
SELECT e.* FROM searchable_memory_events e
WHERE e.payload ->> '$.share_memory'=1 AND e.payload ->> '$.kind' IN ('message','message.edit','interaction')
  AND EXISTS (SELECT 1 FROM turn_events t WHERE t.event_seq=e.seq AND t.model_seen=1);

-- Positive ids are footprints. Negative ids are receipts, with no copy of tool arguments/results.
CREATE INDEX experience_receipts ON actions(completed_ms DESC,action_id DESC)
 WHERE status='succeeded' AND payload ->> '$.client_id' IN ('host:search','host:web','host:image_generation');
CREATE VIEW experience_activity AS
 SELECT a.* FROM visible_self_activity a
 JOIN searchable_memory_events e ON e.seq=a.turn_id
 UNION ALL
 SELECT -a.action_id,e.seq,a.action_id,e.seq,e.client_id,e.account,
        json_extract(e.payload,'$.conversation'),a.payload ->> '$.tool',a.completed_ms
 FROM actions a CROSS JOIN searchable_memory_events e ON e.seq=a.event_seq
 WHERE a.status='succeeded' AND a.completed_ms IS NOT NULL
   AND a.payload ->> '$.client_id' IN ('host:search','host:web','host:image_generation')
   AND a.payload ->> '$.tool' IN ('web_search','web_fetch','image_generate')
   AND a.completed_ms>=CAST(unixepoch('subsec')*1000 AS INTEGER)-2592000000;

CREATE TABLE turn_experience (
    turn_id INTEGER PRIMARY KEY REFERENCES turns(event_seq),
    reason TEXT NOT NULL,
    thought_seq INTEGER REFERENCES contact_thoughts(source_seq)
);
-- Reading a thought, calling a tool, or preparing an undelivered message leaves it pending.
CREATE TRIGGER delivered_thought AFTER UPDATE OF status ON actions
WHEN OLD.status='in_flight' AND NEW.status='succeeded' AND NEW.payload ->> '$.tool' IS NULL
 AND EXISTS (SELECT 1 FROM events e WHERE e.seq=NEW.event_seq
   AND (e.client_id,e.account,json_extract(e.payload,'$.conversation'))=
       (NEW.payload ->> '$.client_id',NEW.payload ->> '$.account',NEW.payload ->> '$.conversation'))
BEGIN
 UPDATE contact_thoughts SET consumed=1 WHERE source_seq IN (
    SELECT thought_seq FROM turn_experience WHERE turn_id=NEW.event_seq
    UNION ALL SELECT thought_seq FROM contact_claims WHERE event_seq=NEW.event_seq
 );
END;
PRAGMA user_version=43;
