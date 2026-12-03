CREATE TABLE memory_identities (
    client_id TEXT NOT NULL,
    account TEXT NOT NULL,
    conversation TEXT NOT NULL,
    actor TEXT NOT NULL,
    person_id TEXT NOT NULL,
    PRIMARY KEY (client_id, account, conversation, actor)
);
CREATE INDEX memory_identities_person ON memory_identities(person_id);

CREATE TABLE memory_facts (
    fact_id INTEGER PRIMARY KEY,
    source_seq INTEGER NOT NULL REFERENCES events(seq),
    client_id TEXT NOT NULL,
    account TEXT NOT NULL,
    conversation TEXT NOT NULL,
    actor TEXT NOT NULL,
    topic TEXT NOT NULL,
    topic_key TEXT NOT NULL,
    value TEXT NOT NULL,
    audience TEXT NOT NULL CHECK(audience IN ('conversation','linked_private')),
    valid_from_ms INTEGER NOT NULL,
    valid_until_ms INTEGER,
    ended_ms INTEGER,
    supersedes INTEGER REFERENCES memory_facts(fact_id),
    revision INTEGER NOT NULL CHECK(revision > 0),
    UNIQUE(client_id, account, conversation, actor, topic_key, source_seq)
);
CREATE UNIQUE INDEX memory_current_topic ON memory_facts(client_id, account, conversation, actor, topic_key) WHERE ended_ms IS NULL;
CREATE INDEX memory_facts_source ON memory_facts(source_seq);
CREATE TABLE memory_suppressions (
    client_id TEXT NOT NULL,
    account TEXT NOT NULL,
    conversation TEXT NOT NULL,
    actor TEXT NOT NULL,
    topic_key TEXT NOT NULL,
    through_seq INTEGER NOT NULL,
    PRIMARY KEY(client_id, account, conversation, actor, topic_key)
);

CREATE TABLE memory_jobs (
    job_id INTEGER PRIMARY KEY,
    client_id TEXT NOT NULL,
    account TEXT NOT NULL,
    conversation TEXT NOT NULL,
    through_seq INTEGER NOT NULL REFERENCES events(seq),
    processed_seq INTEGER NOT NULL DEFAULT 0,
    semantic_seq INTEGER NOT NULL DEFAULT 0,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_attempt_ms INTEGER NOT NULL DEFAULT 0,
    lease_until_ms INTEGER NOT NULL DEFAULT 0,
    lease_token TEXT,
    last_error TEXT,
    UNIQUE(client_id, account, conversation)
);
CREATE INDEX memory_jobs_waiting ON memory_jobs(next_attempt_ms, job_id) WHERE through_seq > processed_seq;
CREATE TABLE memory_semantic_usage (
    utc_day TEXT PRIMARY KEY,
    count INTEGER NOT NULL CHECK(count > 0)
);
CREATE TABLE memory_summaries (
    job_id INTEGER PRIMARY KEY REFERENCES memory_jobs(job_id),
    through_seq INTEGER NOT NULL,
    actor TEXT NOT NULL,
    source_seqs TEXT NOT NULL CHECK(json_valid(source_seqs)),
    summary TEXT NOT NULL,
    updated_ms INTEGER NOT NULL
);

CREATE TRIGGER memory_scope_dirty AFTER INSERT ON turn_events
WHEN NOT EXISTS (SELECT 1 FROM contact_claims c WHERE c.event_seq = NEW.turn_id)
BEGIN
    INSERT INTO memory_jobs(client_id, account, conversation, through_seq)
    SELECT client_id, account, payload ->> '$.conversation', seq
    FROM events WHERE seq = NEW.event_seq AND payload ->> '$.conversation_kind' = 'direct'
      AND payload ->> '$.kind' IN ('message','message.edit','message.retract')
    ON CONFLICT(client_id, account, conversation) DO UPDATE SET
        through_seq = max(memory_jobs.through_seq, excluded.through_seq),
        attempts = 0,
        next_attempt_ms = 0,
        last_error = NULL
    WHERE excluded.through_seq > memory_jobs.through_seq;
END;

CREATE TABLE direct_follow_ups (
    id INTEGER PRIMARY KEY,
    source_seq INTEGER NOT NULL UNIQUE REFERENCES events(seq),
    topic TEXT NOT NULL,
    person_key TEXT,
    due_ms INTEGER NOT NULL,
    expires_ms INTEGER NOT NULL CHECK(expires_ms>due_ms),
    state TEXT NOT NULL DEFAULT 'open' CHECK(state IN ('open','claimed','complete','expired')),
    claimed_seq INTEGER REFERENCES events(seq),
    ended_ms INTEGER
);
CREATE INDEX direct_follow_ups_due ON direct_follow_ups(due_ms,id) WHERE state='open';
