CREATE TABLE memory_episodes (
    id INTEGER PRIMARY KEY,
    job_id INTEGER NOT NULL REFERENCES memory_jobs(job_id),
    actor TEXT NOT NULL,
    topic TEXT NOT NULL,
    summary TEXT NOT NULL,
    importance INTEGER NOT NULL CHECK(importance BETWEEN 1 AND 3),
    created_ms INTEGER NOT NULL,
    source_seqs TEXT NOT NULL CHECK(json_valid(source_seqs)),
    source_seq INTEGER NOT NULL REFERENCES events(seq),
    shareable INTEGER NOT NULL DEFAULT 0 CHECK(shareable IN (0,1)),
    UNIQUE(job_id, actor, topic, source_seq)
);
CREATE INDEX memory_episode_recall ON memory_episodes(job_id, created_ms DESC);
CREATE TABLE memory_interests (
    episode_id INTEGER PRIMARY KEY REFERENCES memory_episodes(id),
    label TEXT NOT NULL
);
CREATE VIEW live_memory_episodes AS
SELECT episode.* FROM memory_episodes episode
WHERE NOT EXISTS (
    SELECT 1 FROM json_each(episode.source_seqs) ids JOIN events e ON e.seq=ids.value
    WHERE EXISTS (SELECT 1 FROM invalidated_image_sources i WHERE i.seq=e.seq)
       OR EXISTS (SELECT 1 FROM memory_suppressions s WHERE s.client_id=e.client_id
           AND s.account=e.account AND s.conversation=e.payload ->> '$.conversation'
           AND s.actor=e.payload ->> '$.actor' AND s.through_seq>=e.seq)
);
CREATE TABLE turn_memory_episodes (
    turn_id INTEGER NOT NULL REFERENCES turns(event_seq),
    episode_id INTEGER NOT NULL REFERENCES memory_episodes(id),
    PRIMARY KEY(turn_id, episode_id)
);
CREATE TRIGGER group_memory_scope_dirty AFTER INSERT ON turn_events
WHEN NOT EXISTS (SELECT 1 FROM contact_claims c WHERE c.event_seq = NEW.turn_id)
BEGIN
    INSERT INTO memory_jobs(client_id, account, conversation, through_seq)
    SELECT client_id, account, payload ->> '$.conversation', seq
    FROM events WHERE seq=NEW.event_seq AND payload ->> '$.conversation_kind'='group'
      AND payload ->> '$.kind' IN ('message', 'message.edit', 'message.retract')
    ON CONFLICT(client_id,account,conversation) DO UPDATE SET
        through_seq=excluded.through_seq, attempts=0, next_attempt_ms=0, last_error=NULL
    WHERE excluded.through_seq>memory_jobs.through_seq;
END;
CREATE VIEW invalid_turn_episodes AS
SELECT d.turn_id FROM turn_memory_episodes d
LEFT JOIN live_memory_episodes e ON e.id=d.episode_id WHERE e.id IS NULL;
CREATE TABLE memory_relationship_edges (
    id INTEGER PRIMARY KEY,
    job_id INTEGER NOT NULL REFERENCES memory_jobs(job_id),
    actor TEXT NOT NULL,
    peer TEXT NOT NULL,
    relation TEXT NOT NULL,
    episode_id INTEGER NOT NULL REFERENCES memory_episodes(id),
    source_seq INTEGER NOT NULL REFERENCES events(seq),
    ended_at_seq INTEGER REFERENCES events(seq),
    UNIQUE(job_id, actor, peer, source_seq)
);
CREATE INDEX memory_relationship_current ON memory_relationship_edges(job_id,actor,peer)
    WHERE ended_at_seq IS NULL;
