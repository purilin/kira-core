ALTER TABLE actions ADD COLUMN completed_ms INTEGER;
CREATE INDEX sent_message_scope ON actions(
    json_extract(payload, '$.client_id'),
    json_extract(payload, '$.account'),
    json_extract(payload, '$.conversation'),
    completed_ms DESC
) WHERE status = 'succeeded' AND json_extract(payload, '$.tool') IS NULL;

DROP VIEW invalidated_image_sources;
CREATE VIEW invalidated_image_sources AS
SELECT source.seq
FROM events source
JOIN events newer ON newer.client_id = source.client_id
    AND newer.account = source.account
    AND json_extract(newer.payload, '$.conversation') = json_extract(source.payload, '$.conversation')
    AND newer.seq > source.seq
    AND json_extract(newer.payload, '$.relates_to') = source.external_id
    AND json_extract(newer.payload, '$.kind') IN ('message.edit', 'message.retract', 'interaction.cancel')
UNION ALL
SELECT source.seq
FROM events source
JOIN events change ON change.client_id = source.client_id
    AND change.account = source.account
    AND json_extract(change.payload, '$.conversation') = json_extract(source.payload, '$.conversation')
    AND json_extract(change.payload, '$.relates_to') = json_extract(source.payload, '$.relates_to')
    AND json_extract(change.payload, '$.kind') IN ('message.edit', 'message.retract', 'interaction.cancel')
    AND (change.seq > source.seq OR json_extract(change.payload, '$.kind') = 'message.retract')
WHERE json_extract(source.payload, '$.kind') = 'message.edit';
