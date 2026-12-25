-- v034: what another model answered at a point of a session (`stax fork`).
--
-- `at_message` is the last message it read, `messages.seq`. `system_prompt` is the
-- one given for it, '' for the usual one. `calls_json` has the tools it asked for.
-- They were not run.

BEGIN;

CREATE TABLE IF NOT EXISTS session_forks (
    id            INTEGER PRIMARY KEY,
    session_id    TEXT NOT NULL,
    at_message    INTEGER NOT NULL,
    model         TEXT NOT NULL,
    system_prompt TEXT NOT NULL,
    reason        TEXT NOT NULL,
    asked_at      TEXT NOT NULL,
    seconds       REAL NOT NULL,
    answer        TEXT NOT NULL,
    calls_json    TEXT NOT NULL,
    input_tokens  INTEGER NOT NULL,
    output_tokens INTEGER NOT NULL,
    shortened     INTEGER NOT NULL,
    cut           INTEGER NOT NULL,
    UNIQUE (session_id, at_message, model, system_prompt)
);

PRAGMA user_version = 34;

COMMIT;
