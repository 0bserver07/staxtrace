---
title: Development guide
description: Hack on staxtrace locally.
---

# Developing staxtrace

staxtrace is a Rust workspace in `rust/`, with the React dashboard in `ui/` and
this site in `docs-site/`.

## Prerequisites

- The Rust toolchain pinned in `rust/rust-toolchain.toml`. With rustup, the first
  `cargo` command installs it.
- Node.js 22 or newer, for the dashboard and this site.

## Build

```bash
cd rust
cargo build --release
```

That builds three binaries in `rust/target/release/`:

| Binary | What it is |
|---|---|
| `stax` | the command line |
| `stax-server` | the dashboard server |
| `stax-hooks` | the program Claude Code runs for each hook |

Keep the three in one directory: `stax start` runs the `stax-server` beside it.

## Layout

```
rust/crates/
  stax-cli/        the stax command
  stax-server/     the HTTP API the dashboard calls (axum)
  stax-hooks/      the hook binary
  stax-core/       the store, its schema and migrations, the memory queries
  stax-etl/        ingest, pricing, the summary tables
  stax-adapters/   one reader per coding agent
  stax-reports/    reports shared by the CLI and the server
  stax-memory/     the JSON the memory commands print
  stax-sync/       sync between machines
  stax-wasm/       the WebAssembly build behind the browser demo
rust/assets/       migrations, the rate card, skills and the dashboard build,
                   compiled into the binaries
ui/                the dashboard (React, TypeScript)
docs-site/         this site (Astro Starlight)
```

## Checks

CI (`.github/workflows/rust.yml`) runs these on every push:

```bash
cd rust
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --no-fail-fast
```

See [Tests](/staxtrace/tests/) for the dashboard's tests.

## Dashboard

```bash
cd ui
npm ci
npm run typecheck
npm run build      # writes rust/assets/static/react/, which stax-server embeds
```

For frontend work, set `STAX_STATIC_DIR` to a build output and the server reads
the dashboard from disk instead of the copy compiled into it.

## This site

```bash
cd docs-site
npm ci
npm run dev
```

It deploys from `main` (`.github/workflows/docs.yml`).

## Data

The store lives in `~/.staxtrace/`; `STAXTRACE_HOME` moves it. Read
[Performance](/staxtrace/internals/performance/) before writing a query against
it: one shape reads the whole history.

## Releases

Version numbers and releases are the maintainer's.
