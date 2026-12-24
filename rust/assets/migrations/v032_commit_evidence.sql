-- v032: which session made a commit, how sure that is, and what became of it.
--
-- The rows there were gave a session every commit of the 24 hours after its start,
-- whoever made it. They go. `stax-etl/src/ingest/commits.rs` links the sessions
-- again, by what they ran and what they edited.

BEGIN;

DROP TABLE IF EXISTS commit_session_link;

CREATE TABLE commit_session_link (
    id              INTEGER PRIMARY KEY,
    session_id      TEXT    NOT NULL,
    commit_sha      TEXT    NOT NULL,
    repo_slug       TEXT    NOT NULL,
    committed_at    TEXT    NOT NULL,
    link_type       TEXT    NOT NULL,   -- 'authored', 'co-authored' or 'inferred-by-touch'
    confidence      REAL    NOT NULL,   -- 0 to 1
    evidence_json   TEXT    NOT NULL,
    established_ts  TEXT    NOT NULL,
    UNIQUE (session_id, commit_sha)
);

CREATE INDEX IF NOT EXISTS idx_commit_session_sha
    ON commit_session_link(commit_sha);

CREATE INDEX IF NOT EXISTS idx_commit_session_repo
    ON commit_session_link(repo_slug, committed_at);

-- One row for each commit that has a session.
CREATE TABLE IF NOT EXISTS commit_outcomes (
    repo_slug       TEXT    NOT NULL,
    commit_sha      TEXT    NOT NULL,
    subject         TEXT    NOT NULL,
    committed_at    TEXT    NOT NULL,
    files           INTEGER NOT NULL,
    pr_number       INTEGER,            -- the pull request it came in with
    later_json      TEXT    NOT NULL,   -- commits of the next 30 days that changed a file of it
    last_later_at   TEXT,
    reverted_by     TEXT,
    reverted_at     TEXT,
    PRIMARY KEY (repo_slug, commit_sha)
);

CREATE INDEX IF NOT EXISTS idx_commit_outcomes_sha
    ON commit_outcomes(commit_sha);

-- 1 for a command that makes a commit. The calls on record are looked at again.
ALTER TABLE message_tool_mart ADD COLUMN commits INTEGER NOT NULL DEFAULT 0;

CREATE INDEX IF NOT EXISTS idx_message_tool_mart_commits
    ON message_tool_mart(day) WHERE commits = 1;

DELETE FROM mart_watermark WHERE mart_name = 'message_tool';

PRAGMA user_version = 32;

COMMIT;
