# The chat's tools and endpoints

How the chat in the dashboard works underneath. To set it up and use it, see [`chat.md`](chat.md).

A question goes to `POST /api/meta-agent/chat`. The server passes it to Ollama's `/api/chat` together with the list of tools. When the model asks for one, the server runs it on the store and gives the model the result, for up to five rounds. The last round offers no tools, so that the model has to answer.

- The model gets a context of 16,384 tokens.
- A result longer than 4,000 characters is cut: the longest list first, by half, and marked with `"_truncated": true`.
- Tools read the store through a connection that can't write.
- When the reader goes away, the connection to Ollama is closed, which ends the model's work.

## Tools

| Tool | Answers |
|---|---|
| `search_past_decisions(query, project?, since?, limit?)` | Have I dealt with this before? |
| `find_sessions_in_path(path, since?, limit?)` | What happened in this folder? |
| `find_sessions_touching_file(file, mode?, limit?)` | Which sessions read or changed this file? |
| `list_recent_sessions(project?, limit?)` | What did I work on lately? |
| `get_project_summary(slug?)` | Sessions, messages and cost of a project |
| `get_cost_summary(period?, limit?)` | What did I spend, and on which projects? |
| `get_burn_projection()` | Will I go over my plan this month? |
| `get_session_playback(session_id, at?)` | Which files did a session change? |
| `get_session_quality(session_id)` | What did the code checks find in a session's files? |
| `get_session_grade(session_id)` | What marks did a model give a session? |
| `get_file_risk(path, since?)` | How often did editing this file go wrong? |
| `recommend_mode(prompt, current_model?)` | Would a cheaper model do for this task? |
| `recommend_model_for_task(intent, size?, language?)` | Which model did well on such tasks? |
| `recommend_skills(project?, threshold?, window_days?)` | Which habits are worth a skill? |
| `get_pr_outcomes(repo, state?, since?, limit?)` | What became of the pull requests? |
| `attribute_commit(sha)` | Which session made this commit, and did it hold? |
| `attribute_session(session_id)` | Which commits came out of this session? |
| `get_ci_runs(commit_sha?, status?, repo?, limit?)` | Did CI pass? |

`get_project_summary` and `recommend_skills` use the project open in the dashboard unless the question names another; the others look at all of them. Files and projects can be given by a part of their path or by name. `get_pr_outcomes` and `get_ci_runs` are empty until you fetch a repository's data with `stax ingest github --repo owner/name`, `get_session_quality` until `stax analyze backfill` has run, and `get_session_grade` until `stax analyze quality` has.

`GET /api/meta-agent/tools` returns the full descriptions as `{tools, names, max_hops}`.

## The stream

`POST /api/meta-agent/chat` takes

```json
{
  "messages": [{"role": "user", "content": "What did I do last?"}],
  "model": "qwen3",
  "project_slug": "-Users-you-code-shop",
  "tools_enabled": true
}
```

`project_slug` and `tools_enabled` can be left out. The answer is `application/x-ndjson`, one event per line. Every event has a `ts`.

```json
{"type": "tool_call", "id": "call_1_0", "name": "list_recent_sessions", "args": {"limit": 5}}
{"type": "tool_result", "id": "call_1_0", "name": "list_recent_sessions", "ok": true, "data": {"count": 5, "sessions": []}, "duration_ms": 12}
{"type": "token", "delta": "You worked on "}
{"type": "done", "hops": 2}
```

A failed lookup has `"ok": false` and `data.error`, and the model sees it too. An answer ends with `done`, where `hops` counts the rounds, or with `{"type": "error", "message": "…"}`.

## The list of models

`GET /ollama-api/tags` returns Ollama's own `/api/tags`, from the address you configured. Any other path under `/ollama-api/` goes to Ollama on this computer (`localhost:11434`) and nowhere else.

## Adding a tool

1. Describe it in `tool_catalog()` in `rust/crates/stax-server/src/routes/meta_agent.rs`. The model chooses by this text.
2. Run it in `run_tool()` in `rust/crates/stax-server/src/services/meta_agent.rs`.
3. The test `every_tool_on_the_list_is_there_and_reads_an_empty_store` tries every tool in the list. Add your parameters to it.
