# Supported agents

staxtrace finds the sessions of 20 coding agents by itself. There is nothing to switch on, and an agent you don't have costs nothing. The agents' own files are only read, never changed.

## Where it looks

`~/App` stands for the folder where apps keep their data: `~/Library/Application Support` on a Mac, `~/.config` on Linux.

| Agent | Folder | Set another with |
|---|---|---|
| Claude Code | `~/.claude/projects/`, `~/.claude/history.jsonl` | `CLAUDE_CONFIG_DIR` |
| Codex (command line, app, editor) | `~/.codex/sessions/`, `~/.codex/archived_sessions/` | `CODEX_HOME` |
| Cursor | `~/App/Cursor/User/globalStorage/state.vscdb` | |
| Cursor's command line | `~/.cursor/projects/*/agent-transcripts/` | |
| Cline | `~/App/Code/User/globalStorage/saoudrizwan.claude-dev/tasks/` | |
| Kilo Code | `~/App/Code/User/globalStorage/kilocode.kilo-code/tasks/` | |
| Roo Code | `~/App/Code/User/globalStorage/rooveterinaryinc.roo-cline/tasks/` | |
| GitHub Copilot | `~/.copilot/session-state/`, `~/App/Code/User/workspaceStorage/*/GitHub.copilot-chat/transcripts/` | |
| Gemini CLI | `~/.gemini/tmp/*/chats/` | |
| Antigravity | `~/.gemini/antigravity*/` | |
| Qwen Code | `~/.qwen/projects/*/chats/` | `QWEN_DATA_DIR` |
| Grok | `~/.grok/sessions/` | |
| OpenCode | `~/.local/share/opencode/` | `XDG_DATA_HOME` |
| OpenClaw | `~/.openclaw/agents/`, or the folder of one of its earlier names | |
| Pi and OMP | `~/.pi/agent/sessions/`, `~/.omp/agent/sessions/` | |
| Hermes | `~/.hermes/sessions/` | |
| Droid | `~/.factory/sessions/` | `FACTORY_DIR` |
| Kiro | `~/App/Kiro/User/globalStorage/kiro.kiroagent/` | |
| Continue | `~/.continue/*.db`, `*.sqlite` | |
| Codeium | `~/.codeium/` is recognised, but its files can't be decoded yet | |

A tool that keeps no files on your computer can be brought in with an export command, see [`history-source-format.md`](history-source-format.md).

## How much is known about each

Agents log different things. Some write down every tool call and token, others only text, and then tokens are estimated from its length.

```sh
stax docs show support-matrix
```

shows, for each agent, whether messages, tokens, cost, tool calls, tool output, reasoning and changed files are complete, estimated, partial or missing, and why. An agent marked *beta* is read like the others, but has been tried on fewer real sessions.

A cost made from estimated tokens has a `≈` in front of it in the dashboard.

## Is everything there?

```sh
stax doctor
```

lists, per agent, the sessions on disk, what is in the store and what is missing. `--fail-on-gap` ends with an error when something is missing, for scripts.

If an agent you use has no sessions there, look whether its folder in the table above exists. If the folder is somewhere else, set the variable for `stax start` and for the commands, too.

## One project, several agents

A project is a folder. Whichever agents you use in it, the dashboard shows it once, with a chip for each of them, and you can filter by agent. Work done in a git worktree is shown with the project it belongs to.

Copilot and Cursor's command line name folders in their own way, so what you do with them can appear as a second project.

## Prices

Costs are what the tokens would cost at the vendor's list price for API use, whatever plan you have. The prices are compiled in and dated, so older sessions keep the price of their time.

```sh
stax pricing doctor
```

says when the prices were last checked, and which of your models have none or are priced like a similar one. To tell staxtrace what a model is, for example one behind a proxy:

```sh
stax cfg model-alias set my-proxy-model claude-opus-5-6
```

A corrected price or a new alias is applied to stored sessions at the next `stax start` or `stax etl backfill`.

Claude's 1-hour cache writes have their own price, and so do long prompts where a vendor charges more for them. Some things are left out and make a cost read lower than the vendor's bill: OpenAI's priority processing, keeping data in one country, Qwen's prices for longer prompts, and web searches. The prices and their sources are in [`rust/assets/data/models.toml`](../rust/assets/data/models.toml).
