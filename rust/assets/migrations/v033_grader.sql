-- v033: which model graded a session, and what it was asked.
--
-- Marks given for an older rubric stay, but they aren't read any more. Those there
-- were are of the first, and some of them are made up: an answer without marks was
-- stored as fives.

BEGIN;

ALTER TABLE session_quality_metrics ADD COLUMN grader_model TEXT NOT NULL DEFAULT '';
ALTER TABLE session_quality_metrics ADD COLUMN rubric_version INTEGER NOT NULL DEFAULT 1;

PRAGMA user_version = 33;

COMMIT;
