CREATE TABLE same_scope_reads (
    client_id TEXT NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
    account TEXT NOT NULL,
    tool TEXT NOT NULL,
    PRIMARY KEY (client_id, account, tool)
);
