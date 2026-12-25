-- v035: `stax sync` on its own, and what the other machines have read.
--
-- `sync_auto` has one row while `stax sync auto` is on: how often, how many months
-- stay in the bucket (NULL: all), and how the last round went.
--
-- `manifest_hash` is what the last manifest said, so that one is written when
-- there is something new to say. `removed_at` marks a shard that left the bucket
-- because every other machine has it. `merged_generation` is up to where a machine
-- has been read here in full.
--
-- The folder in the bucket is called staxtrace/ now, so everything is sent once
-- more.

BEGIN;

CREATE TABLE IF NOT EXISTS sync_auto (
    id             INTEGER PRIMARY KEY CHECK (id = 1),
    every_minutes  INTEGER NOT NULL,
    keep_months    INTEGER,
    tried_at       TEXT,
    succeeded_at   TEXT,
    error          TEXT
);

ALTER TABLE sync_identity ADD COLUMN manifest_hash TEXT;
ALTER TABLE sync_outbox ADD COLUMN removed_at TEXT;
ALTER TABLE sync_remote_devices ADD COLUMN merged_generation INTEGER NOT NULL DEFAULT 0;

UPDATE sync_outbox SET last_pushed_hash = NULL;

PRAGMA user_version = 35;

COMMIT;
