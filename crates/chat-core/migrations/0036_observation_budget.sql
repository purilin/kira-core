-- Historical calls cannot be separated. Count them conservatively until the UTC reset.
ALTER TABLE cloud_usage ADD COLUMN observations INTEGER NOT NULL DEFAULT 0;
UPDATE cloud_usage SET observations=proactive;
ALTER TABLE direct_follow_ups ADD COLUMN retries INTEGER NOT NULL DEFAULT 0;
PRAGMA user_version=36;
