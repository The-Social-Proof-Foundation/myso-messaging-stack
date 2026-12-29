-- Personal archive: hides a chat for one member only. A new message from someone else
-- clears it unless that member muted the chat.
ALTER TABLE conversation_preferences ADD COLUMN IF NOT EXISTS archived BOOLEAN NOT NULL DEFAULT FALSE;
CREATE INDEX IF NOT EXISTS idx_conversation_preferences_archived
    ON conversation_preferences (wallet) WHERE archived;
