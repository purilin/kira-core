CREATE TABLE blocked_conversations (
    client_id TEXT NOT NULL,
    account TEXT NOT NULL,
    conversation TEXT NOT NULL,
    PRIMARY KEY (client_id, account, conversation)
);
