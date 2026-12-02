CREATE TABLE tool_grants (
    from_client TEXT NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
    from_account TEXT NOT NULL,
    from_conversation TEXT NOT NULL,
    to_client TEXT NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
    to_account TEXT NOT NULL,
    to_conversation TEXT NOT NULL,
    tool TEXT NOT NULL,
    PRIMARY KEY (from_client, from_account, from_conversation, to_client, to_account, to_conversation, tool)
);
ALTER TABLE actions ADD COLUMN result_data TEXT;
ALTER TABLE tool_calls ADD COLUMN result_data TEXT;
