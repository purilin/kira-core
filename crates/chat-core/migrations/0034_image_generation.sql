CREATE TABLE image_generation_usage (
    action_id INTEGER PRIMARY KEY,
    utc_day TEXT NOT NULL
);

CREATE INDEX image_generation_usage_day ON image_generation_usage(utc_day);
