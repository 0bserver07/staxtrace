# Contributing to staxtrace

Bug reports, fixes and new agents are welcome. For a larger change, open an issue
first so we can agree on the shape.

## Build it

You need [rustup](https://rustup.rs). The toolchain is pinned in
`rust/rust-toolchain.toml`, and rustup installs it on the first build.

```bash
git clone https://github.com/0bserver07/staxtrace.git
cd staxtrace/rust
cargo build
target/debug/stax --version
```

This builds three programs: `stax`, `stax-server` and `stax-hooks`. They find each
other by being in the same folder.

To try a build without touching your own data, give it another data folder:

```bash
target/debug/stax start --data-dir /tmp/stax-dev --port 8099
```

It still reads the session logs of the agents on your machine. It never writes
to them.

## The dashboard

The dashboard is a React app in `ui/`. The built files are committed under
`rust/assets/static/react` and compiled into `stax-server`, so you only need Node
to change them.

```bash
cd ui
npm ci
npm run dev      # http://localhost:5175, with the API from a stax start on port 8081
npm run build    # writes rust/assets/static/react; commit the result
node --test tests/services/*.test.ts
```

## Before you open a pull request

```bash
cd rust
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

- Branch from `main`.
- Add a test for what you fixed or added.
- Describe a change users will notice under `## [Unreleased]` in `CHANGELOG.md`.
- Leave version numbers alone. The maintainer sets them at release time.
- Use invented sessions in tests and examples. Never commit a real transcript:
  they hold paths, names and keys.

## Adding an agent

[docs/adapters.md](docs/adapters.md) explains what an adapter does and lists every
file it touches.

## Where things are

| Folder | What it holds |
|---|---|
| `rust/crates/stax-cli` | the `stax` command |
| `rust/crates/stax-server` | the dashboard's API, and the dashboard itself |
| `rust/crates/stax-hooks` | what Claude Code runs before edits and at the end of a session |
| `rust/crates/stax-adapters` | one reader per agent |
| `rust/crates/stax-etl` | token counts, prices, daily summaries, and the background watcher |
| `rust/crates/stax-core` | the store: its tables and the questions asked of it |
| `rust/crates/stax-memory` | search over past sessions |
| `rust/crates/stax-reports` | cost reports, waste checks, exports |
| `rust/crates/stax-audit` | `stax audit` |
| `rust/crates/stax-sync` | sync between your own machines |
| `rust/crates/stax-wasm` | the read-only questions, for a browser |
| `ui` | the dashboard's source |
| `docs-site` | the documentation site |

Many comments compare the code with "the reference" or quote Python. staxtrace
began as a Python tool, and those notes record behaviour that was kept on purpose.
