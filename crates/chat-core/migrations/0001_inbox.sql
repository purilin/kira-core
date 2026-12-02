CREATE TABLE IF NOT EXISTS events (
    seq INTEGER PRIMARY KEY,
    client_id TEXT NOT NULL,
    account TEXT NOT NULL,
    external_id TEXT NOT NULL,
    payload TEXT NOT NULL,
    UNIQUE (client_id, account, external_id)
);
CREATE TABLE IF NOT EXISTS pending_events (
    seq INTEGER PRIMARY KEY REFERENCES events(seq)
);
CREATE TABLE IF NOT EXISTS clients (
    id TEXT PRIMARY KEY,
    label TEXT NOT NULL UNIQUE,
    token_digest TEXT NOT NULL UNIQUE
);
CREATE TABLE IF NOT EXISTS cloud_usage (
    utc_day TEXT PRIMARY KEY,
    total INTEGER NOT NULL CHECK (total >= 0),
    proactive INTEGER NOT NULL CHECK (proactive >= 0 AND proactive <= total)
);
CREATE TABLE IF NOT EXISTS turns (
    event_seq INTEGER PRIMARY KEY REFERENCES events(seq),
    outcome TEXT NOT NULL,
    input_tokens INTEGER,
    output_tokens INTEGER
);
CREATE TABLE IF NOT EXISTS actions (
    event_seq INTEGER PRIMARY KEY REFERENCES events(seq),
    payload TEXT NOT NULL,
    status TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS focus (
    slot INTEGER PRIMARY KEY CHECK (slot = 1),
    client_id TEXT NOT NULL,
    account TEXT NOT NULL,
    conversation TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    after_seq INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS watches (
    client_id TEXT NOT NULL,
    account TEXT NOT NULL,
    conversation TEXT NOT NULL,
    actor TEXT NOT NULL,
    after_seq INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    PRIMARY KEY (client_id, account, conversation, actor)
);
