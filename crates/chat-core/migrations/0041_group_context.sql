-- Unblocking resumes new work. Do not automatically replay chatter from the
-- blocked interval (or the backlog discarded when the room was blocked).
ALTER TABLE history_rooms ADD COLUMN background_after INTEGER NOT NULL DEFAULT 0;

CREATE TRIGGER reset_group_context AFTER DELETE ON blocked_conversations BEGIN
    INSERT INTO history_rooms(client_id,account,room,background_after)
    SELECT client_id,account,conversation,last_seq FROM conversation_scopes
    WHERE client_id=OLD.client_id AND account=OLD.account AND conversation=OLD.conversation
    ON CONFLICT(client_id,account,room) DO UPDATE SET background_after=excluded.background_after;
END;
PRAGMA user_version=41;
