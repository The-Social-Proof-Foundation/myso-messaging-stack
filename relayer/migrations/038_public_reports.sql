-- Reports on public groups and their messages. One open report per reporter and target.
CREATE TABLE IF NOT EXISTS public_reports (
    id UUID PRIMARY KEY,
    group_id TEXT NOT NULL,
    message_id UUID NULL REFERENCES public_messages (id) ON DELETE CASCADE,
    reporter TEXT NOT NULL,
    reason TEXT NOT NULL,
    note TEXT NULL,
    status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'dismissed', 'actioned')),
    created_at TIMESTAMPTZ NOT NULL,
    resolved_at TIMESTAMPTZ NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_public_reports_reporter_target
    ON public_reports (reporter, group_id, COALESCE(message_id, '00000000-0000-0000-0000-000000000000'::uuid));
CREATE INDEX IF NOT EXISTS idx_public_reports_open
    ON public_reports (status, created_at) WHERE status = 'open';

-- Domains members may link to even on new accounts (`link_allowlist` group metadata).
ALTER TABLE public_groups ADD COLUMN IF NOT EXISTS link_allowlist JSONB NOT NULL DEFAULT '[]'::jsonb;

-- Set when enough members report a message; cleared if the review dismisses the reports.
ALTER TABLE public_messages ADD COLUMN IF NOT EXISTS hidden_at TIMESTAMPTZ NULL;

-- Plain public-group attachments (R2 key `public-attachments/<group>/<id>`). `message_id` is set
-- when a message posts them; the message row keeps a copy of the metadata for history reads.
CREATE TABLE IF NOT EXISTS public_attachments (
    id UUID PRIMARY KEY,
    group_id TEXT NOT NULL,
    uploader TEXT NOT NULL,
    mime_type TEXT NOT NULL,
    size BIGINT NOT NULL,
    hash TEXT NOT NULL,
    message_id UUID NULL,
    created_at TIMESTAMPTZ NOT NULL
);
ALTER TABLE public_messages ADD COLUMN IF NOT EXISTS attachments JSONB NOT NULL DEFAULT '[]'::jsonb;
