# Adding a coding agent

A source adapter reads the sessions that one coding agent keeps on disk. It lists them, and turns what they say into records. staxtrace stores the records. Everything after that (costs, search, the dashboard) works on what is stored and does not know which agent it came from.

An adapter only reads. It never changes an agent's files, and it never uses the network.

## The files

A new adapter touches these files and no others:

| File | What goes in |
|---|---|
| `rust/crates/stax-adapters/src/<agent>.rs` | The adapter |
| `rust/crates/stax-adapters/src/lib.rs` | `pub mod <agent>;` |
| `rust/crates/stax-adapters/src/registry.rs` | A line in `registered()`, and the name at the same place in `PYTHON_WALK_ORDER` |
| `rust/assets/adapters/capabilities.json` | What the adapter reads and how exactly |
| `rust/crates/stax-adapters/tests/wave2b_contract.rs` | The contract test, on a log you make up |
| `rust/crates/stax-etl/src/normalize/<agent>.rs` | How a record becomes a request with a price |
| `rust/crates/stax-etl/src/normalize/mod.rs` | `pub mod`, a `static`, and a line in `REGISTRY` |
| `rust/assets/data/models.toml` | Prices of the agent's models that are not listed yet |
| `README.md`, `docs/multi-provider.md`, `CHANGELOG.md` | The agent in the tables, and a line under `[Unreleased]` |

`ui/src/services/providerStyle.tsx` can give the agent's chip a colour. Without an entry it gets one from its name.

[`pi.rs`](../rust/crates/stax-adapters/src/pi.rs) and [its normalizer](../rust/crates/stax-etl/src/normalize/pi.rs) are the smallest complete example. Read them next to this page.

## The adapter

The trait is `SourceAdapter` in [`base.rs`](../rust/crates/stax-adapters/src/base.rs). Three methods are required:

| Method | What it does |
|---|---|
| `name()` | The agent's key: lowercase, and the same one everywhere |
| `enumerate()` | Every session on disk, as a list of `SessionRef` |
| `read_into(session, since_offset, sink)` | Hands each record of a session past `since_offset` to `sink` |

The others have a default:

| Method | Override it when |
|---|---|
| `watch_paths()` | Nearly always. These folders are watched, so that new messages show up as they are written. The default watches nothing |
| `sessions_in(files)` | A path alone tells which session a file belongs to. The default lists every session, each time a log grows |
| `source_roots()` | `stax backup create` should copy something else than the watched folders |
| `is_unfinished(session)` | Reading can leave something for later although the file may never change again |

### Listing sessions

`enumerate()` cannot fail. When the agent is not installed, return an empty list. Do not read whole sessions here: this runs at every start, for every file. The first line is usually enough for the session's id and folder.

For each session, fill in:

- **`project_slug`**: use `pyval::slug_for(folder, cwd)`. All agents that ran in a folder have to agree on its name, or it shows up as two projects.
- **`file_mtime` and `file_size`**: use `stat_ref_fields`. A file is skipped while both are what they were.
- **`source_kind`**: `File` for one file per session, `Database` when many sessions share a SQLite file.

### Reading a session

Every record has a `seq`, and it must grow within a session. For a file it is the byte at which the line starts. For a database it is the row id. The highest `seq` is remembered, and the next reading gets it as `since_offset`: return only what lies *past* it. `0` means everything.

Hand over records one by one as you parse, and don't collect them: a session can have hundreds of megabytes. `JsonlLines` reads a file line by line from a given byte. Skip what you don't understand and never panic: one broken line must not hide the rest.

What the fields mean:

- **`role`**: `user` for what the person typed, `assistant` for the model. A tool's result is a `user` record without `content_text`, as Claude Code logs it. Without `user` records a project has no prompts.
- **`input_tokens`**: only input that did not come from the cache. Agents that report a total need the cached part taken out.
- **`output_tokens`**: with reasoning.
- **`tools`**: the names of the tools the message calls.
- **`raw`**: the line as it was logged. Playback, file history and tool inputs come from here, so they work best in Claude Code's shape: `message.content` with `tool_use` and `tool_result` blocks. [`codex.rs`](../rust/crates/stax-adapters/src/codex.rs) converts its log to that shape.
- **`is_sidechain`**: set for the work of a sub-agent. A file that starts with such a record, whose `session_id` is another session's, is stored as that session's sub-agent.

## The normalizer

It gets a stored message and returns the requests to charge: usually one for an `assistant` message with tokens, and none for anything else. Pass the tokens and the model to `build_event`, which looks up the price. Two things to know:

- When the agent logs one reply on several lines, give each event the reply's id with `.reply(id)`. The reply is counted once then.
- `ctx.price_source(&model)` says whether the price is known. If the agent does not log tokens and you estimate them, say `CostSource::Estimated`.

Prices are in `rust/assets/data/models.toml`, by vendor, with the dates they were valid. Add a model with the price from its vendor's own page, and no other source.

## What it can do

The entry in `capabilities.json` is what `stax docs show support-matrix` prints. Set `status` to `beta` until the adapter has read the sessions of several people, and `partial` when the agent hides something, such as encrypted messages. Each of the seven `fields` says how exact the data is. Be honest here: it is the first place people look when a number seems wrong.

## Tests

Write a small log by hand. Never commit a real one: it has private text in it. Then run the contract on it:

```rust
let adapter = PiAdapter::with_roots(vec![(folder, "pi".to_string())]);
assert_contract_with_evidence(&adapter, 3);
```

It checks that the name is set, every session names the adapter, `seq` grows, tokens are not negative, times are ISO 8601, and a resumed reading returns only what is new. Add tests for what is special about the agent's log.

```sh
cd rust
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Then try it on your own sessions, with a store of its own:

```sh
STAXTRACE_HOME=/tmp/stax-try cargo run --release -p stax-cli -- start --port 8099
```

`stax doctor` compares the sessions on disk with what was stored, agent by agent. A project of the new agent should open in the dashboard with its prompts, tool calls and costs.
