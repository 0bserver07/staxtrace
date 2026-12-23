# Skills

A skill is a short text that tells a coding agent when to do something and how. staxtrace brings some that make an agent look into your past sessions at the right moment, and it can write more for a project from what happened in it.

## Install the ones that come with it

```sh
stax skills install
```

writes them to `~/.claude/skills/`, where Claude Code finds them in every project. Start a new session for it to see them.

| Skill | The agent uses it |
|---|---|
| `staxtrace-memory` | before it changes a file or runs something big, and when you mention an earlier decision |
| `check-prior-work` | at the start of a task in a known project |
| `find-related-sessions` | when you name a file |
| `recall-past-decisions` | when you ask why something is the way it is |
| `resume-agent-sessions` | when you want to go on with an earlier session, of any agent |

The first covers most of what the next three do. Delete the folders of those you don't want.

Running the command again leaves a skill you have edited alone and says so. `--force` replaces it. `stax init --install-skills` does the same and then starts the dashboard.

### Other agents

A skill is the same file for every agent that supports them. Say where yours looks:

```sh
stax skills install --dest ~/.agents/skills
```

For an agent without skills there is `stax guide install`: it adds the same advice to `AGENTS.md` and `CLAUDE.md`, see [`hooks.md`](hooks.md#the-note-in-claudemd-and-agentsmd).

## Skills from your own history

```sh
stax recommend skills        # what you do again and again in this project
stax skills generate --dry-run
stax skills generate
```

`generate` looks through the project's sessions and writes a skill for each habit it finds in at least five of them:

| Kind | Example |
|---|---|
| `canonical-test-command` | the command that runs this project's tests |
| `always-runs-X-after-Y` | a command that follows certain edits |
| `uses-tool-flag-combo` | the options a tool is always called with here |
| `avoids-X` | a command you keep correcting |
| `never-touches-paths` | a file you keep the agent away from |

They are written to `.claude/skills/auto-*/` in the current folder. Nothing is sent anywhere and no model is asked: the patterns come from counting.

`stax recommend skills` only lists what it finds, each with the command that writes that one skill.

Useful options of `generate`:

| Option | |
|---|---|
| `--project NAME` | Another project than the one you are in |
| `--min-occurrences N` | In how many sessions a habit must appear (5) |
| `--window 60d` | How far back to look (90 days; `all` for everything) |
| `--kind KIND` | Only this kind. Can be given more than once |
| `--scope user --projects A,B` | Look through several projects and write to `~/.claude/skills/` |

`stax skills list` shows the generated skills, and `stax skills clean --yes` removes them. Both know them by the line `auto_generated: true` in the file, so your own skills are never touched. A generated skill that is written again is saved as `SKILL.md.bak` first.

## If a skill does nothing

- The file has to be `<skills folder>/<name>/SKILL.md`.
- `stax` has to be on the `PATH` the agent sees, and the store must have something in it: `stax etl status`.
- The agent chooses by the `description` at the top of the file. If it uses a skill too rarely or too often, change that text.
