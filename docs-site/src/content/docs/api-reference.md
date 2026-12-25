---
title: HTTP API reference
description: Every endpoint of the dashboard's API, with a real answer.
---

The dashboard reads everything through this API, and so can your scripts. `stax start`
serves it, on `http://127.0.0.1:8081` unless you changed the port.

```sh
curl -s http://127.0.0.1:8081/api/global-stats
```

The answers in this page come from a real server with invented sessions. They are
shortened: a list shows its first entry, and long texts are cut.

## Before you start

**Access.** Only this machine can reach the server. If you
[opened it to the network](/staxtrace/cli-reference/#stax-start), send the token that lies in
`~/.staxtrace/access-token`; without it every request gets a `401`:

```sh
curl -s -H "Authorization: Bearer $TOKEN" http://box.local:8081/api/projects
```

A web page of another site can't change anything: a `POST`, `PUT` or `DELETE` that a
browser sends from there gets a `403`, and so does a request for a host name that isn't
in `STAX_ALLOWED_HOSTS`.

**Projects.** A project is named after its folder, with a `-` for everything but letters
and digits: `/Users/anna/code/shop` is `-Users-anna-code-shop`. `GET /api/projects` lists
the names. Many endpoints answer for one project, and there are two ways to say which:

- choose it once with [`POST /api/project-by-dir`](#post-apiproject-by-dir). The server
  keeps one choice for everybody, so an open dashboard follows it;
- add `log_path` to a single request, with the project's name or its `log_path` from the
  list. The endpoints that take it say so.

**Parameters.** To give a filter several values, repeat it: `?provider=claude&provider=codex`.
Agents are named as in `GET /api/providers`. A `period` ends now: `today`, `week` or `7days`,
`month` (since the first of this month), `30days` and `all`. Not every endpoint takes all of
them; a wrong one gets a `400` that lists the right ones.

**Times** are UTC. Endpoints that take `timezone_offset` (minutes east of UTC, `120` for
Berlin in summer) group by your days instead.

**Costs** are in US dollars, at the list price that the model had on that day; see
[how costs are worked out](/staxtrace/cli-reference/#how-costs-are-worked-out). Answers with a cost
carry the block `"currency": {"code": "USD", "symbol": "$", "rate_from_usd": 1.0, "warning": null}`,
which always says the same.

**Tokens** are counted as `input`, `output`, `cache_creation` (written to the prompt cache)
and `cache_read`.

**Errors.** A `400` or `404` has the reason in `detail`, a `422` a list with the parameter at
fault, and a `500` mostly in `error`:

```json
{"detail": "Invalid period 'never'. Valid: today, week, month, all, 7days, 30days"}
```

```json
{"detail": [{"type": "int_parsing", "loc": ["query", "page"], "msg": "Input should be a valid integer, unable to parse string as an integer", "input": "x"}]}
```

The API belongs to the dashboard and changes with it. For output that stays the same
between versions, use the `--json` of the [memory commands](/staxtrace/cli-reference/#memory).

## All endpoints

| | | |
| --- | --- | --- |
| GET | [`/api/projects`](#get-apiprojects) | All projects, newest first |
| GET | [`/api/recent-projects`](#get-apirecent-projects) | The same list, only names and times |
| GET | [`/api/providers`](#get-apiproviders) | The agents with sessions in the store |
| GET | [`/api/global-stats`](#get-apiglobal-stats) | Totals of all projects, by day and by model |
| GET | [`/api/project`](#get-apiproject) | The project that is chosen now |
| POST | [`/api/project-by-dir`](#post-apiproject-by-dir) | Choose a project by its name |
| POST | [`/api/project`](#post-apiproject) | Choose a project by its folder |
| GET | [`/api/dashboard-data`](#get-apidashboard-data) | What the Overview tab shows |
| GET | [`/api/stats`](#get-apistats) | The same in more detail, worked out from the messages |
| GET | [`/api/messages`](#get-apimessages) | The messages, oldest first |
| GET | [`/api/messages/summary`](#get-apimessagessummary) | How many messages there are, by kind and model |
| POST | [`/api/refresh`](#post-apirefresh) | Look for new sessions now |
| GET | [`/api/cost-data`](#get-apicost-data) | Everything the Cost tab shows for one project |
| GET | [`/api/cost-data/by-provider`](#get-apicost-databy-provider) | Cost per agent |
| GET | [`/api/cost-data/by-model`](#get-apicost-databy-model) | Cost per model and day |
| GET | [`/api/commands`](#get-apicommands) | The prompts, with what each one cost |
| GET | [`/api/commands/daily`](#get-apicommandsdaily) | Prompts per day |
| GET | [`/api/tool-distribution`](#get-apitool-distribution) | How many prompts used how many tools |
| GET | [`/api/interaction/{interaction_id}`](#get-apiinteractioninteraction_id) | One prompt with everything that followed |
| GET | [`/api/jsonl-files`](#get-apijsonl-files) | The sessions of a project |
| GET | [`/api/jsonl-content`](#get-apijsonl-content) | One session as the agent logged it |
| GET | [`/api/sessions/compare`](#get-apisessionscompare) | Two sessions side by side |
| GET | [`/api/context-replay/{session_id}`](#get-apicontext-replaysession_id) | How a session's context grew |
| GET | [`/api/playback/{session_id}`](#get-apiplaybacksession_id) | What a session did, tool call by tool call |
| GET | [`/api/playback/project/{project_slug}`](#get-apiplaybackprojectproject_slug) | The same for all sessions of a project |
| GET | [`/api/playback/{session_id}/fs`](#get-apiplaybacksession_idfs) | The files as they were at one moment |
| POST | [`/api/playback/{session_id}/fork`](#post-apiplaybacksession_idfork) | What another model would have done at one point |
| GET | [`/api/playback/{session_id}/forks`](#get-apiplaybacksession_idforks) | The answers other models gave |
| GET | [`/api/agent-teams`](#get-apiagent-teams) | Sessions that started sub-agents |
| GET | [`/api/agent-teams/{session_id}`](#get-apiagent-teamssession_id) | One session and its sub-agents |
| GET | [`/api/agent-teams/{session_id}/agent/{agent_session_id}`](#get-apiagent-teamssession_idagentagent_session_id) | The transcript of one sub-agent |
| GET | [`/api/search`](#get-apisearch) | Search the messages of all projects |
| GET | [`/api/search/stats`](#get-apisearchstats) | What the search index holds |
| POST | [`/api/search/reindex`](#post-apisearchreindex) | Build the search index again |
| GET | [`/api/qa`](#get-apiqa) | Search the pairs |
| GET | [`/api/qa/{qa_id}`](#get-apiqaqa_id) | One pair |
| GET | [`/api/qa/stats`](#get-apiqastats) | How many pairs there are |
| POST | [`/api/qa/reindex`](#post-apiqareindex) | Collect the pairs again |
| GET | [`/api/tags`](#get-apitags) | All tags |
| GET | [`/api/tags/browse/{tag}`](#get-apitagsbrowsetag) | The sessions with a tag |
| GET | [`/api/tags/session/{session_id}`](#get-apitagssessionsession_id) | The tags of a session |
| POST | [`/api/tags/session/{session_id}`](#post-apitagssessionsession_id) | Add a tag of your own |
| DELETE | [`/api/tags/session/{session_id}/{tag}`](#delete-apitagssessionsession_idtag) | Remove a tag of your own |
| POST | [`/api/tags/reindex`](#post-apitagsreindex) | Find the tags again |
| GET | [`/api/bookmarks`](#get-apibookmarks) | All bookmarks |
| POST | [`/api/bookmarks`](#post-apibookmarks) | Add a bookmark |
| PUT | [`/api/bookmarks/{bookmark_id}`](#put-apibookmarksbookmark_id) | Change a bookmark |
| DELETE | [`/api/bookmarks/{bookmark_id}`](#delete-apibookmarksbookmark_id) | Delete a bookmark |
| POST | [`/api/bookmarks/toggle`](#post-apibookmarkstoggle) | Add a bookmark, or remove it if it is there |
| GET | [`/api/bookmarks/session/{session_id}`](#get-apibookmarkssessionsession_id) | The bookmarks of a session |
| GET | [`/api/compare`](#get-apicompare) | Models side by side |
| GET | [`/api/yield`](#get-apiyield) | What became of the sessions: kept, reverted or abandoned |
| GET | [`/api/attribution/commit/{sha}`](#get-apiattributioncommitsha) | Which session made a commit, and what became of it |
| GET | [`/api/attribution/session/{id}`](#get-apiattributionsessionid) | The commits of a session, and what became of them |
| GET | [`/api/optimize`](#get-apioptimize) | Where tokens were wasted |
| GET | [`/api/optimize/prescriptions`](#get-apioptimizeprescriptions) | Cheaper models for the same work, and a shorter CLAUDE.md |
| POST | [`/api/optimize/claudemd-preview`](#post-apioptimizeclaudemd-preview) | What a CLAUDE.md would look like without its dead weight |
| GET | [`/api/forks`](#get-apiforks) | Sub-agents and abandoned branches |
| GET | [`/api/whatif`](#get-apiwhatif) | What the same tokens would have cost elsewhere |
| GET | [`/api/benchmark`](#get-apibenchmark) | Which model did best on your own work |
| GET | [`/api/benchmark/recommend`](#get-apibenchmarkrecommend) | Which model to take for a task |
| GET | [`/api/patterns`](#get-apipatterns) | Errors, commands and files that keep coming back |
| POST | [`/api/patterns/dismiss`](#post-apipatternsdismiss) | Don't warn the agent about something |
| POST | [`/api/patterns/restore`](#post-apipatternsrestore) | Warn about everything again |
| GET | [`/api/worktrees`](#get-apiworktrees) | Git worktrees the agents worked in |
| POST | [`/api/worktrees/attribute`](#post-apiworktreesattribute) | Count old worktrees for their project |
| GET | [`/api/context-budget`](#get-apicontext-budget) | How many tokens a Claude Code session starts with |
| GET | [`/api/plan`](#get-apiplan) | Your subscription against what you used |
| GET | [`/api/budgets`](#get-apibudgets) | Your spending limits and how close you are |
| PUT | [`/api/budgets`](#put-apibudgets) | Set the limits |
| DELETE | [`/api/budgets`](#delete-apibudgets) | Remove both limits |
| GET | [`/api/export`](#get-apiexport) | Download the usage as CSV or JSON |
| GET | [`/api/static-analysis/session/{session_id}`](#get-apistatic-analysissessionsession_id) | How a session changed the code's complexity, lint and types |
| GET | [`/api/grades/session/{id}`](#get-apigradessessionid) | The marks a local model gave a session |
| POST | [`/api/grades/session/{id}`](#post-apigradessessionid) | Have a local model grade a session |
| GET | [`/api/grades/recent`](#get-apigradesrecent) | The sessions graded last |
| GET | [`/api/live/stats`](#get-apilivestats) | What is being spent right now |
| GET | [`/api/live/stream`](#get-apilivestream) | The same as a stream of events |
| GET | [`/api/health`](#get-apihealth) | Is the server up |
| GET | [`/api/etl/status`](#get-apietlstatus) | Is the store up to date |
| POST | [`/api/etl/backfill`](#post-apietlbackfill) | Work out the stored totals again |
| GET | [`/api/cfg`](#get-apicfg) | All settings |
| GET | [`/api/cfg/currencies`](#get-apicfgcurrencies) | The currencies: US dollars |
| POST | [`/api/cfg/currency`](#post-apicfgcurrency) | Choose the currency |
| GET | [`/api/cfg/model-aliases`](#get-apicfgmodel-aliases) | Names that a proxy gives to models |
| POST | [`/api/cfg/model-aliases`](#post-apicfgmodel-aliases) | Add a name |
| DELETE | [`/api/cfg/model-aliases`](#delete-apicfgmodel-aliases) | Remove a name |
| GET | [`/api/pricing`](#get-apipricing) | The price of every model, per token |
| GET | [`/api/pricing/doctor`](#get-apipricingdoctor) | Which of your models have no price |
| GET | [`/api/sync/status`](#get-apisyncstatus) | Whether this machine shares its totals, and with whom |
| GET | [`/api/sync/overview`](#get-apisyncoverview) | Totals of all your machines |
| GET | [`/api/meta-agent/tools`](#get-apimeta-agenttools) | What the chat can look up |
| POST | [`/api/meta-agent/chat`](#post-apimeta-agentchat) | Ask about your sessions |
| GET | [`/ollama-api/{path}`](#get-ollama-apipath) | Your Ollama, for the chat's list of models |
| POST | [`/api/webhooks/github`](#post-apiwebhooksgithub) | Pull requests and workflow runs of GitHub |
| POST | [`/api/webhooks/gitlab`](#post-apiwebhooksgitlab) | Merge requests and pipelines of GitLab |
| POST | [`/api/webhooks/ci`](#post-apiwebhooksci) | Runs of any other CI |

## Projects

### GET /api/projects

All projects, newest first.

| Parameter | Default | |
| --- | --- | --- |
| `include_stats` | `false` | adds the totals in `stats` |
| `provider` | all | only projects this agent worked in; can be repeated |
| `sort_by` | `last_modified` | or `first_seen`, `size`, `name` |
| `limit`, `offset` | `500`, `0` | at most 1000 at a time |
| `include_worktrees` | `false` | lists git worktrees one by one instead of counting them for their project |

```json
{
  "projects": [
    {
      "dir_name": "-Users-anna-work-reports",
      "log_path": "",
      "file_count": 11,
      "total_size_mb": 0.0,
      "last_modified": 1798050726.39,
      "first_seen": 1798050726.29,
      "display_name": "-Users-anna-work-reports",
      "url_slug": "-Users-anna-work-reports",
      "stats": {
        "total_input_tokens": 100619,
        "total_output_tokens": 385520,
        "total_cache_read": 32872944,
        "total_cache_write": 1148936,
        "total_commands": 80,
        "avg_steps_per_command": 4.75,
        "first_message_date": "2026-10-09T18:34:04.868Z",
        "last_message_date": "2026-12-19T19:56:20.264Z",
        "total_cost": 8.1851
      },
      "provider": "qwen",
      "providers": ["claude"]
    }
  ],
  "total_count": 6,
  "limit": 1,
  "offset": 0,
  "has_more": true,
  "currency": {"code": "USD", "symbol": "$", "rate_from_usd": 1.0, "warning": null}
}
```

`dir_name` is the project's name. `providers` are the agents that worked in it. `log_path`
is empty when the logs lie somewhere else than in Claude Code's folder, and `stats` is
`null` without `include_stats`. `first_seen` and `last_modified` are seconds since 1970.

### GET /api/recent-projects

The same list, only names and times.

```json
{
  "projects": [
    {
      "dir_name": "-Users-anna-work-reports",
      "log_path": "",
      "last_modified": 1798050726.39,
      "file_count": 0
    }
  ]
}
```

### GET /api/providers

The agents with sessions in the store.

```json
{"providers": [{"provider": "claude", "project_count": 6, "session_count": 52}]}
```

### GET /api/global-stats

Totals of all projects, by day and by model.

```json
{
  "first_use_date": "2026-10-01",
  "last_use_date": "2026-12-23",
  "daily_token_usage": [{"date": "2026-10-01", "input": 1680, "output": 73989}],
  "daily_costs": [{"date": "2026-10-01", "cost": 0.4651, "by_model": {"claude-haiku-5-5": 0.4651}}],
  "models": {"claude-haiku-5-5": {"count": 502, "cost": 2.7845}},
  "total_cache_read_tokens": 180070162,
  "total_cache_write_tokens": 6661745,
  "currency": {"code": "USD", "symbol": "$", "rate_from_usd": 1.0, "warning": null},
  "config": {"max_date_range_days": 30}
}
```

### GET /api/project

The project that is chosen now.

```json
{
  "status": "active",
  "project_path": "Users/anna/code/shop",
  "log_path": "/Users/anna/.claude/projects/-Users-anna-code-shop",
  "log_dir_name": "-Users-anna-code-shop"
}
```

If none is, the answer is `{"status": "no_project", "message": "No project selected"}`.

### POST /api/project-by-dir

Choose a project by its name.

```json
{
  "status": "success",
  "project_path": "Users/anna/code/shop",
  "log_path": "/Users/anna/.claude/projects/-Users-anna-code-shop",
  "log_dir_name": "-Users-anna-code-shop",
  "message": "Now analyzing logs from: -Users-anna-code-shop"
}
```

`404` if the store has no such project.

### POST /api/project

Choose a project by its folder.

Finds only projects that Claude Code worked in. For all others use
[`/api/project-by-dir`](#post-apiproject-by-dir).

```json
{"project_path": "/Users/anna/code/shop"}
```

`400` if the folder doesn't exist, `404` if Claude Code has no logs of it.

## The chosen project

These answer for the project that was chosen with
[`POST /api/project-by-dir`](#post-apiproject-by-dir), and with a `400` if there is none.

### GET /api/dashboard-data

What the Overview tab shows.

Read from stored totals, so it answers at once whatever the size of the project.

| Parameter | Default | |
| --- | --- | --- |
| `provider`, `model` | all | can be repeated |
| `timezone_offset` | `0` | |

```json
{
  "statistics": {
    "overview": {
      "total_tokens": {
        "input": 179653,
        "output": 854909,
        "cache_read": 70818399,
        "cache_creation": 2495673
      },
      "total_cost": 37.2911,
      "date_range": {"start": "2026-10-01T18:33:33.266Z", "end": "2026-12-23T15:17:12.458Z"},
      "total_messages": 825,
      "total_sessions": 20,
      "message_types": {"user": 821, "assistant": 825, "tool_use": 679, "tool_result": 679}
    },
    "tools": {"usage_counts": {"Agent": 4, "Bash": 262}},
    "sessions": {"count": 20},
    "daily_stats": {
      "2026-10-01": {
        "messages": 74,
        "sessions": 1,
        "tokens": {"input": 1680, "output": 73989, "cache_creation": 202875, "cache_read": 7154267},
        "cost": {
          "total": 0.4651,
          "by_model": {
            "claude-haiku-5-5": {
              "input_cost": 0.0005234,
              "output_cost": 0.1153,
              "cache_creation_cost": 0.1264,
              "cache_read_cost": 0.2229,
              "total_cost": 0.4651
            }
          }
        }
      }
    },
    "errors": {"total": 55, "rate": 0.03333, "by_category": {"Other": 55}},
    "models": {
      "claude-haiku-5-5": {
        "count": 126,
        "cost": 0.7684,
        "input_tokens": 2762,
        "output_tokens": 119831,
        "cache_creation_tokens": 373222,
        "cache_read_tokens": 11945050
      }
    },
    "user_interactions": {
      "user_commands_analyzed": 142,
      "commands_followed_by_interruption": 0,
      "total_tools_used": 679,
      "total_assistant_steps": 825,
      "interruption_rate": 0.0,
      "avg_tools_per_command": 4.78,
      "avg_steps_per_command": 5.81
    },
    "cache": {
      "total_created": 2495673,
      "total_read": 70818399,
      "tokens_saved": 68322726,
      "cost_saved_base_units": 215929327.91,
      "break_even_achieved": true,
      "hit_rate": 96.4
    }
  },
  "providers": ["claude"],
  "is_reindexing": false,
  "config": {"messages_initial_load": 500, "max_date_range_days": 30},
  "currency": {"code": "USD", "symbol": "$", "rate_from_usd": 1.0, "warning": null}
}
```

With a filter, `filtered` says which one. `errors.rate` is a share (`0.03` is 3%), and the
rates in `user_interactions` and `cache.hit_rate` are percentages. `is_reindexing` is `true`
while a refresh runs.

### GET /api/stats

The same in more detail, worked out from the messages.

| Parameter | Default | |
| --- | --- | --- |
| `include` | all | only these blocks; can be repeated |
| `days` | `90` | how many days `daily_stats` goes back; `0` for all |
| `details` | `false` | adds the longest lists |
| `provider` | all | can be repeated |
| `timezone_offset` | `0` | |

```json
{
  "overview": {
    "project_name": "shop",
    "log_dir_name": "-Users-anna-code-shop",
    "project_path": "/Users/anna/.claude/projects/-Users-anna-code-shop",
    "total_messages": 1650,
    "date_range": {"start": "2026-10-01T18:32:45.694Z", "end": "2026-12-23T15:17:12.458Z"},
    "sessions": 20,
    "message_types": {"user": 821, "assistant": 825, "task": 4},
    "total_tokens": {
      "input": 179653,
      "output": 854909,
      "cache_creation": 2495673,
      "cache_read": 70818399
    },
    "total_cost": 37.2911
  },
  "sessions": {
    "count": 20,
    "average_duration_seconds": 3259.0791,
    "average_messages": 82.5,
    "sessions_with_errors": 15
  },
  "cache": {
    "total_created": 2495673,
    "total_read": 70818399,
    "hit_rate": 96.4,
    "efficiency": 100,
    "tokens_saved": 68322726,
    "cost_saved_base_units": 219307653.55,
    "break_even_achieved": true,
    "cache_roi": 2737.6
  },
  "currency": {"code": "USD", "symbol": "$", "rate_from_usd": 1.0, "warning": null}
}
```

The other blocks: `tools`, `daily_stats`, `hourly_pattern`, `errors`, `models`,
`user_interactions`, and those of [`/api/cost-data`](#get-apicost-data).

### GET /api/messages

The messages, oldest first.

| Parameter | Default | |
| --- | --- | --- |
| `page`, `per_page` | `1`, `100` | at most 500 at a time |
| `provider`, `model` | all | can be repeated |

```json
{
  "messages": [
    {
      "session_id": "00000000-0000-4000-8000-000000000001",
      "type": "user",
      "timestamp": "2026-10-01T18:32:45.694Z",
      "model": "N/A",
      "content": "The cart total ignores the discount",
      "tools": [],
      "tokens": {"input": 0, "output": 0, "cache_creation": 0, "cache_read": 0},
      "cwd": "/Users/anna/code/shop",
      "uuid": "00000000-0000-4000-8000-000000000002",
      "parent_uuid": null,
      "is_sidechain": false,
      "has_tool_result": false,
      "error": false,
      "is_interruption": false,
      "message_id": ""
    }
  ],
  "total": 1650,
  "page": 1,
  "per_page": 1,
  "total_pages": 1650,
  "start_index": 0,
  "end_index": 1
}
```

`type` is `user`, `assistant`, or `task` for what a sub-agent was told. The result of a tool
is a `user` message with `has_tool_result`. A message that no model wrote has the model `N/A`.

### GET /api/messages/summary

How many messages there are, by kind and model.

```json
{
  "total": 1650,
  "by_type": {"user": 821, "assistant": 825},
  "by_model": {"N/A": 825},
  "total_tokens": 1034562,
  "total_sessions": 20
}
```

### POST /api/refresh

Look for new sessions now.

Needed only when nothing follows the logs, as with `stax start --no-watcher`. The body is `{}`.

```json
{
  "status": "success",
  "message": "No changes detected - using cached data",
  "files_changed": false,
  "message_count": 0,
  "refresh_time_ms": 488
}
```

## Costs

All of these take `log_path`.

### GET /api/cost-data

Everything the Cost tab shows for one project.

| Parameter | Default | |
| --- | --- | --- |
| `log_path` | the chosen project | |
| `range` | `all` | or `7d`, `30d`, for the costs per tool |
| `model` | all | can be repeated |
| `timezone_offset` | `0` | |

```json
{
  "session_costs": [
    {
      "session_id": "00000000-0000-4000-8000-000000000003",
      "started_at": "2026-12-23T08:56:37.944Z",
      "ended_at": "2026-12-23T10:45:26.471Z",
      "duration_s": 6528.527,
      "cost": 4.5672,
      "tokens": {"input": 1677, "output": 80301, "cache_creation": 230793, "cache_read": 9002367},
      "messages": 162,
      "commands": 12,
      "errors": 7,
      "first_prompt_preview": "Write down why we don't cache the checkout",
      "models_used": ["claude-opus-5-6"]
    }
  ],
  "command_costs": [
    {
      "interaction_id": "8b773edb956a360a",
      "session_id": "00000000-0000-4000-8000-000000000004",
      "timestamp": "2026-11-09T18:33:10.922Z",
      "prompt_preview": "Two people can buy the last one of something",
      "cost": 1.0957,
      "tokens": {"input": 523, "output": 23288, "cache_creation": 105106, "cache_read": 511501},
      "tools_used": 14,
      "steps": 22,
      "models_used": ["claude-opus-5-6"],
      "had_error": true
    }
  ],
  "tool_costs": {
    "Agent": {
      "calls": 4,
      "calls_total": 4,
      "input_tokens": 117,
      "output_tokens": 2552,
      "cache_read_tokens": 38850,
      "cache_creation_tokens": 36889,
      "cost": 0.2437
    },
    "Bash": {
      "calls": 262,
      "calls_total": 262,
      "input_tokens": 121866,
      "output_tokens": 263591,
      "cache_read_tokens": 22903100,
      "cache_creation_tokens": 628059,
      "cost": 11.3365
    }
  },
  "token_composition": {
    "daily": {
      "2026-10-01": {"input": 1680, "output": 73989, "cache_read": 7154267, "cache_creation": 202875}
    },
    "totals": {"input": 179653, "output": 854909, "cache_read": 70818399, "cache_creation": 2495673},
    "per_session": {
      "00000000-0000-4000-8000-000000000001": {
        "input": 1680,
        "output": 73989,
        "cache_creation": 202875,
        "cache_read": 7154267
      }
    }
  },
  "outliers": {
    "high_tool_commands": [],
    "high_step_commands": [
      {
        "interaction_id": "8b773edb956a360a",
        "session_id": "00000000-0000-4000-8000-000000000004",
        "timestamp": "2026-11-09T18:33:10.922Z",
        "prompt_preview": "Two people can buy the last one of something",
        "tool_count": 14,
        "step_count": 22,
        "cost": 1.0957
      }
    ]
  },
  "retry_signals": [
    {
      "interaction_id": "b0230cc70126954e",
      "session_id": "00000000-0000-4000-8000-000000000001",
      "timestamp": "2026-10-01T18:32:45.694Z",
      "tool": "Bash",
      "consecutive_failures": 1,
      "total_invocations": 2,
      "estimated_wasted_tokens": 658,
      "estimated_wasted_cost": 0.000329
    }
  ],
  "session_efficiency": [
    {
      "session_id": "00000000-0000-4000-8000-000000000001",
      "search_ratio": 0.1311,
      "edit_ratio": 0.2295,
      "read_ratio": 0.2131,
      "bash_ratio": 0.4262,
      "idle_gap_total_s": 4976.491,
      "idle_gap_max_s": 71.862,
      "classification": "idle-heavy"
    }
  ],
  "error_cost": {
    "total_errors": 55,
    "estimated_retry_tokens": 56462,
    "estimated_retry_cost": 0.8641,
    "errors_by_tool": {"Bash": 55},
    "top_error_commands": [
      {
        "interaction_id": "5babcf5c68f44032",
        "session_id": "00000000-0000-4000-8000-000000000001",
        "timestamp": "2026-10-01T19:15:44.865Z",
        "prompt_preview": "The product page takes three seconds, make it faster",
        "tool_count": 11,
        "step_count": 12,
        "cost": 0.09187,
        "error_count": 2
      }
    ]
  },
  "trends": {
    "current_week": {
      "cost_per_command": 0.269,
      "errors_per_command": 0.4091,
      "tools_per_command": 4.8409,
      "tokens_per_command": 538404.8864,
      "commands": 44,
      "cost": 11.8354
    },
    "prior_week": {
      "cost_per_command": 0.3105,
      "errors_per_command": 0.8182,
      "tools_per_command": 5.5455,
      "tokens_per_command": 541007.0,
      "commands": 11,
      "cost": 3.4151
    },
    "delta_pct": {
      "cost_per_command": -13.3601,
      "errors_per_command": -50.0,
      "tools_per_command": -12.7049,
      "tokens_per_command": -0.481,
      "commands": 33,
      "cost": 246.5597
    }
  },
  "currency": {"code": "USD", "symbol": "$", "rate_from_usd": 1.0, "warning": null},
  "tool_costs_windowed": false
}
```

- `command_costs` has the 50 dearest prompts. `GET /api/commands` pages through all of them.
- `tool_costs` shares the cost of a reply among the tools it used.
- `outliers` are prompts with unusually many tool calls or steps.
- `retry_signals` are tools that failed and were used again in the same prompt.
- `trends` compares the last seven days with the seven before.

### GET /api/cost-data/by-provider

Cost per agent.

`period` is `today`, `week`, `month` (the default) or `all`; `provider` can be repeated.
Without a project it covers the whole store.

```json
{
  "period": "month",
  "rows": [{"provider": "claude", "cost_usd": 15.5883, "message_count": 346, "session_count": 8}],
  "currency": {"code": "USD", "symbol": "$", "rate_from_usd": 1.0, "warning": null}
}
```

### GET /api/cost-data/by-model

Cost per model and day.

`period` as above. Without a project it covers the whole store.

```json
{
  "period": "month",
  "models": [
    {
      "model": "claude-opus-5-6",
      "total_cost": 14.852,
      "daily": [{"date": "2026-12-04", "cost_usd": 1.056, "message_count": 22}]
    }
  ],
  "currency": {"code": "USD", "symbol": "$", "rate_from_usd": 1.0, "warning": null}
}
```

### GET /api/commands

The prompts, with what each one cost.

| Parameter | Default | |
| --- | --- | --- |
| `log_path` | the chosen project | |
| `sort` | `cost` | or `tokens`, `tools`, `steps`, `time` |
| `order` | `desc` | or `asc` |
| `limit`, `offset` | `50`, `0` | at most 500 at a time |
| `provider`, `model` | all | can be repeated |

```json
{
  "commands": [
    {
      "interaction_id": "8b773edb956a360a",
      "session_id": "00000000-0000-4000-8000-000000000004",
      "timestamp": "2026-11-09T18:33:10.922Z",
      "prompt_preview": "Two people can buy the last one of something",
      "cost": 1.0957,
      "tokens": {"input": 523, "output": 23288, "cache_creation": 105106, "cache_read": 511501},
      "tools_used": 14,
      "steps": 22,
      "models_used": ["claude-opus-5-6"],
      "had_error": true
    }
  ],
  "total": 142,
  "offset": 0,
  "limit": 1,
  "currency": {"code": "USD", "symbol": "$", "rate_from_usd": 1.0, "warning": null}
}
```

A prompt is what the user typed, or a slash command that the model answers. Text that a
program or another agent writes in the user's name isn't one. A prompt costs what the replies
to it cost, up to the next prompt of the session. `steps` are the replies, `had_error` says
that a tool failed on the way.

What a session did in which nobody typed anything, such as a teammate's, isn't in this list.
`GET /api/jsonl-files` has it.

### GET /api/commands/daily

Prompts per day.

Without a project it covers the whole store, and `scope` is `global`.

```json
{"daily": [{"date": "2026-10-01", "commands": 13}], "total": 142, "scope": "project"}
```

### GET /api/tool-distribution

How many prompts used how many tools.

Takes `log_path`, `provider`, `model` and `timezone_offset`. The number of tools comes first:

```json
{"tool_count_distribution": {"0": 1, "1": 21, "2": 14, "3": 26}}
```

### GET /api/interaction/{interaction_id}

One prompt with everything that followed.

`interaction_id` comes from `/api/commands` or `/api/cost-data`. Takes `log_path`.

```json
{
  "interaction_id": "8b773edb956a360a",
  "session_id": "00000000-0000-4000-8000-000000000004",
  "start_time": "2026-11-09T18:33:10.922Z",
  "end_time": "2026-11-09T19:02:49.358Z",
  "model": "claude-opus-5-6",
  "tool_count": 14,
  "assistant_steps": 22,
  "is_continuation": false,
  "tools_used": [
    {
      "name": "Read",
      "id": "toolu_3a7caaabae520001",
      "input": {"file_path": "/Users/anna/code/shop/templates/product.html"}
    }
  ],
  "has_task_tool": false,
  "command": {
    "session_id": "00000000-0000-4000-8000-000000000004",
    "kind": "user",
    "timestamp": "2026-11-09T18:33:10.922Z",
    "model": "N/A",
    "content": "Two people can buy the last one of something",
    "tokens": {"input": 0, "output": 0, "cache_creation": 0, "cache_read": 0},
    "tools": [],
    "is_error": false,
    "error_category": null,
    "is_interruption": false,
    "has_tool_result": false,
    "uuid": "00000000-0000-4000-8000-000000000005",
    "parent_uuid": null,
    "is_sidechain": false,
    "message_id": "",
    "cwd": "/Users/anna/code/shop"
  },
  "responses": [
    {
      "session_id": "00000000-0000-4000-8000-000000000004",
      "kind": "assistant",
      "timestamp": "2026-11-09T18:34:34.700Z",
      "model": "claude-opus-5-6",
      "content": "[Tool: Read]",
      "tokens": {"input": 5, "output": 1572, "cache_creation": 15159, "cache_read": 0},
      "tools": [
        {
          "name": "Read",
          "id": "toolu_3a7caaabae520001",
          "input": {"file_path": "/Users/anna/code/shop/templates/product.html"}
        }
      ],
      "is_error": false,
      "error_category": null,
      "is_interruption": false,
      "has_tool_result": false,
      "uuid": "00000000-0000-4000-8000-000000000006",
      "parent_uuid": "00000000-0000-4000-8000-000000000007",
      "is_sidechain": true,
      "message_id": "msg_3a7caaabae5270c41f0001",
      "cwd": "/Users/anna/code/shop"
    }
  ],
  "tool_results": [
    {
      "session_id": "00000000-0000-4000-8000-000000000004",
      "kind": "user",
      "timestamp": "2026-11-09T18:35:31.076Z",
      "model": "N/A",
      "content": "     1\t# product",
      "tokens": {"input": 0, "output": 0, "cache_creation": 0, "cache_read": 0},
      "tools": [],
      "is_error": false,
      "error_category": null,
      "is_interruption": false,
      "has_tool_result": true,
      "uuid": "00000000-0000-4000-8000-000000000008",
      "parent_uuid": "00000000-0000-4000-8000-000000000006",
      "is_sidechain": true,
      "message_id": "",
      "cwd": "/Users/anna/code/shop"
    }
  ]
}
```

`404` if the project has no such prompt.

## Sessions

### GET /api/jsonl-files

The sessions of a project.

`project` is the project's name; without it, the chosen one is taken.

```json
{
  "files": [
    {
      "name": "00000000-0000-4000-8000-000000000001.jsonl",
      "path": "00000000-0000-4000-8000-000000000001.jsonl",
      "created": 1790879565.69,
      "modified": 1790885286.39,
      "size": 0,
      "messages": 148,
      "prompts": 13,
      "replies": 74,
      "input_tokens": 1680,
      "output_tokens": 73989,
      "model": "claude-haiku-5-5",
      "title": "The cart total ignores the discount",
      "tool_calls": 61,
      "estimated_cost": 0.4651,
      "grade": 7.6,
      "provider": "claude"
    }
  ],
  "currency": {"code": "USD", "symbol": "$", "rate_from_usd": 1.0, "warning": null}
}
```

`title` is the first thing that was asked. `replies`, `tool_calls` and `estimated_cost`
include the work of sub-agents.

### GET /api/jsonl-content

One session as the agent logged it.

| Parameter | Default | |
| --- | --- | --- |
| `file` | required | `name` from the list of sessions |
| `project` | the chosen project | |
| `raw_media` | `false` | sends pictures too, instead of a note about their size |

```json
{
  "lines": [
    {
      "parentUuid": null,
      "isSidechain": false,
      "userType": "external",
      "cwd": "/Users/anna/code/shop",
      "sessionId": "00000000-0000-4000-8000-000000000009",
      "version": "2.1.340",
      "gitBranch": "main",
      "type": "user",
      "message": {
        "role": "user",
        "content": "Add vouchers: a code takes ten percent off, once per customer"
      },
      "uuid": "00000000-0000-4000-8000-000000000010",
      "timestamp": "2026-12-23T14:57:15.668Z"
    }
  ],
  "total_lines": 36,
  "metadata": {
    "session_id": "00000000-0000-4000-8000-000000000009",
    "file_size": 0,
    "created": 1798037835.67,
    "modified": 1798039032.46,
    "first_timestamp": "2026-12-23T14:57:15.668Z",
    "last_timestamp": "2026-12-23T15:17:12.458Z",
    "duration_minutes": 19.9465,
    "cwd": "/Users/anna/code/shop"
  }
}
```

### GET /api/sessions/compare

Two sessions side by side.

`a` and `b` are session ids of one project; `log_path` names it. `diff` is `b` minus `a`.

```json
{
  "a": {
    "session_id": "00000000-0000-4000-8000-000000000009",
    "started_at": "2026-12-23T14:57:15.668Z",
    "ended_at": "2026-12-23T15:17:12.458Z",
    "duration_s": 1196.79,
    "cost": 0.9107,
    "tokens": {"input": 356, "output": 20980, "cache_creation": 65675, "cache_read": 806575},
    "messages": 36,
    "commands": 3,
    "errors": 1,
    "first_prompt_preview": "Add vouchers: a code takes ten percent off, once per customer",
    "models_used": ["claude-opus-5-6"]
  },
  "b": {
    "session_id": "00000000-0000-4000-8000-000000000004",
    "started_at": "2026-11-09T18:33:10.922Z",
    "ended_at": "2026-11-09T19:28:50.944Z",
    "duration_s": 3340.022,
    "cost": 2.1349,
    "tokens": {"input": 956, "output": 44851, "cache_creation": 165715, "cache_read": 2027402},
    "messages": 84,
    "commands": 4,
    "errors": 1,
    "first_prompt_preview": "Two people can buy the last one of something",
    "models_used": ["claude-opus-5-6"]
  },
  "diff": {
    "cost": 1.2242,
    "tokens": {"input": 600, "output": 23871, "cache_creation": 100040, "cache_read": 1220827},
    "commands": 1,
    "errors": 0,
    "duration_s": 2143.232
  },
  "currency": {"code": "USD", "symbol": "$", "rate_from_usd": 1.0, "warning": null}
}
```

### GET /api/context-replay/{session_id}

How a session's context grew.

`at` is a message number: only what was there up to then. `project` or `log_path` limits the
search to one project. Tokens are estimated from the length of the text.

```json
{
  "session_id": "00000000-0000-4000-8000-000000000009",
  "at_seq": null,
  "message_count": 36,
  "total_tokens": 690,
  "events": [
    {
      "seq": 0,
      "role": "user",
      "content_preview": "Add vouchers: a code takes ten percent off, once per customer",
      "tokens": 16,
      "cumulative_tokens": 16,
      "tool_calls": []
    }
  ],
  "warnings": []
}
```

This one never fails: for an unknown session the list is empty, and `warnings` says why.

## Playback

### GET /api/playback/{session_id}

What a session did, tool call by tool call.

| Parameter | Default | |
| --- | --- | --- |
| `tool_filter` | all | names of tools, separated by commas: `Edit,Write` |
| `limit` | `1000` | at most 10000 |
| `include_payload` | `true` | the start of each result in `payload_excerpt` |

```json
{
  "session_id": "00000000-0000-4000-8000-000000000009",
  "events": [
    {
      "seq": 0,
      "ts": "2026-12-23T14:57:32.611Z",
      "message_id": 2496,
      "message_seq": 1824,
      "tool_name": "Grep",
      "summary": "Grep total",
      "target_path": "/Users/anna/code/shop",
      "byte_count": 38,
      "success": true,
      "duration_ms": 41892,
      "payload_excerpt": "/Users/anna/code/shop\n⇒ cart.py\ncheckout.py\ntests/test_cart.py",
      "session_id": "00000000-0000-4000-8000-000000000009"
    }
  ],
  "total": 1,
  "truncated": true
}
```

`success` is `null` if the log has no result. `message_seq` is the number of the message in the
session. `truncated` says that `limit` cut the list. `404` for an unknown session.

### GET /api/playback/project/{project_slug}

The same for all sessions of a project.

| Parameter | Default | |
| --- | --- | --- |
| `since` | the beginning | `7d`, `24h`, `90m` or a date |
| `tool_filter` | all | |
| `limit` | `5000` | at most 20000 |
| `include_payload` | `false` | |

The answer has `project_slug` in place of `session_id`, and each event names its session.

### GET /api/playback/{session_id}/fs

The files as they were at one moment.

Puts the files together again from what the session read, wrote and edited up to then.

| Parameter | Default | |
| --- | --- | --- |
| `at` | required | a time, as in `ts` of an event |
| `paths` | all | separated by commas |
| `include_content` | `true` | |

```json
{
  "session_id": "00000000-0000-4000-8000-000000000009",
  "snapshot_ts": "2026-12-23T15:10:00Z",
  "files": {
    "/Users/anna/code/shop/vouchers.py": {
      "byte_count": 472,
      "last_modified_ts": "2026-12-23T15:01:23.235Z",
      "operations_applied": ["Write#0"],
      "reconstruction_complete": true,
      "content": "\"\"\"Vouchers: a code takes a share off the total, once per customer.\"\"\"…"
    }
  },
  "warnings": []
}
```

`reconstruction_complete` is `false` if the session edited a file that it never read or
wrote as a whole. What didn't fit is in `warnings`. A file that earlier sessions broke or
took back also has a `risk` block with the counts.

## Agent teams

### POST /api/playback/{session_id}/fork

Has a model in Ollama answer in place of the session's own, see
[`stax fork session`](/staxtrace/cli-reference/#stax-fork-session). Waits for the answer, which can take
minutes. Closing the connection stops the model.

| Field | Default | |
| --- | --- | --- |
| `at_message` | | the number of the message to go on from. For one the agent wrote, that reply is asked for again |
| `model` | the newest one on this computer | its name in Ollama. One that runs elsewhere is refused |
| `system_prompt` | a short one | what the model is told first |
| `reason` | | a note |
| `context` | `16384` | how many tokens the model may read and write, 2048 or more |
| `again` | `false` | ask even if there is an answer |

```json
{
  "id": 3,
  "session_id": "00000000-0000-4000-8000-000000000009",
  "at_message": 1207,
  "model": "qwen3:8b",
  "system_prompt": "",
  "reason": "",
  "asked_at": "2026-12-24T18:02:11.480213Z",
  "seconds": 12.4,
  "answer": "I'll look at the test before I run it.",
  "calls": [
    {
      "name": "Read",
      "summary": "Read tests/test_cart.py",
      "input": {"file_path": "tests/test_cart.py"}
    }
  ],
  "input_tokens": 9410,
  "output_tokens": 187,
  "shortened": 15,
  "cut": false,
  "session_did": {
    "model": "claude-opus-5-5",
    "first_message": 1824,
    "last_message": 1824,
    "answer": "",
    "calls": [
      {
        "name": "Grep",
        "summary": "Grep total",
        "input": {"pattern": "total", "path": "/Users/anna/code/shop"}
      }
    ]
  }
}
```

`at_message` is the last message the model read. `calls` are the tools it asked for; they were
not run. `shortened` is the number of earlier steps that were shortened to make it fit, and
`cut` says that the answer isn't complete. `session_did` is what the session did at this point,
`null` if it ended there.

`404` for an unknown session, `422` if there is nothing to ask at this message or too much to
read, `503` without Ollama or the model, and `502` if the model gives no answer.

### GET /api/playback/{session_id}/forks

`{"session_id": "…", "forks": […]}`: every such answer for the session, in its order.

### GET /api/agent-teams

Sessions that started sub-agents.

`limit` is `50` unless given, at most 500; `project` is a project's name.

```json
{
  "teams": [
    {
      "session_id": "00000000-0000-4000-8000-000000000011",
      "project_slug": "-Users-anna-code-shop",
      "project_display_name": "-Users-anna-code-shop",
      "team_name": null,
      "title": "Let support cancel an order",
      "first_ts": "2026-12-17T18:32:21.843Z",
      "last_ts": "2026-12-17T19:59:14.427Z",
      "agent_count": 2,
      "sub_agent_message_count": 24,
      "lead_message_count": 124,
      "description": null
    }
  ]
}
```

### GET /api/agent-teams/{session_id}

One session and its sub-agents.

```json
{
  "session_id": "00000000-0000-4000-8000-000000000004",
  "team_name": null,
  "description": null,
  "project_slug": "-Users-anna-code-shop",
  "project_display_name": "-Users-anna-code-shop",
  "lead": {
    "session_id": "00000000-0000-4000-8000-000000000004",
    "agent_id": null,
    "agent_name": "main",
    "agent_type": null,
    "is_lead": true,
    "parent_session_id": null,
    "message_count": 60,
    "first_ts": "2026-11-09T18:33:10.922Z",
    "last_ts": "2026-11-09T19:28:50.944Z",
    "first_user_prompt": "Two people can buy the last one of something",
    "model": "claude-opus-5-6",
    "cost_usd": 1.5656,
    "spawn_prompt": null,
    "agent_role": "lead"
  },
  "agents": [
    {
      "session_id": "agent-ae5270c41f",
      "agent_id": "ae5270c41f",
      "agent_name": "Find who uses the stock",
      "agent_type": "Explore",
      "is_lead": false,
      "parent_session_id": "00000000-0000-4000-8000-000000000004",
      "message_count": 12,
      "first_ts": "2026-11-09T18:33:22.956Z",
      "last_ts": "2026-11-09T18:42:28.792Z",
      "first_user_prompt": null,
      "model": "claude-opus-5-6",
      "cost_usd": 0.2679,
      "spawn_prompt": "Find every place that reads or changes the stock, and say in which ord…",
      "agent_role": "subagent"
    }
  ]
}
```

Here each one has its own cost; everywhere else a sub-agent's work counts for the session
that started it. `agent_role` is `lead`, `teammate` or `subagent`. If an agent's log is
gone, its `message_count` is `0`. `404` for an unknown session.

### GET /api/agent-teams/{session_id}/agent/{agent_session_id}

The transcript of one sub-agent.

```json
{
  "session_id": "00000000-0000-4000-8000-000000000004",
  "agent_session_id": "agent-ae5270c41f",
  "messages": [
    {
      "id": 2533,
      "seq": 0,
      "timestamp": "2026-11-09T18:33:22.956Z",
      "role": "user",
      "model": null,
      "input_tokens": 0,
      "output_tokens": 0,
      "cache_create_tokens": 0,
      "cache_read_tokens": 0,
      "content_text": "Find every place that reads or changes the stock, and say in which ord…",
      "tools_json": "[]",
      "raw_json": "{\"parentUuid\": null, \"isSidechain\": true, \"agentId\": \"ae5270c41f\", \"us…",
      "is_sidechain": true,
      "uuid": "00000000-0000-4000-8000-000000000007",
      "parent_uuid": null,
      "speed": "standard"
    }
  ],
  "message_count": 12
}
```

`404` if one of the two is unknown or they belong to different projects.

## Search

### GET /api/search

Search the messages of all projects.

| Parameter | Default | |
| --- | --- | --- |
| `q` | required | words; all have to occur |
| `project`, `model`, `role` | all | |
| `date_from`, `date_to` | all | `2026-12-01` |
| `page`, `per_page` | `1`, `20` | at most 100 at a time |

```json
{
  "results": [
    {
      "id": 6584,
      "session_id": "00000000-0000-4000-8000-000000000009",
      "project": "-Users-anna-code-shop",
      "role": "user",
      "content": "Add vouchers: a code takes ten percent off, once per customer",
      "timestamp": "2026-12-23T14:57:15.668Z",
      "model": "",
      "tokens_input": 0,
      "tokens_output": 0,
      "snippet": "Add <mark>vouchers</mark>: a code takes ten percent off, once per cust…",
      "relevance": -4.7631
    }
  ],
  "total": 2,
  "page": 1,
  "per_page": 1,
  "total_pages": 2,
  "query": "voucher"
}
```

`relevance` is negative: the lower, the better the match.

### GET /api/search/stats

What the search index holds.

```json
{
  "total_messages": 871,
  "total_projects": 6,
  "models": ["claude-haiku-5-5"],
  "indexed_projects": [{"project": "-Users-anna-code-blog", "message_count": 69}]
}
```

### POST /api/search/reindex

Build the search index again.

The index grows with every new message. This builds it from the start, for when it is
damaged. It has no body.

```json
{"projects_indexed": 6, "total_messages_indexed": 871, "elapsed_ms": 52.03}
```

## Questions and answers

Pairs of a question you typed and what the agent said until the next one. They aren't
collected on their own: `POST /api/qa/reindex` does it.

### GET /api/qa

Search the pairs.

| Parameter | Default | |
| --- | --- | --- |
| `search` | everything | words; the answer then has `question_snippet` and `answer_snippet` |
| `project` | all | |
| `date_from`, `date_to` | all | `2026-12-01` |
| `resolution_status` | all | `resolved`, `looped`, `abandoned` or `open` |
| `page`, `per_page` | `1`, `20` | at most 100 at a time |

```json
{
  "results": [
    {
      "id": "81ee60a426a254e9",
      "session_id": "00000000-0000-4000-8000-000000000012",
      "project": "-Users-anna-code-shop",
      "question_text": "Explain how checkout works, I haven't touched it since spring",
      "answer_text": "Checkout reserves the stock, asks for the payment, and only then write…",
      "code_snippets": [],
      "tools_used": ["Bash"],
      "timestamp": "2026-12-19T04:11:40.511Z",
      "model": "gpt-5.5",
      "num_attempts": 1,
      "resolution_status": "open",
      "loop_count": 0,
      "question_snippet": "Explain how checkout works, I haven't touched it since spring",
      "answer_snippet": "Checkout reserves the <mark>stock</mark>, asks for the payment, and on…"
    }
  ],
  "total": 4,
  "page": 1,
  "per_page": 1,
  "total_pages": 4
}
```

`resolved` means that the answer holds code, `looped` that you had to ask again at least
twice, and `abandoned` that the session ended there.

### GET /api/qa/{qa_id}

One pair.

The same fields without the snippets. `404` for an unknown id.

### GET /api/qa/stats

How many pairs there are.

```json
{
  "total_pairs": 123,
  "by_project": [{"project": "-Users-anna-code-shop", "count": 47}],
  "by_date": [{"date": "2026-12-23", "count": 4}],
  "indexed_projects": [
    {"project": "-Users-anna-code-blog", "indexed_at": "2026-12-23T20:14:33+00:00", "qa_count": 8}
  ],
  "with_code_snippets": 0
}
```

### POST /api/qa/reindex

Collect the pairs again.

```json
{"projects_indexed": 6, "total_qa_indexed": 123, "elapsed_ms": 31.02}
```

## Tags

Tags say what a session was about: `topic`, `language`, `framework`, `tool` and `intent`
are found by `POST /api/tags/reindex`, `custom` ones are your own.

### GET /api/tags

All tags.

```json
{"tags": [{"name": "Bash", "count": 55, "category": "tool", "color": "#718096"}], "total_sessions": 61}
```

### GET /api/tags/browse/{tag}

The sessions with a tag.

```json
{
  "tag": "python",
  "sessions": [{"session_id": "00000000-0000-4000-8000-000000000001", "source": ["auto"]}],
  "count": 25
}
```

### GET /api/tags/session/{session_id}

The tags of a session.

```json
{
  "session_id": "00000000-0000-4000-8000-000000000009",
  "auto": ["Bash"],
  "manual": [],
  "all": ["Bash"],
  "metadata": {
    "Bash": {"color": "#718096", "category": "tool"},
    "Edit": {"color": "#718096", "category": "tool"},
    "Grep": {"color": "#718096", "category": "tool"},
    "Read": {"color": "#718096", "category": "tool"},
    "Write": {"color": "#718096", "category": "tool"},
    "intent:build": {"color": "#10b981", "category": "intent"},
    "python": {"color": "#3572A5", "category": "language"}
  }
}
```

### POST /api/tags/session/{session_id}

Add a tag of your own.

The body is `{"tag": "vouchers"}`; the name is stored in lower case. Answers with the tags
of the session.

### DELETE /api/tags/session/{session_id}/{tag}

Remove a tag of your own.

Answers with the tags of the session.

### POST /api/tags/reindex

Find the tags again.

Tags of your own stay.

```json
{"total_sessions_tagged": 61, "total_tags_assigned": 415, "elapsed_ms": 20.04}
```

## Bookmarks

### GET /api/bookmarks

All bookmarks.

`tag` keeps those with a tag; `sort_by` is a field, `created_at` unless given.

```json
{
  "bookmarks": [
    {
      "id": "00000000-0000-4000-8000-000000000013",
      "session_id": "00000000-0000-4000-8000-000000000009",
      "message_index": 4,
      "title": "Vouchers",
      "notes": "",
      "tags": ["shop"],
      "created_at": "2026-12-23T20:14:33+00:00",
      "updated_at": "2026-12-23T20:14:33+00:00",
      "session_first_ts": "2026-12-23T14:57:15.668Z",
      "session_last_ts": "2026-12-23T15:17:12.458Z",
      "session_message_count": 36
    }
  ]
}
```

### POST /api/bookmarks

Add a bookmark.

Only `session_id` is required. `message_index` points at one message of the session.

```json
{"session_id": "00000000-0000-4000-8000-000000000001", "title": "Vouchers", "message_index": 4, "notes": "", "tags": ["shop"]}
```

`201` with the bookmark.

### PUT /api/bookmarks/{bookmark_id}

Change a bookmark.

The body has the fields to change: `title`, `notes`, `tags`. Answers with the bookmark, or
`404`.

### DELETE /api/bookmarks/{bookmark_id}

Delete a bookmark.

```json
{"status": "success", "message": "Bookmark removed"}
```

`404` for an unknown id.

### POST /api/bookmarks/toggle

Add a bookmark, or remove it if it is there.

The body is that of `POST /api/bookmarks`. A bookmark is the same if session and
`message_index` are. `action` is `added` or `removed`:

```json
{
  "action": "added",
  "bookmark": {
    "id": "00000000-0000-4000-8000-000000000014",
    "session_id": "00000000-0000-4000-8000-000000000004",
    "message_index": null,
    "title": "The last one",
    "notes": "",
    "tags": [],
    "created_at": "2026-12-23T20:14:33+00:00",
    "updated_at": "2026-12-23T20:14:33+00:00"
  }
}
```

### GET /api/bookmarks/session/{session_id}

The bookmarks of a session.

The same fields as in `GET /api/bookmarks`, without the ones that start with `session_`.

## Reports

The same numbers as the [report commands](/staxtrace/cli-reference/#reports) print.

### GET /api/compare

Models side by side.

| Parameter | Default | |
| --- | --- | --- |
| `period` | `month` | `today`, `week`, `month` or `all` |
| `project` | all | can be repeated |
| `provider` | all | one agent |

```json
{
  "period": "month",
  "models": [
    {
      "model": "claude-opus-5-6",
      "provider": "claude",
      "sessions": 9,
      "calls": 371,
      "one_shot_pct": 0.0,
      "calls_per_session": 41.2222,
      "cache_hit_rate": 0.9618,
      "cost_per_call": 0.05413,
      "cost_per_session": 2.2313,
      "total_cost": 20.0816,
      "total_tokens": 32098059
    }
  ],
  "generated": 1798056874.49
}
```

`one_shot_pct` is the share of sessions with exactly one model call, `cache_hit_rate` the
share of cached tokens that were read. Both go from 0 to 1.

### GET /api/yield

What became of the sessions: kept, reverted or abandoned.

`period` is `month` unless given; `project` can be repeated.

```json
{
  "period": "month",
  "summary": {
    "productive": 0,
    "reverted": 0,
    "abandoned": 0,
    "no_repo": 33,
    "total": 33,
    "productive_cost": 0.0,
    "reverted_cost": 0.0,
    "abandoned_cost": 0.0,
    "no_repo_cost": 33.6236,
    "total_cost": 33.6236
  },
  "entries": [
    {
      "session_id": "00000000-0000-4000-8000-000000000003",
      "project_slug": "-Users-anna-code-shop",
      "cwd": "/Users/anna/code/shop",
      "started_at": "2026-12-23T08:57:47.185Z",
      "cost_usd": 4.5672,
      "classification": "no_repo",
      "follow_commit_sha": null,
      "follow_commit_msg": null,
      "follow_commit_age_hours": null,
      "pr": [],
      "ci_runs": [],
      "commits": []
    }
  ],
  "currency": {"code": "USD", "symbol": "$", "rate_from_usd": 1.0, "warning": null},
  "warning": "Yield is correlated by time, not by content. A commit that lands withi…"
}
```

`classification` is `productive`, `reverted`, `abandoned` or `no_repo`. It goes by time: a
commit within a day of a session counts for that session, whatever it is about. `commits`
does not: it has those the session made or had a part in, as
[`/api/attribution/session/{id}`](#get-apiattributionsessionid) lists them. `pr` and `ci_runs`
are what they went through, filled by the [webhooks](#webhooks).

### GET /api/attribution/commit/{sha}

Which session made a commit, how sure that is, and what became of it. `sha` can be the first
characters of the hash, at least four.

`min_confidence` is `0.5` unless given; `0` shows guesses too.

```json
{
  "commit_sha": "1a2b3c4d5e6f1a2b3c4d5e6f1a2b3c4d5e6f1a2b",
  "repo_slug": "anna/shop",
  "subject": "fix: the total",
  "committed_at": "2026-12-20T14:03:11+00:00",
  "files": 3,
  "sessions": [
    {
      "session_id": "00000000-0000-4000-8000-000000000003",
      "project_slug": "-Users-anna-code-shop",
      "provider": "claude",
      "model": "claude-opus-5-5",
      "cost_usd": 0.4211,
      "first_ts": "2026-12-20T13:10:02.120Z",
      "last_ts": "2026-12-20T14:20:45.003Z",
      "link_type": "authored",
      "confidence": 1.0,
      "evidence": {"by": "message", "message_id": 5121},
      "outcome": "worked"
    }
  ],
  "pull_requests": [
    {
      "provider": "github",
      "repo_slug": "anna/shop",
      "pr_number": 42,
      "title": "Totals",
      "state": "merged",
      "merged_at": "2026-12-21T08:00:00Z",
      "reverted_at": null,
      "author": "anna"
    }
  ],
  "ci_runs": [],
  "later_commits": 1,
  "last_later_at": "2026-12-23T09:12:40+00:00",
  "reverted_by": null,
  "reverted_at": null,
  "min_confidence": 0.5
}
```

| `link_type` | The session | `confidence` |
| --- | --- | --- |
| `authored` | ran the command that made the commit | 1.0 if the command has the message of the commit or its answer the hash, 0.95 if the commit was made while it ran. 0.6 if it was given another message. Sessions that ran one at the same time share it |
| `inferred-by-touch` | was the last to edit its files | 0.8 for all of them, less for a part or for edits over a day old |
| `co-authored` | was the last to edit some of its files, and another session made the commit | the same |

`later_commits` counts the commits of the next 30 days that changed the same files, without
those of the same session. Changelogs and lock files don't count. The dashboard looks for new
commits when it starts and every half hour. Pull requests and checks come from the
[webhooks](#webhooks) or `stax ingest github`. A commit that no session is known for is a 404.

### GET /api/attribution/session/{id}

The commits a session made or had a part in, and what became of them. `id` can be the first
characters of the session's id, at least four. `min_confidence` is as for a commit.

```json
{
  "session_id": "00000000-0000-4000-8000-000000000003",
  "project_slug": "-Users-anna-code-shop",
  "provider": "claude",
  "model": "claude-opus-5-5",
  "cost_usd": 0.4211,
  "first_ts": "2026-12-20T13:10:02.120Z",
  "last_ts": "2026-12-20T14:20:45.003Z",
  "commits": [
    {
      "commit_sha": "1a2b3c4d5e6f1a2b3c4d5e6f1a2b3c4d5e6f1a2b",
      "repo_slug": "anna/shop",
      "committed_at": "2026-12-20T14:03:11+00:00",
      "subject": "fix: the total",
      "files": 3,
      "link_type": "authored",
      "confidence": 1.0,
      "evidence": {"by": "message", "message_id": 5121},
      "pr_number": 42,
      "later_commits": 1,
      "last_later_at": "2026-12-23T09:12:40+00:00",
      "reverted_by": null,
      "reverted_at": null
    }
  ],
  "pull_requests": [],
  "ci_runs": [],
  "later_commits": 1,
  "last_later_at": "2026-12-23T09:12:40+00:00",
  "reverted": 0,
  "min_confidence": 0.5
}
```

### GET /api/optimize

Where tokens were wasted.

| Parameter | Default | |
| --- | --- | --- |
| `period` | `30days` | `today`, `7days`, `month` or `all` |
| `project` | all | can be repeated |
| `exclude` | none | projects to leave out; can be repeated |
| `force` | `false` | works it out again instead of answering from the last time |

```json
{
  "scope": "last 30 days",
  "waste": [],
  "patterns": [
    {
      "pattern_id": "cache_overhead",
      "severity": "medium",
      "title": "7 session(s) wrote more to the cache than they read back",
      "description": "7 session(s) ended before the context they had cached was used again.…",
      "affected_count": 7,
      "suggested_fix": "Ask related questions in one session, so that what is cached is read a…",
      "estimated_waste_tokens": 116181,
      "estimated_waste_usd": 0.4357,
      "details": {
        "sessions": [
          {
            "session_id": "00000000-0000-4000-8000-000000000015",
            "cache_create_tokens": 18246,
            "cache_read_tokens": 0
          }
        ]
      }
    }
  ],
  "total_waste_usd": 0.5437,
  "anomalies": {
    "method": "mad",
    "k": 3.0,
    "anomalies": [
      {
        "kind": "day",
        "key": "2026-12-23",
        "cost_usd": 5.4779,
        "baseline_usd": 0.7958,
        "deviation_usd": 4.6821,
        "ratio": 6.88,
        "score": 5.07,
        "method": "mad",
        "reason": "This day cost $5.48 — 6.9× the median of $0.80 (5.1σ over baseline).",
        "details": {}
      }
    ],
    "day_count": 31,
    "session_count": 40
  },
  "warnings": [],
  "cache": "miss"
}
```

`patterns` are the findings, dearest first. `waste` lists projects in which a question had to
be asked again and again. `anomalies` are days and sessions that cost far more than usual.

### GET /api/optimize/prescriptions

Cheaper models for the same work, and a shorter CLAUDE.md.

`period` as above; `project` is one project's name, or the chosen one.

```json
{
  "scope": "last 30 days",
  "project": "-Users-anna-code-shop",
  "routing": {
    "recommendations": [],
    "models": [
      {
        "model": "claude-opus-5-6",
        "provider": "claude",
        "speed": "standard",
        "events": 336,
        "sessions": 7,
        "days_active": 6,
        "window_cost_usd": 18.3966,
        "output_tokens": 349638,
        "reasoning_tokens": 0,
        "reasoning_share": 0.0,
        "reasoning_attributed": false,
        "work_type": "unattributed",
        "avg_quality_score": null,
        "graded_sessions": 0
      }
    ],
    "observed_days": 11,
    "monthly_factor": 2.7273,
    "caveats": ["These are the same tokens at another model's prices, not a second run:…"]
  },
  "claudemd_previews": [],
  "currency": {"code": "USD", "symbol": "$", "rate_from_usd": 1.0, "warning": null}
}
```

`recommendations` name a cheaper model where the sessions allow it. `claudemd_previews` have
the shape of the next answer's `preview`.

### POST /api/optimize/claudemd-preview

What a CLAUDE.md would look like without its dead weight.

`text` is the file. `file_label` and `sessions_per_month` are optional. Nothing is written.

```json
{
  "preview": {
    "file_label": "CLAUDE.md",
    "changed": false,
    "preview_diff": "",
    "slimmed_text": "",
    "rationale": [],
    "original_tokens": 277,
    "slimmed_tokens": 277,
    "tokens_saved": 0,
    "estimated_savings_usd_per_session": 0.0,
    "estimated_savings_usd_monthly": 0.0,
    "sessions_per_month": 100,
    "heuristic": "tokens ≈ len(text)//4; savings priced as input tokens at claude-sonnet…"
  },
  "currency": {"code": "USD", "symbol": "$", "rate_from_usd": 1.0, "warning": null}
}
```

### GET /api/forks

Sub-agents and abandoned branches.

| Parameter | Default | |
| --- | --- | --- |
| `period` | `all` | any |
| `log_path` | the chosen project | without one, the whole store |

```json
{
  "period": "all",
  "scope": "all time",
  "report": {
    "sidechain_message_count": 48,
    "sidechain_cost_usd": 1.1687,
    "sidechain_token_total": 641309,
    "total_cost_usd": 37.2911,
    "total_token_total": 74348634,
    "total_message_count": 1650,
    "sidechain_cost_share": 0.0313,
    "sidechain_token_share": 0.0086,
    "fork_point_count": 0,
    "abandoned_branch_count": 0,
    "abandoned_cost_usd": 0,
    "abandoned_branches": []
  },
  "currency": {"code": "USD", "symbol": "$", "rate_from_usd": 1.0, "warning": null},
  "warning": "Branch abandonment is inferred from the message DAG (parent_uuid): a f…"
}
```

`sidechain_…` is the work of sub-agents. A branch counts as abandoned when the conversation
went on somewhere else, which also happens after an edited prompt or a second try.

### GET /api/whatif

What the same tokens would have cost elsewhere.

Takes `log_path`; without a project it covers the whole store.

```json
{
  "tokens": {
    "input": 179653,
    "output": 854909,
    "cache_read": 70818399,
    "cache_create": 2495673,
    "total": 74348634
  },
  "actual": {"cost_usd": 37.2911, "models": ["claude-haiku-5-5"]},
  "cheapest": {
    "provider": "OpenAI",
    "model": "gpt-6-luna",
    "label": "GPT-6 Luna",
    "cost_usd": 1.4656,
    "delta_usd": -35.8256,
    "delta_pct": -96.0699
  },
  "candidates": [
    {
      "provider": "OpenAI",
      "model": "gpt-6-luna",
      "label": "GPT-6 Luna",
      "cost_usd": 1.4656,
      "delta_usd": -35.8256,
      "delta_pct": -96.0699
    }
  ],
  "scope": "project",
  "project_slug": "-Users-anna-code-shop",
  "currency": {"code": "USD", "symbol": "$", "rate_from_usd": 1.0, "warning": null}
}
```

`candidates` are the models vendors offer today, the cheapest first. `delta_usd` is negative
if one is cheaper. It is the same tokens at another price: another model would have used more
or fewer.

### GET /api/benchmark

Which model did best on your own work.

| Parameter | Default | |
| --- | --- | --- |
| `period` | `all` | any |
| `intent` | all | `build`, `fix`, `refactor`, … as in the tags |
| `log_path` | the chosen project | without one, the whole store |

```json
{
  "period": "month",
  "scope": "this month (December 2026)",
  "report": {
    "verdict": {
      "headline": "insufficient evidence",
      "winning_model": null,
      "confidence": "none",
      "cost_per_outcome_usd": null,
      "runner_up": null,
      "caveats": ["Not enough comparable evidence to name a winner yet."]
    },
    "strata": [
      {
        "intent": "build",
        "size_band": "large",
        "models": [
          {
            "model": "claude-opus-5-6",
            "n": 1,
            "qualified": false,
            "coverage": 1.0,
            "success_measured_n": 1,
            "success_rate": {"point": 0.0, "ci_wilson": [0.0, 0.7301]},
            "cost_per_outcome": {"point": null, "ci": null},
            "median_cost": {"point": 0.9107, "ci": [0.9107, 0.9107]},
            "median_turns": 18,
            "reasoning_share": 0.0,
            "composite": 0.55
          }
        ],
        "assignment_balance": {"claude-opus-5-6": 1},
        "cell_verdict": "insufficient evidence",
        "winner": null,
        "effect": {}
      }
    ],
    "coverage": {"sessions_total": 10, "sessions_scored": 10, "grade_coverage": 0.0},
    "rubric_version": 1,
    "weights": {"success": 0.45, "cost": 0.35, "effort": 0.2},
    "ci_level": 0.9,
    "success_threshold": 7.0,
    "warning": "This compares models over sessions you already ran — a natural experim…",
    "method_notes": ["Observed history is a natural experiment, not a randomized trial."]
  },
  "currency": {"code": "USD", "symbol": "$", "rate_from_usd": 1.0, "warning": null},
  "warning": "This compares models over sessions you already ran — a natural experim…"
}
```

`strata` compares only sessions of the same kind and size. With too few of them the verdict
stays `insufficient evidence`.

### GET /api/benchmark/recommend

Which model to take for a task.

`intent` is required. `size` (`tiny`, `small`, `med`, `large`), `language`, `period`
and `log_path` narrow it down.

```json
{
  "period": "all",
  "scope": "all time",
  "recommendation": {
    "intent": "fix",
    "size": "small",
    "language": null,
    "recommended_model": null,
    "confidence": "none",
    "basis": "insufficient_evidence",
    "stratum": null,
    "evidence": null,
    "rationale": "Not enough comparable evidence to name a winner yet.",
    "rubric_version": 1,
    "weights": {"success": 0.45, "cost": 0.35, "effort": 0.2}
  },
  "currency": {"code": "USD", "symbol": "$", "rate_from_usd": 1.0, "warning": null}
}
```

### GET /api/patterns

Errors, commands and files that keep coming back. `dismissed` says about which of them the
hooks don't warn the agent.

| Parameter | Default | |
| --- | --- | --- |
| `project` | the chosen project | empty for the whole store |
| `since` | `90d` | days, up to `365d` |

```json
{
  "project": "-Users-anna-code-shop",
  "since": "90d",
  "dismissed": {"types": [], "files": []},
  "report": {
    "window": {"since": "2026-09-24T20:14:34+00:00", "days": 90},
    "sources": {"message_tool_mart": true},
    "totals": {
      "tool_call_count": 679,
      "error_count": 55,
      "attributed_error_count": 0,
      "interruption_count": 0,
      "interruption_session_count": 0,
      "session_count": 19,
      "sessions_with_failures": 15,
      "files_touched": 21
    },
    "file_risk": [],
    "error_signatures": [
      {
        "signature": "<n> failed, <n> passed in <n>.<n>s",
        "category": "Other",
        "count": 54,
        "session_count": 14,
        "resolved_session_count": 14,
        "first_ts": "2026-10-01T18:40:56.360Z",
        "last_ts": "2026-12-23T10:10:06.636Z",
        "top_tools": [],
        "top_files": [],
        "resolution_hints": [{"action": "Edit test_stock.py", "count": 4}],
        "example": "2 failed, 29 passed in 2.04s",
        "reason": "Recurred in 14 sessions (54 occurrences). 14 moved past it — most ofte…"
      }
    ],
    "command_clusters": []
  }
}
```

### POST /api/patterns/dismiss

Don't warn the agent about something, see [hooks](https://github.com/0bserver07/staxtrace/blob/main/docs/hooks.md#what-the-agent-is-told).

`type` is `file-risk` or `failed-command`. With `target_key`, the path of a file, it is about
that file only, otherwise about everything of the type.

```json
{"ok": true, "scope": "fingerprint", "dismissed": "0e22cb6fbad4f7502374c6c163fb8fc2873f1c7d"}
```

### POST /api/patterns/restore

Warn about everything again.

```json
{"ok": true}
```

### GET /api/worktrees

Git worktrees the agents worked in.

Runs `git` to look at them and changes nothing. Takes `log_path`; without a project it looks
at all of them.

```json
{
  "scope": "store",
  "worktrees": [
    {
      "path": "/Users/anna/code/shop/.claude/worktrees/stock",
      "branch": "stock",
      "head": "8c5b09ac7bb687516c1d78e91b244f68361d8a9f",
      "parent_repo": "/Users/anna/code/shop",
      "parent_slug": "-Users-anna-code-shop",
      "dirty_count": 0,
      "unique_commits": 0,
      "age_days": 0.0,
      "verdict": "ACTIVE",
      "sessions": 1,
      "cost_usd": 0.2258,
      "prune_commands": [
        "git worktree remove /Users/anna/code/shop/.claude/worktrees/stock",
        "git branch -D stock"
      ],
      "note": null
    }
  ],
  "summary": {
    "total": 1,
    "safe_to_prune": 0,
    "has_unique_work": 0,
    "active": 1,
    "attributed_cost_usd": 0.2258
  },
  "scanned_at": "2026-12-23T19:41:02+00:00",
  "currency": {"code": "USD", "symbol": "$", "rate_from_usd": 1.0, "warning": null}
}
```

`verdict` is `ACTIVE`, `MERGED_SAFE_TO_PRUNE` or `HAS_UNIQUE_WORK`. `400` for a project that
the store doesn't know.

### POST /api/worktrees/attribute

Count old worktrees for their project.

For worktrees that an older version stored as projects of their own. It has no body.

```json
{"updated": 0}
```

### GET /api/context-budget

How many tokens a Claude Code session starts with.

`project` is a project's name; without it, only what applies everywhere is counted.

```json
{
  "total_tokens": 3017,
  "slices": [
    {"name": "system_prompt", "tokens": 3000, "source_path": null},
    {"name": "memory:global_CLAUDE.md", "tokens": 17, "source_path": "/Users/anna/.claude/CLAUDE.md"}
  ],
  "cost_per_session_usd": 0.009051,
  "estimated_monthly_cost_usd": 0.9051,
  "heuristic": "len(text) // 4; per-MCP-server 200 + 50/tool"
}
```

A token is taken as four characters. The cost is that of reading them once, and a month is
taken as 100 sessions. `404` for an unknown project.

### GET /api/plan

Your subscription against what you used.

`plan`, `usage` and `projection` are `null` until you set one with
[`stax plan set`](/staxtrace/cli-reference/#stax-plan-set).

```json
{
  "plan": {"name": "claude-max", "monthly_usd": 200.0, "reset_day": 1},
  "usage": {
    "used": 32.8419,
    "budget": 200.0,
    "remaining": 167.1581,
    "pct": 16.421,
    "projected": 44.2652,
    "status": "ok",
    "period_start": "2026-12-01",
    "period_end": "2026-12-31",
    "days_so_far": 23,
    "days_in_period": 31
  },
  "projection": {
    "projected_month_end_usd": 53.1041,
    "projection_method": "weighted-7d",
    "daily_burn_usd": 2.5328,
    "days_to_limit": 65,
    "thresholds": [50, 75, 90],
    "crossed_threshold": null,
    "alert": null
  },
  "currency": {"code": "USD", "symbol": "$", "rate_from_usd": 1.0, "warning": null}
}
```

`status` is `ok`, `warn` from 80% and `over` from 100%. `projected` goes on in a straight
line; `projection` gives recent days more weight once there are three days with a cost
(`weighted-7d`).

### GET /api/budgets

Your spending limits and how close you are.

A limit counts for the whole store. `timezone_offset` moves the start of the day.

```json
{
  "budget": {"monthly_usd": 60.0, "daily_usd": 5.0},
  "status": {
    "monthly": {
      "budget": 60.0,
      "used": 33.6236,
      "remaining": 26.3764,
      "pct": 56.0394,
      "status": "under"
    },
    "daily": {"budget": 5.0, "used": 5.4779, "remaining": -0.4779, "pct": 109.5576, "status": "over"},
    "projected_month_end": 45.3188,
    "projection_overruns": false,
    "models": ["claude-haiku-5-5"]
  },
  "currency": {"code": "USD", "symbol": "$", "rate_from_usd": 1.0, "warning": null}
}
```

`status` is `under`, `approaching` or `over`. A limit that isn't set is `null`.

### PUT /api/budgets

Set the limits.

The body is `{"monthly_usd": 60, "daily_usd": 5}`, or one of the two; `null` removes a limit.
Answers like `GET`. `422` for a limit of zero or less.

### DELETE /api/budgets

Remove both limits.

Answers like `GET`.

### GET /api/export

Download the usage as CSV or JSON.

| Parameter | Default | |
| --- | --- | --- |
| `format` | required | `csv` or `json` |
| `period` | three periods | `today`, `week`, `month` or `all`; without it, today, the last 7 and the last 30 days in one file |
| `provider` | all | one agent |
| `project`, `exclude` | all, none | can be repeated |

```json
{
  "label": "last 7 days",
  "since": "2026-12-16T20:14:34+00:00",
  "until": "2026-12-23T20:14:34+00:00",
  "totals": {
    "cost_usd": 16.9103,
    "calls": 467,
    "sessions": 13,
    "input_tokens": 258711,
    "output_tokens": 487845,
    "cache_read_tokens": 39777216,
    "cache_write_tokens": 1421926,
    "projects": 5
  },
  "daily": [
    {
      "date": "2026-12-17",
      "provider": "claude",
      "project": "-Users-anna-code-shop",
      "cost_usd": 3.9402,
      "calls": 74,
      "sessions": 1,
      "input_tokens": 1594,
      "output_tokens": 77078,
      "cache_read_tokens": 6088685,
      "cache_write_tokens": 234912
    }
  ],
  "projects": [
    {
      "name": "-Users-anna-code-shop",
      "provider": "claude",
      "cost_usd": 11.8354,
      "calls": 264,
      "sessions": 6,
      "input_tokens": 50994,
      "output_tokens": 265992,
      "cache_read_tokens": 22576721,
      "cache_write_tokens": 796108
    }
  ],
  "models": {
    "claude-haiku-5-5": {
      "calls": 145,
      "cost_usd": 0.8624,
      "input_tokens": 2955,
      "output_tokens": 144547,
      "cache_read_tokens": 13288227,
      "cache_write_tokens": 470555
    }
  },
  "activities": [{"name": "exploration", "calls": 34, "share_pct": 38.64}],
  "tools": [{"name": "Read", "calls": 85, "share_pct": 39.35}],
  "mcp": [],
  "shell": [{"name": "Bash", "calls": 162, "share_pct": 100.0}]
}
```

The name of the file is in `Content-Disposition` and `X-Suggested-Filename`.

## Code quality

### GET /api/static-analysis/session/{session_id}

How a session changed the code's complexity, lint and types.

It shows what [`stax analyze session`](/staxtrace/cli-reference/#stax-analyze-session) found, and
analyses nothing itself. For a session that wasn't analysed the list is empty.

```json
{
  "session_id": "00000000-0000-4000-8000-000000000001",
  "findings": [
    {
      "file_path": "cart.py",
      "language": "python",
      "ts": "2026-12-23T15:06:03.891Z",
      "metric": "complexity",
      "pre_value": 12.0,
      "post_value": 9.0,
      "delta": -3.0,
      "details_json": "{}"
    }
  ],
  "summary": {
    "files": 1,
    "languages": ["python"],
    "metrics": {"complexity": {"files": 1, "avg_delta": -3.0, "improved": 1, "regressed": 0, "neutral": 0}},
    "headline": "Reduced complexity by 3.0 on average across 1 files."
  }
}
```

## Grades

### GET /api/grades/session/{id}

The marks a local model gave a session.

```json
{
  "session_id": "00000000-0000-4000-8000-000000000001",
  "overall_score": 7.6,
  "grades": {
    "success": 8.0,
    "execution_efficiency": 7.0,
    "tests": 9.0,
    "code_quality": 7.0,
    "edge_cases": null,
    "goal_clarity": 9.0
  },
  "rationale": "The page works again and a test covers it, after two wrong turns.",
  "suggestions": ["Say which tests to run."],
  "graded_at": "2026-12-23T19:32:59.610331Z",
  "grader_model": "qwen3:8b",
  "outdated": false
}
```

Marks go from 1 to 10 and are `null` where the model couldn't tell. `outdated` means that the
session went on after it was graded. [`stax analyze quality`](/staxtrace/cli-reference/#stax-analyze-quality)
says what the marks mean. `404` if the session has none.

### POST /api/grades/session/{id}

Have a local model grade a session.

It has no body, answers like the `GET`, and takes as long as the model does. It asks the newest
model in your Ollama that runs on that machine, never one of Ollama's servers.

`404` for an unknown session, `422` for one without prompts, `503` without Ollama or a model, and
`502` when the model gave no marks. None of these stores anything.

### GET /api/grades/recent

The sessions graded last.

Takes `min_overall`, from 1 to 10, and `limit`, from 1 to 500 and 50 if left out. Answers
`{"grades": [...]}` with the same objects.

## Live

### GET /api/live/stats

What is being spent right now.

Takes `timezone_offset`.

```json
{
  "burn": {
    "window_minutes": 5,
    "window_cost": 0.0,
    "per_minute": 0.0,
    "per_hour": 0.0,
    "today_cost": 5.4779,
    "month_to_date": 33.6236,
    "projected_month_end": 45.3188,
    "ts": "2026-12-23T20:14:34+00:00"
  },
  "tool_latency": [{"tool_name": "Bash", "samples": 33, "p50": 43.401, "p95": 63.83, "p99": 68.163}],
  "watermarks": {"event_id": 2196, "tool_call_id": 1756},
  "watcher": {"running": false}
}
```

`tool_latency` is in seconds, for the six tools used most.

### GET /api/live/stream

The same as a stream of events.

Server-sent events (`text/event-stream`), until you close the connection:

| Event | When | `payload` |
| --- | --- | --- |
| `ready` | once, at the start | `watermarks`, `watcher`, `burn_interval_seconds` |
| `event` | a reply was stored | its tokens and cost |
| `tool_call` | a tool was used | its name and file |
| `burn_tick` | every five seconds | the `burn` block |

```text
event: ready
data: {"type":"ready","ts":"…","payload":{…}}
```

## Store and settings

### GET /api/health

Is the server up.

```json
{
  "status": "ok",
  "services": {"search": true, "tags": true, "qa": true, "bookmarks": true, "pricing": true}
}
```

### GET /api/etl/status

Is the store up to date.

```json
{
  "watcher": {
    "running": true,
    "doing": "watching",
    "files_read": null,
    "files": null,
    "last_refresh_ts": "2026-12-23T19:41:05+00:00",
    "seconds_since_refresh": 6,
    "lock_held_by": 33431
  },
  "marts": {
    "daily": {"watermark": 2196, "row_count": 66, "last_refresh_ts": "2026-12-23T19:41:05+00:00"},
    "session": {"watermark": 2196, "row_count": 67, "last_refresh_ts": "2026-12-23T19:41:05+00:00"},
    "project": {"watermark": 2196, "row_count": 13, "last_refresh_ts": "2026-12-23T19:41:05+00:00"},
    "provider_day": {
      "watermark": 2196,
      "row_count": 62,
      "last_refresh_ts": "2026-12-23T19:41:05+00:00"
    },
    "model_day": {"watermark": 2196, "row_count": 63, "last_refresh_ts": "2026-12-23T19:41:05+00:00"}
  },
  "events": {
    "total": 2196,
    "max_id": 2196,
    "by_provider": {"claude": 2072},
    "by_cost_source": {"rate_card": 2196}
  },
  "coverage": {
    "projects": 13,
    "projects_with_mart": 13,
    "projects_without_mart": 0,
    "projects_without_mart_sample": []
  },
  "events_behind": 0,
  "health": "live",
  "current_job": null,
  "last_job": null
}
```

- `watcher.doing` is `reading` (with `files_read` of `files`), `correcting`, `watching`, or
  `null` if nobody reads. `lock_held_by` is the process that does.
- `marts` are the stored totals: up to which event each one counts, and how many rows it has.
- `health` is `live`, `syncing` while events aren't in the totals yet, `stale` if nobody
  reads new sessions, or `error` if the last backfill failed.
- `coverage` counts projects that have no totals yet.

### POST /api/etl/backfill

Work out the stored totals again.

Runs in the background; follow it in `current_job` and `last_job` of `/api/etl/status`. The
body is `{}`, or `{"force": true}` to start from nothing.

`202` with the job:

```json
{"job_id": "ec5f0435443049018140ec9ee6f4b0e4", "started_at": "2026-12-23T20:14:34+00:00"}
```

`409` with `{"error": "backfill_in_progress", "job_id": "…"}` if one is running.

### GET /api/cfg

All settings.

```json
{
  "settings": {
    "port": 8081,
    "host": "127.0.0.1",
    "auto_browser": true,
    "max_date_range_days": 30,
    "messages_initial_load": 500,
    "log_level": "INFO",
    "auto_reindex_on_ingest": true,
    "currency": "USD",
    "model_aliases": {},
    "plan_name": null,
    "plan_monthly_usd": null,
    "plan_reset_day": 1,
    "budget_monthly_usd": null,
    "budget_daily_usd": null,
    "plan_alert_thresholds": [50, 75, 90],
    "discovery_budget_tokens": 2000,
    "discovery_rank_weights": "0.5,0.2,0.3",
    "proactive_enabled": false,
    "proactive_types": "failed-command,file-risk",
    "proactive_max_per_session": 3,
    "proactive_cooldown_hours": 24
  },
  "currency": {"code": "USD", "symbol": "$", "rate_from_usd": 1.0, "warning": null}
}
```

What they mean: [`stax cfg ls`](/staxtrace/cli-reference/#stax-cfg-ls). To change one, use
[`stax cfg set`](/staxtrace/cli-reference/#stax-cfg-set).

### GET /api/cfg/currencies

The currencies: US dollars.

```json
{
  "common": ["USD"],
  "supported": ["USD"],
  "current": {"code": "USD", "symbol": "$", "rate_from_usd": 1.0, "warning": null}
}
```

### POST /api/cfg/currency

Choose the currency.

Only `{"code": "USD"}` is accepted. Everything else gets a `400`.

### GET /api/cfg/model-aliases

Names that a proxy gives to models.

```json
{"aliases": {"my-proxy/opus": "claude-opus-5-6"}}
```

### POST /api/cfg/model-aliases

Add a name.

```json
{"from": "my-proxy/opus", "to": "claude-opus-5-6"}
```

Answers with all of them. `400` if one of the two is empty.

### DELETE /api/cfg/model-aliases

Remove a name.

It goes into the address, as in `?from=my-proxy/opus`. `404` if there is none.

### GET /api/pricing

The price of every model, per token.

```json
{
  "checked": "2026-12-23",
  "pricing": {
    "claude-fable-5-2": {
      "input_cost_per_token": 8e-06,
      "output_cost_per_token": 4e-05,
      "cache_creation_cost_per_token": 1e-05,
      "cache_creation_1h_cost_per_token": 1.6e-05,
      "cache_read_cost_per_token": 2e-07
    }
  }
}
```

The prices are part of the program. `checked` is the day they were last compared with the
providers' lists.

### GET /api/pricing/doctor

Which of your models have no price.

`limit` is the length of the lists, `50` unless given.

```json
{
  "ok": true,
  "summary": {
    "total_events": 2196,
    "total_cost_usd": 74.5607,
    "unpriced_model_count": 0,
    "billable_unpriced_model_count": 0,
    "unknown_cost_source_model_count": 0,
    "unknown_nonzero_cost_rows": 0,
    "estimated_unpriced_exposure_usd": 0.0,
    "assumed_model_count": 0
  },
  "unpriced_models": [],
  "assumed_models": [],
  "unknown_cost_source": [],
  "prices": {"models": 150, "checked": "2026-12-23"}
}
```

`assumed_models` are newer than the price list and priced like the version before them. `ok`
is `false` if a model with tokens has no price.

### GET /api/sync/status

Whether this machine shares its totals, and with whom.

```json
{
  "enabled": false,
  "device_uuid": null,
  "fingerprint": null,
  "bucket_url": null,
  "endpoint_url": null,
  "shard_count": 0,
  "pending": [],
  "pending_count": 0,
  "last_push_ts": null,
  "auto": null,
  "peers": [],
  "peer_count": 0,
  "remote_rows": 0,
  "all_devices_available": false,
  "scanned_at": "2026-12-23T20:14:34+00:00"
}
```

If [`stax sync auto`](/staxtrace/cli-reference/#stax-sync-auto) is on, `auto` says how the last time went:

```json
{
  "every_minutes": 30,
  "keep_months": null,
  "tried_at": "2026-12-24T12:00:00+00:00",
  "succeeded_at": "2026-12-24T11:30:00+00:00",
  "error": "ssh: connect to host box.example port 22: Operation timed out"
}
```

### GET /api/sync/overview

Totals of all your machines.

Only with `?scope=all-devices`, and if [sync](/staxtrace/cli-reference/#stax-sync-init) is set up.
Otherwise:

```json
{
  "scope": "this-device",
  "merged": false,
  "sync_enabled": false,
  "hint": "pass ?scope=all-devices to union pulled peers"
}
```

## Chat

### GET /api/meta-agent/tools

What the chat can look up.

```json
{
  "tools": [
    {
      "type": "function",
      "function": {
        "name": "search_past_decisions",
        "description": "Search the user's staxtrace store for past sessions whose messages men…",
        "parameters": {
          "type": "object",
          "properties": {
            "query": {"type": "string", "description": "Free-form text. Empty returns no matches."},
            "limit": {
              "type": "integer",
              "description": "Max sessions to return (1..20). Default 5.",
              "minimum": 1,
              "maximum": 20
            },
            "project": {
              "type": "string",
              "description": "Optional project slug filter (matches ``projects.slug``)."
            },
            "since": {
              "type": "string",
              "description": "Optional cutoff. ``\"7d\"`` / ``\"30d\"`` / ``\"24h\"`` or an ISO timestamp."
            }
          },
          "required": ["query"]
        }
      }
    }
  ],
  "names": ["search_past_decisions"],
  "max_hops": 5
}
```

### POST /api/meta-agent/chat

Ask about your sessions.

Answered by a model in your Ollama, which looks things up with these tools.

```json
{
  "messages": [{"role": "user", "content": "What did this project cost last week?"}],
  "model": "qwen3:8b",
  "project_slug": "-Users-anna-code-shop"
}
```

`project_slug` says what "this project" is and can be left out. `"tools_enabled": false`
turns the tools off. The answer comes line by line, one JSON object each:

| `type` | Other fields |
| --- | --- |
| `tool_call` | `id`, `name`, `args` |
| `tool_result` | `id`, `name`, `ok`, `data`, `duration_ms` |
| `token` | `delta`, the next piece of the answer |
| `done` | `hops`, how often it looked things up |
| `error` | `message`; the last line, as is `done` |

`400` without `messages` or `model`. If Ollama isn't running, the answer is a `200` with an
`error` line.

### GET /ollama-api/{path}

Your Ollama, for the chat's list of models.

Passes `GET`, `POST`, `PUT` and `DELETE` on to `/api/{path}` of the Ollama on this machine,
or of the one in `STAXTRACE_OLLAMA_URL`. `502` if it isn't running.

## Webhooks

They connect sessions with what became of them on GitHub, GitLab or another CI. Each one is
off until its secret is set, and answers `503` until then.

### POST /api/webhooks/github

Pull requests and workflow runs of GitHub.

Secret: `STAXTRACE_GITHUB_WEBHOOK_SECRET`. The signature is in `X-Hub-Signature-256`
(HMAC-SHA256). Events: `pull_request`, `workflow_run`, `ping`.

### POST /api/webhooks/gitlab

Merge requests and pipelines of GitLab.

Secret: `STAXTRACE_GITLAB_WEBHOOK_SECRET`, sent as it is in `X-Gitlab-Token`. Events:
`merge_request`, `pipeline`.

### POST /api/webhooks/ci

Runs of any other CI.

Secret: `STAXTRACE_CI_WEBHOOK_SECRET`. The signature is in `X-Webhook-Signature-256`
(HMAC-SHA256). The body is shaped like GitHub's `workflow_run`.

All three answer alike:

```json
{"status": "ok", "kind": "pr", "verb": "inserted", "pr_number": 412}
```

`status` is `ignored` for other events. `400` if the body can't be read, `403` if the
signature is wrong or missing.
