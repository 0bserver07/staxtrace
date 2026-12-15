# staxtrace: the Rust workspace

The engine behind `stax`: the command line, the dashboard server and the
program Claude Code runs for each hook.

## Build

```bash
cd rust
cargo build --release
```

The toolchain is pinned in `rust-toolchain.toml`. The build produces three
binaries in `target/release/`:

| Binary | What it is |
|---|---|
| `stax` | the command line |
| `stax-server` | the dashboard server (axum) |
| `stax-hooks` | the program Claude Code runs for each hook |

Keep them in one directory: `stax start` runs the `stax-server` beside it.

Everything they read is compiled in: the migrations, the rate card
(`assets/data/models.toml`), the skills and the dashboard build.
`stax-server --check` prints which copy is in use. To work on the dashboard, set
`STAX_STATIC_DIR` (or pass `--static-dir`) to a `vite build` output and the
server reads it from disk.

## Crates

| Crate | What it does |
|---|---|
| `stax-cli` | the `stax` command |
| `stax-server` | the HTTP API the dashboard calls |
| `stax-hooks` | the hook binary |
| `stax-core` | the store, its schema and migrations, the memory queries |
| `stax-etl` | ingest, pricing, the summary tables |
| `stax-adapters` | one reader per coding agent |
| `stax-reports` | reports shared by the CLI and the server |
| `stax-memory` | the JSON the memory commands print |
| `stax-sync` | sync between machines |
| `stax-wasm` | the WebAssembly build behind the browser demo in `demo/` |

## Checks

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --no-fail-fast
```

CI runs these on every push. Before writing a query against the store, read
`docs-site/src/content/docs/internals/performance.md`.

Comments in the code cite the Python implementation this was ported from by
file path. That code is on the `python-legacy` branch.
