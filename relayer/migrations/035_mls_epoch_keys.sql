CREATE TABLE IF NOT EXISTS mls_epoch_keys (
    group_id TEXT NOT NULL,
    epoch BIGINT NOT NULL,
    public_key BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (group_id, epoch, public_key)
);
