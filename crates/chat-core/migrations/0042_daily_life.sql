CREATE TABLE life_settings (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    revision INTEGER NOT NULL,
    settings TEXT
);
INSERT INTO life_settings VALUES(1,0,NULL);
CREATE TABLE life_days (
    day TEXT PRIMARY KEY,
    plan TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 0,
    planner TEXT NOT NULL DEFAULT 'local'
);
PRAGMA user_version=42;
