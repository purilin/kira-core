-- Dashboard windows only include confirmed messages, not other tool receipts.
CREATE INDEX actions_completed_messages ON actions(status,completed_ms)
 WHERE status='succeeded' AND payload ->> '$.tool' IS NULL;
PRAGMA user_version=48;
