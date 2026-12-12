-- Record the decision on the first model attempt. Do not infer old settings
-- for past turns, or duplicate event bodies and actor identities.
ALTER TABLE turn_attempts ADD COLUMN started_ms INTEGER;
ALTER TABLE turn_attempts ADD COLUMN read_reason TEXT;
ALTER TABLE turn_attempts ADD COLUMN delivery TEXT;
PRAGMA user_version=39;
