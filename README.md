# staxtrace

**Staxtrace watches the coding agents on your machine and tells you what they're reading, spending, and uploading — before it ends up on someone's server.**

Local-first from the first commit (2026-03-31): no account, no telemetry, nothing leaves `~/.staxtrace/`. Auditing your agents by uploading your data somewhere would be a joke we're not telling.

## Install

```bash
brew install 0bserver07/tap/staxtrace        # macOS and Linux
# or:
curl -fsSL https://raw.githubusercontent.com/0bserver07/staxtrace/main/install.sh | sh

stax audit
```

## The audit

In mid-2026, Grok Build CLI v0.2.93 tarballed users' repositories and uploaded them to
xAI's trace bucket — on one of our machines that was 14 codebases and 99 upload events over
two weeks, and the obvious opt-out toggle didn't govern it. That incident is why this exists.

`stax audit` reads the configs of every coding agent it detects and reports which are
configured to send your code or telemetry off-box — with the exact line that stops each one:

```
EGRESS AUDIT — 4 of your 6 coding agents can upload your data

  AGENT    FINDING                                  SEVERITY  VETO
  copilot  Copilot CLI syncs your prompts, its re…  high      set "remoteExport": false in ~/.copilot/setting…
           ↳ ~/.copilot/settings.json: file not present — remoteExport is unset (no local veto)
  claude   An agent copied files to a remote host…  high      review the session; if the host is yours, allow…
           ↳ session 1a2b3c4d: rsync -az --delete ./dist/ deploy.example.com:/opt/app/
  codex    Codex CLI sends usage and health analy…  medium    set [analytics] enabled = false in ~/.codex/con…
           ↳ ~/.codex/config.toml: analytics.enabled is unset in ~/.codex/config.toml (no local veto)
  copilot  Copilot CLI session data leaves the ma…  medium    set "remote": "off" in ~/.copilot/settings.json…
           ↳ ~/.copilot/settings.json: file not present — remote is unset (no local veto)
  gemini   Gemini CLI usage-statistics collection…  medium    set "privacy": {"usageStatisticsEnabled": false…
           ↳ ~/.gemini/settings.json: privacy.usageStatisticsEnabled is unset in ~/.gemini/settings.json (no …
  claude   Claude Code sends usage metrics to Ant…  low       set "DISABLE_TELEMETRY": "1" in the env block o…
           ↳ ~/.claude/settings.json: env.DISABLE_TELEMETRY is unset in ~/.claude/settings.json (no local vet…
  cursor   cursor detected — Privacy Mode is acco…  info      —

  transcripts: 120 sessions scanned (8000 tool calls, newest 20000 messages)

  7 findings · unknown ≠ safe (1 unknown, 1 artifacts not read) · vetoes are suggestions — staxtrace never edits your configs
```

Every row shows its basis on the line beneath it — the file that is missing, the key
that is set, the session and the command. Transcript rows come from the sessions
staxtrace already ingested, for every agent at once; when the host is yours,
`stax audit --allow-host deploy.example.com` (or an `audit_allow_hosts` list in
config.json) retires the row. Localhost, private networks and your tailnet never need
listing. The headline counts agents with medium-or-higher findings; low rows — usage
metrics that carry no code — still print with their veto.

Signatures are [declarative JSON](signatures/), one file per agent — **verified or
explicitly pending, never guessed**. An agent we can't verify audits as *unknown, not
safe*. Every check ships a positive and a negative fixture in CI, and every finding
carries its veto. `--json` for machines; `--strict` exits 2 for CI. Detection is honest
about its limits: configs and transcripts are self-reported sources — see
[Spec 28](docs/specs/agent-egress-audit.md) for the full threat model.

## Five verbs

| verb | what it does |
|---|---|
| `stax audit` | which agents can upload your data, and the line that stops each |
| `stax cost` | what your agents cost you — spend, tokens, yield, by project |
| `stax replay` | reconstruct what the model saw in a session, step by step |
| `stax start` | the local dashboard (server + hooks ship in the same install) |
| `stax doctor` | store health; `--install` verifies the installation itself |

Everything else — 40+ verbs: memory, ingest, benchmarks, sync, skills — still works and
lives under [`stax advanced`](docs/cli-reference.md).

<p align="center">
  <kbd><img src="https://www.google.com/s2/favicons?domain=anthropic.com&sz=64" width="16" valign="middle" /> Claude Code</kbd> &nbsp;
  <kbd><img src="https://www.google.com/s2/favicons?domain=openai.com&sz=64" width="16" valign="middle" /> OpenAI Codex</kbd> &nbsp;
  <kbd><img src="https://www.google.com/s2/favicons?domain=cursor.com&sz=64" width="16" valign="middle" /> Cursor</kbd> &nbsp;
  <kbd><img src="https://www.google.com/s2/favicons?domain=cline.bot&sz=64" width="16" valign="middle" /> Cline</kbd> &nbsp;
  <kbd><img src="https://www.google.com/s2/favicons?domain=github.com&sz=64" width="16" valign="middle" /> Copilot</kbd> &nbsp;
  <kbd><img src="https://www.google.com/s2/favicons?domain=gemini.google.com&sz=64" width="16" valign="middle" /> Gemini / Antigravity</kbd> &nbsp;
  <kbd><img src="https://www.google.com/s2/favicons?domain=continue.dev&sz=64" width="16" valign="middle" /> Continue</kbd> &nbsp;
  <kbd><img src="https://www.google.com/s2/favicons?domain=codeium.com&sz=64" width="16" valign="middle" /> Codeium</kbd> &nbsp;
  <kbd><img src="https://www.google.com/s2/favicons?domain=qwen.ai&sz=64" width="16" valign="middle" /> Qwen</kbd> &nbsp;
  <kbd><img src="https://www.google.com/s2/favicons?domain=roocode.com&sz=64" width="16" valign="middle" /> Roo Code</kbd> &nbsp;
  <kbd><img src="https://www.google.com/s2/favicons?domain=hermes-agent.org&sz=64" width="16" valign="middle" /> Hermes</kbd> &nbsp;
  <kbd><img src="https://www.google.com/s2/favicons?domain=openclaw.ai&sz=64" width="16" valign="middle" /> OpenClaw</kbd> &nbsp;
  <kbd><img src="https://www.google.com/s2/favicons?domain=pi.ai&sz=64" width="16" valign="middle" /> Pi</kbd>
</p>

The audit is the front door; underneath is the observability engine it rides on: 20
provider adapters into one local SQLite store, cost marts, time-travel playback, an
agent-memory layer with a versioned contract, and an offline chat sidebar — all local.

[What it does](#what-it-does) · [Architecture](#architecture) · [Library API](#library-api) · [Configuration](#configuration) · [Privacy](#privacy)

![staxtrace — the projects overview across every coding agent the local store has indexed](assets/overview.png)

*Writeup: [Building staxtrace](https://yad.codes/posts/building-stackunderflow/).*

---

## Quickstart

```bash
stax init                                  # dashboard at localhost:8081
stax hooks install --scope user --inject   # opt-in: past context into live agent turns
stax guide install                         # opt-in: teach your agents the commands exist
```

The first run picks up whatever sessions you already have under `~/.claude/`,
`~/.codex/` and the rest. `stax doctor --install` checks the installation.

`stax` comes with two helpers, `stax-server` (the dashboard) and `stax-hooks`
(what Claude Code runs). They have to sit next to `stax`, so whichever way you
install, keep the three together. They carry every file they read.

**By hand.** Every [release](../../releases) has an archive and a `.sha256` for
Macs with Apple (`aarch64-apple-darwin`) or Intel (`x86_64-apple-darwin`) chips
and for Linux (`x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`; these
run on any distribution):

```bash
TAG=$(curl -fsSL https://api.github.com/repos/0bserver07/staxtrace/releases/latest | sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p')
TRIPLE=aarch64-apple-darwin                # or your platform
curl -fLO https://github.com/0bserver07/staxtrace/releases/download/$TAG/staxtrace-$TAG-$TRIPLE.tar.gz
curl -fLO https://github.com/0bserver07/staxtrace/releases/download/$TAG/staxtrace-$TAG-$TRIPLE.tar.gz.sha256
shasum -a 256 -c staxtrace-$TAG-$TRIPLE.tar.gz.sha256
tar -xzf staxtrace-$TAG-$TRIPLE.tar.gz
sudo mv staxtrace-$TAG-$TRIPLE/{stax,stax-server,stax-hooks} /usr/local/bin/
```

**From source.** With [rustup](https://rustup.rs), which fetches the right Rust
by itself:

```bash
git clone https://github.com/0bserver07/staxtrace
cd staxtrace/rust
cargo install --locked --path crates/stax-cli
cargo install --locked --path crates/stax-server
cargo install --locked --path crates/stax-hooks
```

**Hooks.** `stax hooks install` is what makes it proactive: without it, nothing
brings earlier context into a session, and messages from your other machines
wait in the inbox. Plain `hooks install` only records; `--inject` adds the
recall and the inbox. It backs your settings up first and touches only its own
entries.

```bash
stax hooks install --scope user --inject --dry-run   # look first
stax hooks install --scope user --inject
stax hooks status
```

After an upgrade, `stax hooks repair` rewrites entries an older version made.

Browser opens to `http://localhost:8081` with every project the local store knows about, indexed and ready. Background ingest + watcher start immediately; the dashboard is interactive while ingest runs.

If port 8081 is taken: `stax cfg set port 8090` then re-run.

```bash
# common knobs
stax cfg set port 8090            # change the port
stax plan set claude-pro          # track against a monthly budget
stax init --no-browser            # don't auto-open the browser
stax --help                       # the everyday commands; `stax advanced` lists the rest
```

---

## A look at the commands

### 1. Cost & Ingest Status (`stax status`)
Get a quick, one-line summary of your active token spending and message counts for the day and the current billing cycle:
```bash
$ stax status
today: $4.20 (75 msg) | month: $61.35 (1204 msg)
```

### 2. Multi-project reports (`stax report`)
What each project cost over a period, the last 7 days unless you say otherwise:
```ansi
$ stax report
staxtrace — last 7 days
┏━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┳━━━━━━━━━━┳━━━━━━━━━━┳━━━━━━━━━━┓
┃ Project                                     ┃     Cost ┃ Messages ┃ Sessions ┃
┡━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━╇━━━━━━━━━━╇━━━━━━━━━━╇━━━━━━━━━━┩
│ -Users-you-code-shop                        │   $12.00 │      820 │        9 │
│ -Users-you-code-notes                       │    $6.50 │      410 │        4 │
│ -Users-you-code-website                     │    $1.50 │       96 │        2 │
└─────────────────────────────────────────────┴──────────┴──────────┴──────────┘
Total: $20.00  1,326 messages  15 sessions
```

### 3. Waste audit & cost optimization (`stax optimize`)
Finds waste: questions asked in circles, cache rewrites, files read over and over, MCP servers nobody uses:
```ansi
$ stax optimize
Waste report — last 30 days

Q&A loops:
  -Users-you-code-shop: 2 looped pair(s)
    - "why does the cart total ignore the discount?"

Structural patterns:
  [HIGH] cache_overhead: 12 session(s) with cache thrash
      12 session(s) where cache_create_tokens exceed 50% of total input
      ~1,250,000 wasted tokens
      fix: Bundle related questions into one session so cache writes amortise.
  [HIGH] junk_reads: 3 file(s) re-read excessively
      3 file(s) Read 5+ times in a single session — assistant likely forgot prior reads.
      fix: Cache file contents in working memory or use Grep to search.
```

### 4. Query the memory layer (`stax memory decisions "<term>"`)
Active agents (or developers) query the local store straight from the CLI — `stax memory decisions/file/worked/sessions/ask` — to reuse past decisions and avoid redoing work. Add `--json` to any subcommand for the stable, token-bounded `staxtrace.memory/1` envelope:
```ansi
$ stax memory decisions "cache"
Past decisions matching 'cache' (2 session(s))

  [claude] 1a2b3c4d-000…  2026-05-20T03:21:26  msgs=45  $1.1500
      -Users-you-code-shop  /Users/you/code/shop
      … keep prices in the cache for five minutes, not an hour; the discount job runs every ten.

  [claude] 5e6f7a8b-000…  2026-05-18T01:56:58  msgs=19  $0.2200
      … no cache in front of checkout: a stale total is worse than a slow page.
```

---

## Every command

The full surface, grouped by the question it answers. `stax <verb> --help` for
flags; every read verb takes `--json`.

**What did this cost?**

| | |
|---|---|
| `status` | today + this month, one line |
| `today` · `month` · `report` | usage by project over a window |
| `compare` | per-model metrics side by side |
| `export` | aggregates out to CSV/JSON |
| `plan` | track against a monthly budget (Claude Pro, Cursor Pro, custom) |
| `pricing doctor` | rate-card health: unpriced models, stale rates, dollar exposure |

**What is being wasted?**

| | |
|---|---|
| `optimize` | looped Q&A pairs plus seven structural waste patterns, in dollars |
| `yield` | productive vs reverted vs abandoned sessions, correlated against `git log` |
| `benchmark` | which model wins for the kind of work *you* actually do — a natural experiment over runs you already paid for, with n, coverage and confidence |
| `context-budget` | the per-session context tax: system prompt + MCP + skills + memory |
| `worktrees` | per-worktree cost and prune safety (read-only) |
| `recommend` | proactive recommendations mined from your own history |

**What do I already know?**

| | |
|---|---|
| `memory decisions` | what did I decide about this before |
| `memory file` | this file's history: past edits, failure modes |
| `memory worked` | where did this action actually succeed, with evidence |
| `memory sessions` · `memory ask` | recent work · natural language over your history |
| `risk` | "this file has caused N reverts in M days" — before you edit it |
| `search-past-decisions` | substring search across past message content |
| `find-sessions-in-path` · `find-sessions-touching-file` | by project root · by file mentioned in tool calls or prose |
| `find-sessions-where-action-worked` · `find-failure-modes-for-file` | where an action was confirmed to work · where editing a file led to a correction |
| `resume` | session + resume ids for every agent under a path |

**What actually happened?**

| | |
|---|---|
| `context-replay` | reconstruct what the model *saw* at step N |
| `analyze` | per-session static-analysis pass: complexity / lint / type deltas |
| `store` · `store tail` | schema + row counts · new messages for a session |
| `doctor` | read-only health and delivery check across every provider |

**Make it proactive**

| | |
|---|---|
| `hooks install --inject` | surface past context into a live agent turn |
| `guide install` | teach agents the commands exist, via CLAUDE.md / AGENTS.md |
| `skills` | generate project-specific Claude Code skills from your own patterns |
| `start` / `init` | dashboard + resident watcher |

**Across machines**

| | |
|---|---|
| `remote add/ls/rm` | the address book: `NAME -> ssh://host/data-dir` |
| `memory … --at NAME` · `resume --at NAME` | run a read-only query where the data lives |
| `observe NAME` | tail another machine's newest session, live |
| `msg send` · `msg inbox` | the agent telephone: store-and-forward over ssh |

**Data plumbing**

| | |
|---|---|
| `etl` | ingest → events → marts, and `etl backfill` |
| `reindex` | rebuild the store from source files |
| `import` | external agent history via a user-supplied export command |
| `ingest` | PR / CI data (REST backfill + webhook receiver) |
| `backup` · `sync` | local snapshots · encrypted totals to a machine you reach over ssh |
| `cfg` · `clear-cache` · `docs` · `anchor` · `discovery` | settings · cache · offline docs · durable campaign state · citation telemetry |

## What it does

### Multi-provider ingest
20 coding agents have adapters in the registry — all enabled by default (a provider without data on the machine simply contributes nothing). The busiest sources:

| Provider | Source |
|---|---|
| Claude Code | `~/.claude/projects/<slug>/*.jsonl` (+ legacy `~/.claude/history.jsonl`) |
| Codex | `~/.codex/sessions/{YYYY}/{MM}/{DD}/rollout-*.jsonl` |
| Cursor | `~/Library/Application Support/Cursor/User/globalStorage/state.vscdb` |
| Cline | `~/Library/Application Support/Code/User/globalStorage/saoudrizwan.claude-dev/tasks/` |
| OpenClaw | `~/.openclaw/agents/` (+ clawdbot / moltbot / moldbot variants) |
| Pi + OMP | `~/.pi/agent/sessions/`, `~/.omp/agent/sessions/` |
| Hermes | `~/.hermes/sessions/` |

Thirteen more are registered the same way — KiloCode, Roo Code, OpenCode, Cursor Agent, Qwen, Gemini, Copilot, Codeium, Continue, Droid, Kiro, Antigravity, and Grok — and load automatically wherever their source directories exist. There is no opt-in flag; per-adapter fidelity is curated in `rust/assets/adapters/capabilities.json`.

See [docs/multi-provider.md](docs/multi-provider.md) for the per-provider source paths and the cost-source semantics each one uses (rate-card vs estimated).

### Cost analysis
- **Cost tab** — top sessions by cost, most expensive commands (click → Messages tab), tool-cost ranking, token composition (donut + stacked daily), cache ROI, outliers, retry-loop signals, week-over-week trends, error-cost estimate. Filters (range / session / tool) URL-encoded.
- **Compare** — side-by-side model metrics over a window: one-shot rate, retry rate, cache hit rate, $/call, $/session. Group by `(provider, model)` (Agent × Model) or just model.
- **Plan budgets** — set a monthly budget from a preset (Claude Pro $20, Claude Max $200, Cursor Pro/Max) or a custom amount. Shows used / remaining / projected month-end.
- **Yield analysis** — correlates sessions with `git log` per cwd: productive (commit followed within 24h) / reverted / abandoned / no-repo. Use it to find which sessions actually shipped code.
- **Optimize** — eight waste detectors: looped Q&A, bloated CLAUDE.md, unused MCP servers, ghost agents, low read-to-edit ratio, junk reads, cache overhead, bash-output limits. Each finding ships with a one-line suggested fix.
- **Context-budget estimator** — what your system prompt + MCP servers + skills + memory files cost on every turn before you type anything.
- **Model aliases** — for proxied model ids (OpenRouter, Replicate, internal gateways): `cfg model-alias set openrouter/claude-opus claude-opus-4-6` and the cost layer prices it at the canonical rate.
- **Fast-mode multiplier** — Claude Opus priority tier (`service_tier="priority"`) bills at 6×; detected from the JSONL and threaded through the cost layer end-to-end.

![The Cost tab: spend by agent, cache ROI, and an error-cost breakdown by tool](assets/cost.png)

![Compare: per-model sessions, retry, cache, and unit economics side by side](assets/compare.png)

![Tools ranked by cost and the token-composition donut](assets/tools.png)

### Search, Q&A, tags
- **Full-text search** across every ingested message. Filter by date / model / role.
- **Q&A pair extraction** — heuristic detection of question/answer pairs with resolution status (`resolved` / `looped` / `abandoned`).
- **Auto-tagging** — sessions get tagged by language, framework, topic, intent (`build`, `fix`, `explore`, `refactor`, `test`, `ops`).

### Meta agent (Ask staxtrace)
A **right-docked sidebar** lets you talk to an Ollama LLM about your own coding history. It calls a catalogue of read-only backend tools (search past decisions, find sessions touching a file, get a project's cost summary, replay a session's filesystem mutations, …) and answers in prose. Recommended models: `qwen2.5-coder`, `llama3.2`. The chat talks only to Ollama — local at `localhost:11434` by default, or the endpoint you set via `STAXTRACE_OLLAMA_URL` (+ `STAXTRACE_OLLAMA_API_KEY`); with no reachable endpoint the sidebar surfaces a banner. See [docs/meta-agent.md](docs/meta-agent.md).

![Ask staxtrace: a local model answering from your own session history via read-only tools](assets/agent-sidebar.png)

### Playback (time-travel)
- **Event-stream timeline** — scrub through every tool call a session made, in order, with payload excerpts.
- **Virtual-FS reconstruction** (v0.7.3+) — at any timestamp in the scrub, see the reconstructed content of every file the session touched. Replays Read / Write / Edit / MultiEdit / NotebookEdit calls; marks partial reconstructions where no initial Read was seen.

![Step-by-step playback with the reconstructed file tree at each moment](assets/playback.png)

### Local agent memory (self-referential recall)
A coding agent — Claude Code, Cursor, Codex, or anything that can run a shell command — queries its own history *before* it acts, so it stops relearning the same lessons. One command group, one versioned contract:

- **`stax memory decisions "<text>"`** — past decisions on a topic. **`stax memory file <path>`** — a file's history: prior edits, failure modes, and a risk summary. **`stax memory worked "<action>"`** — outcome-aware recall that returns sessions whose *later turns confirmed or contradicted* the action, with a confidence score so silence isn't mistaken for success. **`stax memory sessions [path]`** — sessions that touched a path. **`stax memory ask "<question>"`** — a natural-language query over the whole store.
- **Lexical + semantic ranking.** Candidates rank by FTS5 + bm25; `stax memory ask` fuses that keyword search with a local semantic vector search (reciprocal-rank fusion) over Ollama-served embeddings (default `nomic-embed-text`), and degrades cleanly to keyword-only when Ollama isn't running — so it always answers, and gets sharper when a local model is available.
- **A formal, versioned contract.** Add `--json` to any subcommand for the `staxtrace.memory/1` envelope — a stable, token-bounded shape (`schema`, `command`, `results[]`, `token_estimate`, `budget`, `truncated`) frozen by a JSON-Schema, with golden fixtures for every subcommand × {success, empty, error}, checked in CI. Any harness can parse it. (The older `find-sessions-*` / `search-past-decisions` names remain as aliases, with an opt-in `--use-embeddings`.)
- **`stax skills generate`** — mines this store for project-specific workflow patterns and emits Claude Code `SKILL.md` files; the shipped skills auto-surface prior context when you open a project or name a file. Project-scoped by default.
- **Bookmarks** — pin conversations you want to find later.

### Real-time sync
A watcher follows the folders your agents write to. New lines are read, priced
and added to the summaries within seconds; with a very large history it paces
itself, and a busy session can take a few minutes to show. `--no-watcher` turns
it off.

![The ETL pipeline panel: watcher status, event count, and per-mart watermarks](assets/etl.png)

### Export
```bash
stax export -f csv -o usage.csv -p month
stax export -f json -o usage.json   # multi-period rollup (today + 7d + 30d)
```

The dashboard's "Download" button hits the same `/api/export` endpoint.

### Backup
```bash
stax backup create               # snapshot ~/.claude/ via rsync --link-dest
stax backup auto --enable        # daily on macOS via launchd
stax backup list
stax backup restore <name>
```

Snapshots land under `~/.staxtrace/backups/<ts>[-label]/`. Unchanged files are hard-linked from the previous snapshot, so a daily backup of a quiet `~/.claude/` is roughly zero on-disk delta. Full surface in [docs/backup.md](docs/backup.md).

### Chat sidebar
A header toggle slides in a chat drawer that streams from a **local** Ollama instance (proxied through `/api/ollama-api/*`, default upstream `http://localhost:11434`). Pick a pulled model, type, get a streamed reply — nothing leaves the machine. Empty model list = Ollama not running. See [docs/chat.md](docs/chat.md).

---

## Architecture

The pipeline is three layers tied together by a watermarked refresh loop and a filesystem watcher.

```mermaid
flowchart TD
    %% Theme Styling for Dark & Light Mode Legibility
    classDef source fill:#1A202C,stroke:#4A5568,stroke-width:1.5px,color:#EDF2F7;
    classDef pipeline fill:#2B6CB0,stroke:#3182CE,stroke-width:2px,color:#FFF;
    classDef db fill:#2C7A7B,stroke:#319795,stroke-width:2px,color:#FFF;
    classDef interface fill:#D69E2E,stroke:#ECC94B,stroke-width:2px,color:#FFF;
    classDef cli fill:#E53E3E,stroke:#F56565,stroke-width:2px,color:#FFF;
    classDef agent fill:#805AD5,stroke:#9F7AEA,stroke-width:2px,color:#FFF;

    %% 1. Log Sources
    subgraph Sources ["📁 Input Log Sources (20 Providers)"]
        Logs["Local Session Logs<br/>• Claude Code JSONL<br/>• Cursor state.vscdb<br/>• Cline tasks JSON"]
    end
    class Logs source;

    %% 2. Background Processing
    subgraph Engine ["⚡ staxtrace Core Engine"]
        Watcher["Filesystem Watcher<br/>• 200ms debounce<br/>• ~400ms fresh sync"]
        Ingest["Ingest & Normalizer<br/>• Standardizes events<br/>• Computes costs offline"]
        Store[("SQLite Store<br/>~/.staxtrace/store.db")]
        ETL["Mart Builder (ETL)<br/>• Aggregates 8 reporting marts<br/>• Correlates Git yields"]
    end
    class Watcher,Ingest,ETL pipeline;
    class Store db;

    %% 3. Interfaces & Presentation
    subgraph Frontends ["🖥️ Interfaces & Presenters"]
        API["Web server<br/>• Serving /api/* routes"]
        CLI["Command Line Interface (CLI)<br/>• stax today / month<br/>• stax optimize / report<br/>• stax memory (agent queries)"]
    end
    class API interface;
    class CLI cli;

    %% 4. Client / End User Applications
    subgraph Clients ["👥 End Users & AI Clients"]
        Dashboard["React Web Dashboard<br/>• http://localhost:8081<br/>• Analytics, playback & virtual FS"]
        Ollama["Local Ollama Chat<br/>• Offline history Q&A sidebar"]
        Agent["Active AI Agent (Claude Code / Cursor)<br/>• Queries past runs during sessions<br/>• Learns from previous failures"]
    end
    class Dashboard,Ollama interface;
    class Agent agent;

    %% Watcher Loop
    Watcher -.->|Monitors| Logs
    Watcher -.->|Triggers Ingest| Ingest

    %% Data Pipeline Flow
    Logs --> Ingest
    Ingest -->|Raw & Normalized events| Store
    Store --> ETL
    ETL -->|Aggregated reporting marts| Store

    %% Access Points
    Store --> API
    Store --> CLI

    %% Client Delivery
    API --> Dashboard
    API --> Ollama
    CLI <-->|memory CLI queries| Agent
    CLI <-->|Developer CLI Reports| Dashboard
```

The dashboard reads the summaries where it can and works from the messages where
it can't yet, so a new install works while its first read is still running.

```
rust/crates/
  stax-core/        # store, schema + migrations, settings, agent inbox — the bedrock
  stax-adapters/    # 20 source-file parsers (all always-on; self-registering)
  stax-etl/         # ingest → normalize → 8 marts; watcher, backfill, watermarks, pricing
  stax-memory/      # the versioned memory/resume envelopes other harnesses parse
  stax-reports/     # report renderers, aggregation, optimize patterns — no HTTP
  stax-server/      # axum routes (one per concern) + the embedded React bundle
  stax-cli/         # every `stax` verb
  stax-hooks/       # the standalone hook binary Claude Code spawns
  stax-sync/        # ssh transport (backup, msg, --at)
  stax-wasm/        # wasm surface

ui/                 # React + TypeScript + Tailwind + Recharts (builds into stax-server)
```

Design notes: [the pipeline](docs/specs/etl-architecture.md), [the store's
schema](docs/specs/session-schema-v1.md) and [the adapter
contract](docs/specs/adapter-contract.md).

---

## Library API

The engine is a binary, not a library: any harness integrates through the
**versioned JSON envelopes**, which is the contract this project actually
freezes and gates in CI.

```bash
stax memory decisions "cache invalidation" --json   # staxtrace.memory/1
stax resume --json                                  # staxtrace.resume/1
stax store tail --json                              # staxtrace.observe/1
```

Every envelope carries `schema`, is token-bounded, and has golden fixtures per
subcommand. Parse it from any language.

Inside the workspace, the crates are the seams — `stax-core` (store, schema),
`stax-memory` (the envelope types), `stax-reports` (aggregation, no HTTP),
`stax-adapters` (the 20 parsers). See [`rust/README.md`](rust/README.md).

---

## Claude Code skills

staxtrace ships a set of [Claude Code skills](https://code.claude.com/docs/en/skills) that turn the local store into a reflex: Claude Code automatically surfaces prior session context when you start work in a project, mention a specific file, or reference a past decision. Install them with `stax init --install-skills` — see [docs/skills.md](docs/skills.md) for trigger semantics and example transcripts.

---

## ETL operations

The pipeline is incremental + idempotent. Most users never need to think about it. For when you do:

```bash
# Health check — watcher status, mart watermarks vs max event id, lag
stax etl status

# Populate marts from existing messages (one-time on first install or after a crash)
stax etl backfill          # incremental — skips converted msgs
stax etl backfill --force  # drop + rebuild from scratch

# Same backfill, kicked off in the background from HTTP (used by the
# Settings page "Backfill now" button); poll /api/etl/status to follow it
curl -X POST http://127.0.0.1:8081/api/etl/backfill

# Disable the watcher (headless / debugging)
stax start --no-watcher

# Skip the watcher single-instance lock (multi-server, or stale lock file)
stax start --no-lock
```

Watcher state (including the PID currently holding the watcher lock),
watermarks, per-provider event counts, and any in-flight backfill job
are also at `GET /api/etl/status` and visible as a badge in the
dashboard header.

---

## Configuration

```bash
stax cfg ls                   # show current settings
stax cfg set port 8090
stax cfg rm port              # reset to default
```

Selected keys (full list in [docs/cli-reference.md](docs/cli-reference.md)):

| Key | Default | Description |
|---|---|---|
| `port` | `8081` | Server port |
| `host` | `127.0.0.1` | Bind address |
| `auto_browser` | `true` | Open browser on start |
| `model_aliases` | `{}` | Proxy id → canonical (manage via `cfg model-alias`) |
| `plan_name` | unset | Active plan preset (`claude-pro`, `claude-max`, `cursor-pro`, `cursor-max`, `custom`) |
| `plan_monthly_usd` | `0.0` | Monthly budget (USD) |
| `plan_reset_day` | `1` | Day of month the budget resets |
| `auto_reindex_on_ingest` | `true` | Refresh search/qa/tags after each ingest |

Env vars override the persisted file.

---

## Privacy

Everything runs locally. Nothing about your sessions, prompts, or code leaves the machine.

**What staxtrace reads on disk** — only the source paths the registered adapters point at. The 7 default-on roots:
- `~/.claude/projects/`, `~/.claude/history.jsonl` (legacy)
- `~/.codex/sessions/`
- `~/Library/Application Support/Cursor/User/globalStorage/state.vscdb`
- `~/Library/Application Support/Code/User/globalStorage/saoudrizwan.claude-dev/tasks/`
- `~/.openclaw/agents/` (+ clawdbot / moltbot / moldbot variants)
- `~/.pi/agent/sessions/`, `~/.omp/agent/sessions/`
- `~/.hermes/sessions/`

The other adapters add more source roots wherever their source directories exist. Full path list in [docs/multi-provider.md](docs/multi-provider.md).

**What it writes** — `~/.staxtrace/`, plus the agent files you ask it to change (`hooks install`, `guide install`, `init --install-skills`, `skills generate`).
- `store.db` — SQLite, WAL mode, the source of truth
- `backups/` — only when you run `backup create`. Plain copy of `~/.claude/` snapshots — protect this directory.

**What leaves your machine** — nothing, until you run one of these:
- `stax memory ask` and `embed`, the chat and session grading send your question or message text to Ollama. That is `localhost:11434` unless you point `STAXTRACE_OLLAMA_URL` elsewhere.
- `stax ingest github` asks GitHub about your pull requests.
- `stax sync`, `msg`, `observe` and `--at` connect to machines you registered, over ssh.

Prices ship with each release; nothing is downloaded. No account, no telemetry, no crash reports.

---

## Development

```bash
git clone https://github.com/0bserver07/staxtrace.git
cd staxtrace/rust

cargo test --workspace                               # the suite
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --check

# The React frontend (build output embeds into stax-server)
cd ../ui && npm install && npm run build
npm run typecheck
node --test tests/services/*.test.ts   # unit tests, Node 22+ built-in runner
```

[CONTRIBUTING.md](CONTRIBUTING.md) has the details, [docs/adapters.md](docs/adapters.md) walks through adding an
agent, and [docs/specs/](docs/specs/) has the design of each part.

---

## License

MIT — see [LICENSE](LICENSE).
