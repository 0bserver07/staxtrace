-- v031: what an event is part of: the reply of the model, and a sub-agent's work.
--
-- Claude Code logs one line per block of a reply and repeats the token count of
-- the whole request on every one. `reply_id` is the id the vendor gave the reply;
-- the tokens of all events that have the same one add up to what the request used
-- (`stax-etl/src/replies.rs`). NULL for an agent that logs a reply on one line.
-- `calls` is 1 for the first event of a request to the model and 0 for the rest,
-- so its sum is the number of requests.
--
-- `session_id` is the session a request was made for. `agent` is the sub-agent of
-- it that made the request (its `sessions.session_id`), NULL if none did.

BEGIN;

ALTER TABLE usage_events ADD COLUMN calls INTEGER NOT NULL DEFAULT 1;
ALTER TABLE usage_events ADD COLUMN reply_id TEXT;
ALTER TABLE usage_events ADD COLUMN agent TEXT;

-- What each slash command cost. Nothing ever read it, and it took longer to
-- count than all the other summaries together.
DROP TABLE IF EXISTS command_mart;

CREATE INDEX IF NOT EXISTS idx_events_reply
    ON usage_events(reply_id) WHERE reply_id IS NOT NULL;

PRAGMA user_version = 31;

COMMIT;
