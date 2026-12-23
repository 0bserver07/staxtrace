-- v031: what an event is part of: the reply of the model, and a sub-agent's work.
-- And what a shell was told to run.
--
-- Claude Code logs one line per block of a reply and repeats the token count of
-- the whole request on every one. `reply_id` is the id the vendor gave the reply;
-- the tokens of all events that have the same one add up to what the request used
-- (`stax-etl/src/replies.rs`). NULL for an agent that logs a reply on one line.
-- `calls` is 1 for the first event of a request to the model and 0 for the rest,
-- so its sum is the number of requests.
--
-- `cache_create_1h_tokens` is the part of `cache_create_tokens` that Claude keeps
-- for an hour, which costs more than keeping it for five minutes.
--
-- `session_id` is the session a request was made for. `agent` is the sub-agent of
-- it that made the request (its `sessions.session_id`), NULL if none did.

BEGIN;

ALTER TABLE usage_events ADD COLUMN calls INTEGER NOT NULL DEFAULT 1;
ALTER TABLE usage_events ADD COLUMN reply_id TEXT;
ALTER TABLE usage_events ADD COLUMN cache_create_1h_tokens INTEGER NOT NULL DEFAULT 0;
ALTER TABLE usage_events ADD COLUMN agent TEXT;

-- The first characters of the command, '' if there was none. NULL for a tool
-- that takes none. The calls on record get theirs when the mart is filled again,
-- and those that started a sub-agent its kind.
ALTER TABLE message_tool_mart ADD COLUMN command TEXT;
DELETE FROM mart_watermark WHERE mart_name = 'message_tool';

-- What each slash command cost. Nothing ever read it, and it took longer to
-- count than all the other summaries together.
DROP TABLE IF EXISTS command_mart;

-- A read that found no message left the resume offset at the end of the file, and
-- the next read left out the line that starts there. Every log is read once more
-- from its start; a line the store has is not stored again.
UPDATE ingest_log SET mtime = 0, processed_offset = 0 WHERE storage_kind = 'file';

CREATE INDEX IF NOT EXISTS idx_events_reply
    ON usage_events(reply_id) WHERE reply_id IS NOT NULL;

PRAGMA user_version = 31;

COMMIT;
