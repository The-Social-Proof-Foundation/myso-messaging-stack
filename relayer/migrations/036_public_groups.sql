-- Public groups: chain-mirrored group registry plus plain-text messages. The chain is
-- authoritative for groups, membership and settings; these rows are rebuilt from events.
CREATE TABLE IF NOT EXISTS public_groups (
    group_id TEXT PRIMARY KEY,
    uuid TEXT NOT NULL,
    creator TEXT NOT NULL,
    name TEXT NOT NULL,
    handle TEXT NULL,
    avatar_url TEXT NULL,
    rules TEXT NULL,
    join_mode SMALLINT NOT NULL DEFAULT 0,
    slow_mode_secs INTEGER NOT NULL DEFAULT 0,
    posting_mode SMALLINT NOT NULL DEFAULT 0,
    member_cap BIGINT NOT NULL DEFAULT 0,
    member_count BIGINT NOT NULL DEFAULT 0,
    staff JSONB NOT NULL DEFAULT '[]'::jsonb,
    hidden BOOLEAN NOT NULL DEFAULT FALSE,
    last_order BIGINT NOT NULL DEFAULT 0,
    last_message_at TIMESTAMPTZ NULL,
    created_at TIMESTAMPTZ NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_public_groups_handle
    ON public_groups (handle) WHERE handle IS NOT NULL;

-- Signer keys are stored once; messages reference them by key_id = blake2b256(flag || key).
CREATE TABLE IF NOT EXISTS signer_keys (
    key_id BYTEA PRIMARY KEY,
    public_key BYTEA NOT NULL
);

CREATE TABLE IF NOT EXISTS public_messages (
    id UUID PRIMARY KEY,
    group_id TEXT NOT NULL,
    seq BIGINT NOT NULL,
    sender TEXT NOT NULL,
    kind TEXT NOT NULL,
    text TEXT NOT NULL,
    shared_post_address TEXT NULL,
    reply_to UUID NULL,
    mentions JSONB NOT NULL DEFAULT '[]'::jsonb,
    nonce TEXT NOT NULL,
    client_created_at_ms BIGINT NOT NULL,
    key_id BYTEA NOT NULL REFERENCES signer_keys (key_id),
    created_at TIMESTAMPTZ NOT NULL,
    deleted_at TIMESTAMPTZ NULL,
    deleted_by TEXT NULL,
    UNIQUE (group_id, seq),
    UNIQUE (group_id, sender, nonce)
);

-- Kept apart from public_messages so history queries never read 3.3 KB signatures.
CREATE TABLE IF NOT EXISTS public_message_signatures (
    message_id UUID PRIMARY KEY REFERENCES public_messages (id) ON DELETE CASCADE,
    signature BYTEA NOT NULL,
    multisig_public_key BYTEA NULL,
    member_index SMALLINT NULL
);
