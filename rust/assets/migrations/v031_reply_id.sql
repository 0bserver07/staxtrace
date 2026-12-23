-- v031: the reply of the model an event is part of, and whether it begins one.
--
-- Claude Code logs one line per block of a reply and repeats the token count of
-- the whole request on every one. `reply_id` is the id the vendor gave the reply;
-- the tokens of all events that have the same one add up to what the request used
-- (`stax-etl/src/replies.rs`). NULL for an agent that logs a reply on one line.
-- `calls` is 1 for the first event of a request to the model and 0 for the rest,
-- so its sum is the number of requests.

BEGIN;

ALTER TABLE usage_events ADD COLUMN calls INTEGER NOT NULL DEFAULT 1;
ALTER TABLE usage_events ADD COLUMN reply_id TEXT;

CREATE INDEX IF NOT EXISTS idx_events_reply
    ON usage_events(reply_id) WHERE reply_id IS NOT NULL;

PRAGMA user_version = 31;

COMMIT;
