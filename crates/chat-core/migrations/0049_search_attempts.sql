-- A chat action can search once. Each leased research attempt has its own
-- identity, even when no chat action exists. Both use the same daily limit.
ALTER TABLE web_search_usage RENAME TO previous_web_search_usage;
CREATE TABLE web_search_usage (
    action_id INTEGER UNIQUE REFERENCES actions(action_id),
    intent_id INTEGER,
    revision INTEGER,
    utc_day TEXT NOT NULL,
    UNIQUE(intent_id,revision),
    CHECK ((action_id IS NOT NULL AND intent_id IS NULL AND revision IS NULL)
        OR (action_id IS NULL AND intent_id IS NOT NULL AND revision IS NOT NULL))
);
INSERT INTO web_search_usage(action_id,utc_day)
SELECT action_id,utc_day FROM previous_web_search_usage;
DROP TABLE previous_web_search_usage;
CREATE INDEX web_search_usage_day ON web_search_usage(utc_day);
PRAGMA user_version=49;
