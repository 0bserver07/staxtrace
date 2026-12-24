---
title: Tests
description: Test suite layout and how to run tests.
---

# Tests

## Rust

```bash
cd rust
cargo test --workspace --no-fail-fast
```

Unit tests sit beside the code they test; integration tests are in each crate's
`tests/` directory. CI runs the same command on Linux, with `cargo fmt --check`
and `cargo clippy --workspace --all-targets -- -D warnings`. A few tests assume
Linux paths and fail on macOS.

The JSON the memory commands print is a contract: `contracts/` holds its schemas
and golden fixtures, and the tests fail when the output stops matching them.

## Dashboard

```bash
cd ui
npm run typecheck
node --test tests/services/*.test.ts
```
