CREATE TABLE IF NOT EXISTS public_message_reactions (
    message_id UUID NOT NULL REFERENCES public_messages(id) ON DELETE CASCADE,
    group_id TEXT NOT NULL,
    reactor TEXT NOT NULL,
    emoji TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (message_id, reactor, emoji)
);

CREATE INDEX IF NOT EXISTS idx_public_message_reactions_message
    ON public_message_reactions(message_id, created_at);
