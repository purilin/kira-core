-- Only metadata here. A changed workspace file cannot replace an approved picture.
CREATE TABLE stickers (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    client_id TEXT NOT NULL, account TEXT NOT NULL, conversation TEXT NOT NULL,
    source_seq INTEGER REFERENCES events(seq),
    path TEXT NOT NULL, digest TEXT NOT NULL, mime TEXT NOT NULL, description TEXT NOT NULL,
    uses INTEGER NOT NULL DEFAULT 0, last_used_ms INTEGER,
    UNIQUE(client_id, account, conversation, digest)
);
CREATE INDEX sticker_room ON stickers(client_id,account,conversation,id DESC);
CREATE INDEX sticker_source ON stickers(source_seq) WHERE source_seq IS NOT NULL;
-- Count confirmed deliveries, including multi-message and proactive turns.
CREATE TRIGGER sticker_delivered AFTER UPDATE OF status ON actions
WHEN NEW.status='succeeded' AND OLD.status='in_flight'
     AND NEW.result_data ->> '$.message.sticker.id' IS NOT NULL
BEGIN
    UPDATE stickers SET uses=uses+1,last_used_ms=NEW.completed_ms
    WHERE id=NEW.result_data ->> '$.message.sticker.id'
      AND id=NEW.payload ->> '$.sticker_id' AND NEW.payload ->> '$.tool' IS NULL;
END;
CREATE TABLE speech_usage (
    utc_day TEXT PRIMARY KEY, calls INTEGER NOT NULL
);
PRAGMA user_version=37;
