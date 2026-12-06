ALTER TABLE memory_relationship_edges ADD COLUMN confidence TEXT NOT NULL DEFAULT 'confirmed'
    CHECK(confidence IN ('inferred', 'confirmed'));
ALTER TABLE memory_episodes ADD COLUMN relationship_only INTEGER NOT NULL DEFAULT 0
    CHECK(relationship_only IN (0,1));

-- Preserve both endpoints of operator corrections, including an old peer ID after an edit.
CREATE TABLE memory_relationship_overrides (
    job_id INTEGER NOT NULL REFERENCES memory_jobs(job_id),
    actor TEXT NOT NULL,
    peer TEXT NOT NULL,
    PRIMARY KEY(job_id,actor,peer)
);

-- Give the new extractor one bounded pass over recent history per room. The
-- regular idle worker still applies the configured semantic and total budgets.
WITH recent AS (
    SELECT e.client_id,e.account,json_extract(e.payload,'$.conversation') AS room,e.seq,
        row_number() OVER (
            PARTITION BY e.client_id,e.account,json_extract(e.payload,'$.conversation') ORDER BY e.seq DESC
        ) AS position
    FROM events e
    WHERE e.received_ms>=CAST(unixepoch('subsec')*1000 AS INTEGER)-2592000000
      AND e.payload ->> '$.conversation_kind'='group'
      AND e.payload ->> '$.kind' IN ('message','message.edit')
      AND json_extract(e.payload,'$.conversation') IS NOT NULL
      AND NOT EXISTS (
          SELECT 1 FROM blocked_conversations b
          WHERE (b.client_id,b.account,b.conversation)
                =(e.client_id,e.account,json_extract(e.payload,'$.conversation'))
      )
)
INSERT INTO memory_jobs(client_id,account,conversation,through_seq,semantic_seq)
SELECT client_id,account,room,max(seq),min(seq)-1
FROM recent WHERE position<=32 GROUP BY client_id,account,room
ON CONFLICT(client_id,account,conversation) DO UPDATE SET
    through_seq=max(memory_jobs.through_seq,excluded.through_seq),
    semantic_seq=excluded.semantic_seq,
    attempts=0,next_attempt_ms=0
WHERE excluded.through_seq>=memory_jobs.through_seq;
