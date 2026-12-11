-- Public groups default to pushing mentions and replies only.
ALTER TABLE conversation_preferences
    DROP CONSTRAINT IF EXISTS conversation_preferences_notification_mode_check;
ALTER TABLE conversation_preferences
    ADD CONSTRAINT conversation_preferences_notification_mode_check
    CHECK (notification_mode IN ('all', 'mentions', 'none'));
CREATE INDEX IF NOT EXISTS idx_conversation_preferences_group_mode
    ON conversation_preferences (group_id, notification_mode);
