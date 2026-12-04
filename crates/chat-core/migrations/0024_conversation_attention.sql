ALTER TABLE turn_continuations ADD COLUMN refreshed INTEGER NOT NULL DEFAULT 0;
ALTER TABLE turn_continuations ADD COLUMN refresh_pending INTEGER NOT NULL DEFAULT 0;

CREATE TABLE conversation_attention (
    client_id TEXT NOT NULL,
    account TEXT NOT NULL,
    conversation TEXT NOT NULL,
    focus_until_ms INTEGER NOT NULL DEFAULT 0,
    sleep_until_ms INTEGER NOT NULL DEFAULT 0,
    uninterested INTEGER NOT NULL DEFAULT 0,
    last_uninterested_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (client_id, account, conversation)
);
