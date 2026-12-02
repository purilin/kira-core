ALTER TABLE tool_calls ADD COLUMN arguments TEXT;
CREATE TABLE turn_continuations (
    turn_id INTEGER PRIMARY KEY REFERENCES turns(event_seq),
    next_step INTEGER NOT NULL,
    attempts INTEGER NOT NULL,
    proactive INTEGER NOT NULL
);
