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
JOIN events original ON original.client_id = source.client_id
    AND original.account = source.account
    AND original.external_id = json_extract(source.payload, '$.relates_to')
    AND original.seq < source.seq
    AND json_extract(original.payload, '$.conversation') = json_extract(source.payload, '$.conversation')
    AND json_extract(original.payload, '$.kind') = 'message'
JOIN events newer ON newer.client_id = original.client_id
    AND newer.account = original.account
    AND json_extract(newer.payload, '$.conversation') = json_extract(original.payload, '$.conversation')
    AND json_extract(newer.payload, '$.relates_to') = original.external_id
    AND json_extract(newer.payload, '$.kind') IN ('message.edit', 'message.retract', 'interaction.cancel')
    AND newer.seq > original.seq
    AND (newer.seq > source.seq OR json_extract(newer.payload, '$.kind') = 'message.retract')
WHERE json_extract(source.payload, '$.kind') = 'message.edit';

CREATE VIEW events_model_projection AS
SELECT e.*,
    CASE WHEN EXISTS (SELECT 1 FROM invalidated_image_sources invalid WHERE invalid.seq = e.seq)
        THEN json_set(e.payload, '$.content', json_object('text', '[消息内容已失效]'))
        ELSE e.payload
    END AS projected_payload
FROM events e;
