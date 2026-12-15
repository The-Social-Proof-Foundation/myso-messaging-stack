-- Media tab: newest visible messages carrying an attachment or a GIPHY link, per group.
CREATE INDEX IF NOT EXISTS idx_public_messages_media
    ON public_messages (group_id, seq DESC)
    WHERE deleted_at IS NULL AND hidden_at IS NULL
      AND (attachments <> '[]'::jsonb OR text LIKE '%media.giphy.com/media/%');
