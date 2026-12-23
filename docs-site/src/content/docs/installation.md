---
title: Installation
description: How to install staxtrace and open the dashboard.
---

:::note
staxtrace is the Rust workspace under `rust/`. Build it from source
(Rust 1.89+); prebuilt binaries are coming to GitHub Releases.
:::

## Install the Rust engine

```bash
git clone https://github.com/0bserver07/staxtrace
cd staxtrace/rust && cargo build --release
cargo install --path crates/stax-cli --path crates/stax-server --path crates/stax-hooks
stax hooks install
stax init
```

:::caution[Install all three binaries]
The build produces **three** binaries and the product needs all of them:

| binary | what it does |
| --- | --- |
| `stax` | the command you type |
| `stax-server` | the dashboard |
| `stax-hooks` | the injection fast path |

`stax` finds the other two *next to its own executable*. Install only `stax` and
`stax start` fails with `No such file or directory` — that is it looking for
`stax-server`, not a missing store or config.

Earlier revisions of these docs suggested symlinking `target/release/stax` onto
your `PATH`. Don't: it installs one third of the product and pins your `PATH` to
a build directory that the next `cargo clean` or branch switch empties. The
binaries carry every data file they read, so `cargo install` — or copying all
three into one directory — works from anywhere.
:::

`stax hooks install` is a separate step from installing the binaries, and it is
what makes staxtrace proactive: it registers the lifecycle hooks that surface
prior session context, and cross-machine messages from `stax msg send`, into a
live agent turn. Skip it and the CLI still answers every query you type by
hand — but nothing arrives on its own, and an inbox message is never delivered.
The command is idempotent, backs the settings file up first, and only ever
touches its own entries. Verify with `stax hooks status`.

## Requirements

- **Rust 1.89 or newer**, to build from source
- An existing `~/.claude/` directory from having used [Claude Code](https://claude.ai/code). Adapters for more coding agents are on the way.

## Launch the dashboard

```bash
stax init
```

This:

1. Ingests every session under `~/.claude/projects/` into a local SQLite store at `~/.staxtrace/store.db`.
2. Starts the dashboard server at `http://127.0.0.1:8081` (or the next free port).
3. Opens the dashboard in your default browser.

Use `Ctrl+C` to stop.

## Common first-run commands

```bash
stax status          # one-liner: today and this month
stax today           # today's usage per project
stax month           # this month's usage per project
stax report -p 7days # custom date-ranged report
stax --help          # everything else
```

If port 8081 is taken, configure a different one:

```bash
stax cfg set port 8099
stax init
```

## Where things live

| Path | Purpose |
|---|---|
| `~/.staxtrace/store.db` | SQLite session store (can be several GB once populated) |
| `~/.staxtrace/config.json` | Your persistent settings (port, filters, etc.) |
| `~/.staxtrace/cache/pricing.json` | Cached model pricing from LiteLLM |
| `~/.claude/` | Read-only source data — staxtrace never writes here |

To start over from scratch, delete `~/.staxtrace/store.db` and run `stax reindex`.

## Upgrade

```bash
git pull && cd rust && cargo build --release
cargo install --path crates/stax-cli --path crates/stax-server --path crates/stax-hooks
```

The ingest
pipeline is incremental, so re-running `stax init` after an upgrade only
processes new or changed session files.

## Install from source

See the [Development guide](/staxtrace/dev-guide/) for source setup, which additionally requires Node 18+ to build the React dashboard.
