ALTER TABLE actions RENAME TO legacy_actions;
CREATE TABLE actions (
    action_id INTEGER PRIMARY KEY AUTOINCREMENT,
    event_seq INTEGER NOT NULL REFERENCES events(seq),
    step_no INTEGER NOT NULL,
    ordinal INTEGER NOT NULL,
    payload TEXT NOT NULL,
    status TEXT NOT NULL,
    UNIQUE (event_seq, step_no, ordinal)
);
CREATE TABLE tool_calls (
    event_seq INTEGER NOT NULL REFERENCES events(seq),
    step_no INTEGER NOT NULL,
    ordinal INTEGER NOT NULL,
    call_id TEXT,
    name TEXT NOT NULL,
    status TEXT NOT NULL,
    PRIMARY KEY (event_seq, step_no, ordinal)
);
INSERT INTO actions(action_id, event_seq, step_no, ordinal, payload, status)
SELECT event_seq, event_seq, 0, 0, payload, status FROM legacy_actions;
INSERT INTO tool_calls
SELECT event_seq, 0, 0, 'legacy-' || event_seq, 'message_send', status FROM legacy_actions;
DROP TABLE legacy_actions;
CREATE INDEX actions_pending ON actions(status, action_id);
