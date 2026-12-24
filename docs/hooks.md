# Hooks for Claude Code

Hooks let staxtrace take part in a running Claude Code session. They can remind the agent of what earlier sessions found out, and note when a command fails or you correct the agent. They are off until you install them, and staxtrace works without them.

```sh
stax hooks install --inject            # for this project
stax hooks install --inject --scope user   # for every project
stax hooks status
stax hooks uninstall
```

`--dry-run` shows what `install` would write. Leave out `--inject` to only record. Restart Claude Code, or start a new session, for a change to take effect.

Only Claude Code has hooks that fit. For Codex and others there is [the note in `AGENTS.md`](#the-note-in-claudemd-and-agentsmd).

## What the agent is told

With `--inject`:

| When | The agent gets |
|---|---|
| A session starts | the latest sessions in this project |
| You send a prompt that names something, like `daily_mart` or `release.yml` | what earlier sessions in this project said about it |
| It is about to edit a file | what went wrong when this file was edited before |
| It is about to run a command on a file | the same, for the file the command names |

Messages sent to this machine with `stax msg` are handed over once, at the next prompt or tool use. If there is nothing to say, nothing is added. Each text is kept short: up to about 400 tokens at the start of a session, 200 at a prompt, and 600 for a file's history.

A warning about a file looks like this:

```
[staxtrace memory] risky.py has failure history (2 failed and 1 reverted of 7 past sessions touching it). Recent trouble:
  • 2026-05-17  failed: that broke the build — please look again
  • 2026-05-12  reverted: git checkout undid the change
Full history: `stax memory file /path/to/risky.py --json`.
```

A hook never blocks a tool and never holds the agent up for long: the lookup of a file's history is given 1.5 seconds (`STAXTRACE_RECALL_TIMEOUT` sets another limit, in seconds), every other hook 2. A slow store or any error means that nothing is said.

### Fewer reminders, and one more kind

With `stax cfg set proactive_enabled true` the reminders are counted: at most three per session, none twice, and none you dismissed in the dashboard. The agent is then also told when you often run a command right after the one it just ran. `stax cfg ls` shows the limits.

## What is recorded

| When | Recorded as |
|---|---|
| A shell command fails | `failure` |
| Your prompt reads like a correction | `correction` |
| The agent finishes its turn | `boundary` |
| Claude Code compacts the conversation | `snapshot` |

Successful commands and ordinary prompts are not recorded. `stax memory worked` and the warnings above use these records to tell what went well. Without them, they judge by the transcripts.

A record holds the time, the folder, the session, the exit code, one shortened line of the error, the word that made a prompt look like a correction and its length, and for the last two the session's totals. It does **not** hold your prompt, the command or its output, unless you install with `--capture-content`. It is kept in the table `captured_events` of your store and never leaves your computer.

## What is written where

`install` adds its entries to `.claude/settings.json` in the project (in the root of the git repository), or to `~/.claude/settings.json` with `--scope user`. Other tools' hooks stay as they are, and the file is saved as `settings.json.bak.<time>` first. Running it again changes only what your options change.

Each entry runs `stax-hooks run staxtrace-…`. `stax-hooks` is installed next to `stax` and has to be on the `PATH` that Claude Code sees. If hooks do nothing:

1. `stax hooks status` shows which are installed, and which are out of date.
2. `stax hooks repair` puts out-of-date entries right. `--scope all` looks through every project in your home folder.
3. `which stax-hooks` in the shell from which you start Claude Code must find it.

## The note in `CLAUDE.md` and `AGENTS.md`

```sh
stax guide install                 # in this project
stax guide install --scope user    # in ~/.claude/CLAUDE.md
```

adds a few lines that tell an agent which `stax memory` commands there are and when to use them. This works with every agent that reads `AGENTS.md` or `CLAUDE.md`. The lines stand between two marks, so `install` can update them and `uninstall` removes them without touching the rest of the file.
