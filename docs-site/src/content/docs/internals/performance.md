---
title: Performance
description: How the store is laid out, and how to query it quickly.
---

# Performance notes

## The store

Everything is in one SQLite database, `~/.staxtrace/store.db`, in WAL mode.

- `messages` is a view over one table per month (`messages_YYYYMM`).
- `usage_events` has one priced row per billable message.
- The summary tables (`daily_mart`, `session_mart`, `project_mart`,
  `provider_day_mart`, `model_day_mart`, `tool_mart`, `command_day_mart`,
  `message_tool_mart`) are refreshed from `usage_events`, each from the last
  event it read, recorded in `mart_watermark`. A refresh replaces the rows of
  the days it touches instead of adding to them, so running one twice changes
  nothing.

## Querying `messages`

`messages` is a view over many tables. SQLite skips the months a query does not
need only when the filter is on the view's own columns.

- Filter on a `messages` column:
  `m.session_fk IN (SELECT id FROM sessions WHERE session_id = ?)`. Joined to
  `sessions` and filtered there instead, the query reads every month first.
- With `ORDER BY`, select the column you sort on, so the months are merged in
  order instead of copied and sorted.
- For the newest row, use `ORDER BY id DESC LIMIT 1`. `MAX(id)` reads every row.
- File paths are in `message_tool_mart.file_path`, one row per tool call, with an
  index. `messages.tools_json` holds tool names only.

Connections open with SQLite's query planner stability guarantee
(`SQLITE_DBCONFIG_ENABLE_QPSG`). Without it, SQLite 3.54 plans a cached
statement again on every use.

## The background watcher

`stax start` runs a watcher beside the dashboard. It reads only the files that
changed, refreshes the summary tables once per batch, and after each cycle waits
ten times as long as the cycle took (at most five minutes), so a session that
writes all day cannot keep it busy. At start it also reads what changed while it
was not running.
