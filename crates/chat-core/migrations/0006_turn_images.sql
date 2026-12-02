CREATE TABLE turn_image_sources (
    turn_id INTEGER NOT NULL REFERENCES turns(event_seq),
    source_seq INTEGER NOT NULL REFERENCES events(seq),
    part_index INTEGER NOT NULL CHECK(part_index >= 0),
    used INTEGER NOT NULL CHECK(used IN (0, 1)),
    PRIMARY KEY(turn_id, source_seq, part_index)
);

CREATE INDEX image_source_changes ON events (
    client_id, account, json_extract(payload, '$.conversation'),
    json_extract(payload, '$.relates_to'), seq
) WHERE json_extract(payload, '$.kind') IN ('message.edit', 'message.retract', 'interaction.cancel');

CREATE VIEW invalidated_image_sources AS
SELECT source.seq
FROM events source
JOIN events newer ON newer.client_id = source.client_id
    AND newer.account = source.account
    AND json_extract(newer.payload, '$.conversation') = json_extract(source.payload, '$.conversation')
    AND newer.seq > source.seq
    AND json_extract(newer.payload, '$.relates_to') = source.external_id
    AND json_extract(newer.payload, '$.kind') IN ('message.edit', 'message.retract', 'interaction.cancel');
