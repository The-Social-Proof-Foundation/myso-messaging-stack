-- Automatic moderation of public groups.
ALTER TABLE public_groups ADD COLUMN IF NOT EXISTS taken_down_at TIMESTAMPTZ;

CREATE TABLE IF NOT EXISTS public_restrictions (
    wallet TEXT PRIMARY KEY,
    kind TEXT NOT NULL CHECK (kind IN ('muted', 'banned')),
    until TIMESTAMPTZ,
    reason TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS public_moderation_removals (
    message_id UUID PRIMARY KEY,
    group_id TEXT NOT NULL,
    sender TEXT NOT NULL,
    poster_label TEXT,
    rule TEXT NOT NULL,
    removed_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    digested_at TIMESTAMPTZ
);

CREATE INDEX IF NOT EXISTS idx_public_moderation_removals_undigested
    ON public_moderation_removals (removed_at) WHERE digested_at IS NULL;
