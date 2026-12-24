---
title: Claude Code's logs
description: What Claude Code writes down about a session, and what staxtrace makes of it.
---

What Claude Code writes down about a session, and what staxtrace makes of it. This is
useful if you want to read the logs yourself, or wonder where a number comes from.

The format is not documented by Anthropic and changes between versions. This page
describes what versions from 2025 and 2026 write.

## Where they are

```
~/.claude/projects/
  -Users-you-code-shop/                    the folder you worked in
    3a7c1000-….jsonl                       a session
    3a7c1000-…/subagents/
      agent-a1b2c3.jsonl                   a sub-agent it started
      workflows/…/agent-d4e5f6.jsonl       one of a workflow
```

- The folder is named after the path: every character that is not an ASCII letter or
  a digit becomes `-`.
- With `CLAUDE_CONFIG_DIR` set, `projects/` is there instead of in `~/.claude`.
- `~/.claude/history.jsonl` has what you typed in all projects, and nothing else.
  staxtrace reads it for project folders from before there was a file per session.
  They have a `.continuation_cache.json` and no log.
- Claude Code removes sessions after 30 days, unless `cleanupPeriodDays` in its
  settings says otherwise. What staxtrace has read stays in its store, and
  [`stax backup`](https://github.com/0bserver07/staxtrace/blob/main/docs/backup.md) keeps the files.

## Lines

Each line of a file is one JSON object. Its `type` says what it is:

| `type` | |
| --- | --- |
| `user` | what you typed, the result of a tool, or text Claude Code added |
| `assistant` | one block of a reply |
| `api-request-blob` | the messages of a request, as they were sent. Each has a line of its own already |
| `summary` | a title or summary of a conversation |
| `attachment`, `system`, `progress`, `file-history-snapshot`, `queue-operation`, `permission-mode`, `last-prompt`, … | notes of the program to itself |

staxtrace stores `user` and `assistant` lines, and any other line only if it has a
`message` with one of these two roles. It leaves out `summary` and
`api-request-blob`.

These fields matter most:

| Field | |
| --- | --- |
| `sessionId` | the session. In the log of a sub-agent it is the session that started it |
| `timestamp` | when, in UTC |
| `uuid`, `parentUuid` | the line, and the one it follows. Two lines with one parent are a fork |
| `cwd` | the folder at that moment |
| `isSidechain` | the line belongs to a sub-agent |
| `message` | what was said, in the form of Anthropic's API |

## Your side

A `user` line is a prompt only if you typed it. It is not one if

- its `message.content` has a `tool_result` block. The answer of a tool goes back to
  the model in the user's name. `is_error` says that the tool failed, and
  `toolUseResult` repeats the result in another form.
- it has `isMeta` or `isCompactSummary`, or its text comes from Claude Code: hook
  output, reminders, the output of a slash command.
- it is the note `[Request interrupted by user]`.

In the log of a sub-agent the first `user` line is the task it was given. It counts
as a task, not as a prompt of yours.

## Claude's side

A reply is written as **one line per block**: a line for each thinking block, text and
tool call. All of them have the same `message.id`, and each repeats the token count of
the whole reply:

```json
{"type": "assistant", "message": {"id": "msg_01", "content": [{"type": "text", …}],     "usage": {"output_tokens": 412, …}}}
{"type": "assistant", "message": {"id": "msg_01", "content": [{"type": "tool_use", …}], "usage": {"output_tokens": 412, …}}}
```

Adding up the lines counts the reply twice. staxtrace counts every `message.id` once,
on however many lines and in however many files it is. Until October 2026 the output
could grow from line to line, and the highest count is the right one.

What `usage` says:

| Field | |
| --- | --- |
| `input_tokens` | input that is not in the cache |
| `cache_read_input_tokens` | input read from the cache |
| `cache_creation_input_tokens` | input written to the cache |
| `cache_creation.ephemeral_1h_input_tokens` | the part of it that stays for an hour, which costs more than five minutes |
| `output_tokens` | the reply, thinking included |
| `speed` | `fast` if it ran in fast mode, which has its own price |

A reply of the model `<synthetic>` was made by Claude Code itself, for example to report
an API error. It used no tokens and appears under no model.

## What staxtrace keeps

- **Messages**: the whole line, in `messages`. `seq` is the position in the file, in
  bytes. The line of a sub-agent is kept without the second copy of a tool's result,
  the data of pictures and the signatures of thinking blocks.
- **Usage**: one row per `assistant` line in `usage_events`, with the tokens that no
  earlier line of its reply had, and what they cost on that day.
- **Summaries** per day, session, project, model and tool, added up from the usage.

A sub-agent has a session of its own, linked to the one that started it. Its tokens,
cost and tool calls count for that one.

When a file grows, only the new lines are read. When it gets shorter, it is read again
from its start.

## What the numbers leave out

- Costs are the vendor's list prices, not what a subscription charges.
- When you resume or fork a session, Claude Code can copy earlier lines into the new
  file. A copied reply is not counted again, a copied prompt is.
- Nothing in the logs says what a session achieved. Whether something worked is judged
  from what you said next, and from the results of tools.
