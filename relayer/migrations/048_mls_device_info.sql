-- What the "Devices" list shows for each device: model and OS version as the device reports them,
-- and an approximate place looked up from its address on the latest check-in. The address itself is
-- never stored. Display only, never used for access decisions; removed on logout with the row.
ALTER TABLE mls_device_seen
    ADD COLUMN IF NOT EXISTS model TEXT,
    ADD COLUMN IF NOT EXISTS os_version TEXT,
    ADD COLUMN IF NOT EXISTS city TEXT,
    ADD COLUMN IF NOT EXISTS country TEXT;
