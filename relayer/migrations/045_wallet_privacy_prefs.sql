-- Account-wide privacy switches: apply to every chat, on top of each chat's own setting.
CREATE TABLE IF NOT EXISTS wallet_privacy_prefs (
    wallet TEXT PRIMARY KEY,
    hide_online_presence BOOLEAN NOT NULL DEFAULT FALSE,
    hide_read_receipts BOOLEAN NOT NULL DEFAULT FALSE,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
