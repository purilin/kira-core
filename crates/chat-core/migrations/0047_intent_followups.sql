-- Bind the notification to a specific completed job. Never infer the binding
-- from an editable topic or from another job with the same source message.
ALTER TABLE direct_follow_ups ADD COLUMN intent_id INTEGER REFERENCES intentions(id) ON DELETE SET NULL;
CREATE INDEX follow_by_intent ON direct_follow_ups(intent_id) WHERE intent_id IS NOT NULL;

-- Trim a burst of inserts even if the worker is disabled.
DROP TRIGGER intention_created;
CREATE TRIGGER intention_created AFTER INSERT ON intentions BEGIN
 INSERT INTO behavior_log(intent,at_ms,status,reason) VALUES(NEW.id,NEW.updated_ms,NEW.status,NEW.reason);
 DELETE FROM behavior_log WHERE id <= (SELECT max(id)-500 FROM behavior_log);
END;
PRAGMA user_version=47;
