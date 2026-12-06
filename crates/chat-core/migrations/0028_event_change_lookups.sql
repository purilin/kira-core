-- external_id has TEXT affinity. Index the target with the same affinity so
-- SQLite can seek to one referenced message, even in a very large room.
DROP INDEX image_source_changes;
CREATE INDEX event_changes_by_target ON events (
    client_id, account, json_extract(payload, '$.conversation'),
    CAST(json_extract(payload, '$.relates_to') AS TEXT), seq
) WHERE json_extract(payload, '$.kind') IN ('message.edit', 'message.retract', 'interaction.cancel');

DROP VIEW invalidated_image_sources;

CREATE VIEW invalidated_image_sources AS
SELECT source.seq
FROM events source
JOIN events newer ON newer.client_id = source.client_id
    AND newer.account = source.account
    AND json_extract(newer.payload, '$.conversation') = json_extract(source.payload, '$.conversation')
    AND newer.seq > source.seq
    AND CAST(json_extract(newer.payload, '$.relates_to') AS TEXT) = source.external_id
    AND json_extract(newer.payload, '$.kind') IN ('message.edit', 'message.retract', 'interaction.cancel')
UNION ALL
SELECT source.seq
FROM events source
JOIN events original ON original.client_id = source.client_id
    AND original.account = source.account
    AND original.external_id = json_extract(source.payload, '$.relates_to')
    AND original.seq < source.seq
    AND json_extract(original.payload, '$.conversation') = json_extract(source.payload, '$.conversation')
    AND json_extract(original.payload, '$.kind') = 'message'
JOIN events newer ON newer.client_id = original.client_id
    AND newer.account = original.account
    AND json_extract(newer.payload, '$.conversation') = json_extract(original.payload, '$.conversation')
    AND CAST(json_extract(newer.payload, '$.relates_to') AS TEXT) = original.external_id
    AND json_extract(newer.payload, '$.kind') IN ('message.edit', 'message.retract', 'interaction.cancel')
    AND newer.seq > original.seq
    AND (newer.seq > source.seq OR json_extract(newer.payload, '$.kind') = 'message.retract')
WHERE json_extract(source.payload, '$.kind') = 'message.edit';

-- Look up delivered messages for a particular turn when computing reply days.
CREATE INDEX sent_messages_by_turn ON actions(event_seq)
WHERE status='succeeded' AND payload ->> '$.tool' IS NULL;
