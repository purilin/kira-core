-- Positive keys are incoming messages, negative keys are confirmed replies.
-- No tool payload, file content or profile appears in this candidate index.
CREATE VIRTUAL TABLE history_fts USING fts5(body, tokenize='trigram', columnsize=0,detail=none);
CREATE VIEW history_document AS
SELECT seq AS id,COALESCE(
    CASE WHEN json_type(payload,'$.content.parts')='array' THEN
      (SELECT group_concat(CASE WHEN p.type='object' THEN CASE WHEN p.value ->> 'type'='text' THEN p.value ->> 'text' END END, ' ')
       FROM json_each(payload,'$.content.parts') p WHERE p.key<32) END,
    payload ->> '$.content.text',payload ->> '$.content.summary','') AS body
FROM events WHERE payload ->> '$.kind' IN ('message','interaction','message.edit');

INSERT INTO history_fts(rowid,body) SELECT id,body FROM history_document WHERE trim(body)<>'';
INSERT INTO history_fts(rowid,body) SELECT -action_id,payload ->> '$.text' FROM actions
WHERE status='succeeded' AND payload ->> '$.tool' IS NULL AND trim(payload ->> '$.text')<>'';
CREATE TRIGGER index_incoming AFTER INSERT ON events
WHEN NEW.payload ->> '$.kind' IN ('message','interaction','message.edit')
BEGIN
 INSERT INTO history_fts(rowid,body) SELECT id,body FROM history_document WHERE id=NEW.seq AND trim(body)<>'';
END;
CREATE TRIGGER index_incoming_edit AFTER UPDATE OF payload ON events BEGIN
 DELETE FROM history_fts WHERE rowid=OLD.seq;
 INSERT INTO history_fts(rowid,body) SELECT id,body FROM history_document WHERE id=NEW.seq AND trim(body)<>'';
END;
CREATE TRIGGER index_incoming_delete AFTER DELETE ON events BEGIN
 DELETE FROM history_fts WHERE rowid=OLD.seq;
END;
CREATE TRIGGER index_reply AFTER INSERT ON actions
WHEN NEW.status='succeeded' AND NEW.payload ->> '$.tool' IS NULL AND trim(NEW.payload ->> '$.text')<>''
BEGIN
 INSERT INTO history_fts(rowid,body) VALUES (-NEW.action_id,NEW.payload ->> '$.text');
END;
CREATE TRIGGER index_reply_change AFTER UPDATE OF status,payload ON actions
WHEN (NEW.status='succeeded' AND NEW.payload ->> '$.tool' IS NULL)
 OR (OLD.status='succeeded' AND OLD.payload ->> '$.tool' IS NULL)
BEGIN
 DELETE FROM history_fts WHERE rowid=-OLD.action_id;
 INSERT INTO history_fts(rowid,body) SELECT -NEW.action_id, NEW.payload ->> '$.text'
 WHERE NEW.status='succeeded' AND NEW.payload ->> '$.tool' IS NULL AND trim(NEW.payload ->> '$.text')<>'';
END;
CREATE TRIGGER index_reply_delete AFTER DELETE ON actions BEGIN
 DELETE FROM history_fts WHERE rowid=-OLD.action_id;
END;
PRAGMA user_version=44;
