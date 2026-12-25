---
title: The store
description: The tables and columns of the database that staxtrace keeps.
---

What staxtrace knows is in one SQLite file, `~/.staxtrace/store.db`. This page says what is
in it, for when you want to ask something that no command answers.

```bash
sqlite3 -readonly ~/.staxtrace/store.db \
  "SELECT day, ROUND(SUM(cost_usd), 2) FROM daily_mart GROUP BY day ORDER BY day DESC LIMIT 7"
```

You can read it while the dashboard runs. Don't write to it: what comes from the logs is not
read a second time, and the summaries are worked out from the rest.

- Times are UTC, as in `2026-12-01T10:00:00.000Z`. A `day` is a day in UTC.
- Costs are US dollars at the vendor's list prices ([how](https://github.com/0bserver07/staxtrace/blob/main/docs/multi-provider.md)).
- `PRAGMA user_version` is the version of the schema, 35 now. `stax` brings an older store up to
  date when it opens it. Columns of `projects`, `sessions`, `messages` and `usage_events` are
  added, not renamed or removed. The summaries can change.

The text search has a file of its own, `search_index.db`.

## What the logs say

### `projects`

One row per agent and folder. Two agents in the same folder are two rows with one `slug`.

| Column | |
| --- | --- |
| `id` | |
| `provider` | the agent: `claude`, `codex`, `gemini`, … |
| `slug` | the folder's path, with `-` for everything but letters and digits |
| `path` | the folder, if the agent keeps it apart from its logs. Mostly NULL |
| `display_name` | |
| `first_seen`, `last_modified` | seconds since 1970 |
| `worktree_of` | for a git worktree, the `slug` of the repository it belongs to |

### `sessions`

| Column | |
| --- | --- |
| `id` | |
| `project_id` | |
| `session_id` | the agent's id for it. For a sub-agent, the name of its log |
| `first_ts`, `last_ts` | |
| `message_count` | lines stored |
| `agent_role` | `sidechain`: a sub-agent. `lead` or `subagent`: a member of a team. NULL: neither |
| `spawned_by_session_id` | the session that started the sub-agent or teammate |
| `spawn_prompt` | what a teammate was told |
| `team_id` | its team, in `agent_teams` |

### `messages`

One row per line of a log. It is a view over one table per month (`messages_202612`, …) and
`messages_unknown`, for lines without a time.

| Column | |
| --- | --- |
| `id` | |
| `session_fk` | `sessions.id` |
| `seq` | where the line is in its log, in bytes. For an agent with a database, its order |
| `timestamp` | |
| `role` | `user`, `assistant`, … |
| `model` | |
| `input_tokens`, `output_tokens`, `cache_create_tokens`, `cache_read_tokens` | as logged. A reply on several lines repeats them, so add up `usage_events` instead |
| `content_text` | what was said. Empty for the result of a tool |
| `tools_json` | the names of the tools it called: `["Read", "Bash"]` |
| `raw_json` | the line |
| `is_sidechain` | 1 in the log of a sub-agent |
| `uuid`, `parent_uuid` | the line, and the one it follows |
| `speed` | `fast` or `standard` |

Ask by session (`WHERE session_fk = …`) where you can. A condition on a table that is joined to
`messages` makes SQLite read every month, and `raw_json` is most of the file.

## What was used

### `usage_events`

One row per message that used tokens. Every cost in staxtrace is a sum over this table.

| Column | |
| --- | --- |
| `id` | |
| `source_message_fk` | `messages.id` |
| `provider`, `project_id` | |
| `session_id` | the session it was for: `sessions.session_id` |
| `agent` | the sub-agent of that session that used it. NULL: the session itself |
| `ts`, `day` | |
| `model`, `speed`, `role` | |
| `input_tokens` | input that is not in the cache |
| `cache_read_tokens` | input read from the cache |
| `cache_create_tokens` | input written to the cache |
| `cache_create_1h_tokens` | the part of it that Claude keeps for an hour |
| `output_tokens` | the reply, reasoning included |
| `reasoning_tokens` | the part of the output that was reasoning, if the agent says so |
| `calls` | 1 for the first row of a reply, 0 for others. The sum is the number of requests |
| `reply_id` | the vendor's id of a reply that is logged on several lines. Each row has only the tokens that the rows before it don't |
| `cost_usd` | |
| `cost_source` | `rate_card`: the list price. `assumed`: the model is not in the list yet, and has the price of the one before it. `estimated`: the agent logs no tokens, and they are guessed from the length of the text. `unknown`: no price, `cost_usd` is 0 |
| `account` | `default` |
| `raw_extras` | what else an agent says about its usage, as JSON |

### `message_tool_mart`

One row per tool call.

| Column | |
| --- | --- |
| `id` | |
| `message_id` | `messages.id` |
| `project_id`, `session_id` | a sub-agent's calls have the session that started it |
| `ts`, `day` | |
| `tool_name` | |
| `call_index` | 0 for the first call of that tool in the message |
| `file_path` | the file it was used on |
| `command` | what a shell was told to run: its first characters |
| `commits` | 1 for a command that makes a git commit |
| `byte_count` | how much was written, or came back |

## Summaries

Worked out from the tables above, and brought up to date after each reading. `mart_watermark`
says how far. `stax etl backfill` works out what is missing.

| Table | One row per | |
| --- | --- | --- |
| `daily_mart` | `day`, `project_id`, `provider`, `model`, `speed` | tokens, requests, sessions, cost |
| `provider_day_mart` | `day`, `provider` | cost, requests, sessions, projects |
| `model_day_mart` | `day`, `model`, `speed` | tokens, requests, sessions, cost |
| `tool_mart` | `day`, `project_id`, `provider`, `tool_name` | calls, and a share of the tokens and cost of the messages that made them |
| `command_day_mart` | `day`, `project_id` | prompts |
| `session_mart` | `session_id` | tokens, requests, cost, main model, with the work of its sub-agents |
| `project_mart` | `project_id` | everything the overview of a project shows |

In these tables `message_count` is the number of requests to the model. `user_message_count` in
`session_mart` is not used.

## The rest

| Table | |
| --- | --- |
| `ingest_log` | how far each log was read |
| `agent_teams` | the teams of Claude Code sessions |
| `captured_events` | what the [hooks](https://github.com/0bserver07/staxtrace/blob/main/docs/hooks.md) recorded, if you installed them |
| `pr_outcomes`, `ci_runs` | pull requests and checks that a webhook reported |
| `commit_session_link` | commits, with the sessions that made them or had a part in them, how sure that is (`confidence`, 0 to 1) and why |
| `commit_outcomes` | what became of each of those commits: its pull request, the commits of the next 30 days that changed the same files, and the one that took it back |
| `static_analysis_findings` | what `stax analyze` found in the files a session changed |
| `session_quality_metrics` | the marks a local model gave a session, with the model and the version of the rubric |
| `session_forks` | what another model answered at a point of a session (`stax fork`), and the tools it asked for |
| `mode_recommendations` | answers of `stax recommend mode`, kept for a day |
| `sync_identity`, `sync_outbox`, `sync_cursors`, `sync_remote_devices` | `stax sync`: this device, and what was sent to and read from others |
| `sync_auto` | `stax sync auto`: how often, and how the last time went. It has a row while that is on |
| `daily_mart_remote`, `provider_day_mart_remote`, `model_day_mart_remote`, `session_mart_remote`, `project_mart_remote` | the summaries of your other devices |
| `price_book`, `discovery_embeddings`, `discovery_telemetry` | written by versions before 1.0 |
