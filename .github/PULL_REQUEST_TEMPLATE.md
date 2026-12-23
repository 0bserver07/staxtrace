<!--
Thanks for the PR. Keep the description tight — reviewers read dozens of these.
Delete sections that don't apply rather than leaving them empty.
-->

## Summary

- <!-- 1-3 bullets on what this PR does -->

## Motivation

<!-- Why this change? Link the issue it closes (e.g. "Closes #42") or describe the problem. -->

## Test plan

How you verified this works. Check what applies:

- [ ] `cargo test --workspace` passes locally
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` is clean
- [ ] Manually exercised the affected CLI command or UI path
- [ ] Added or updated tests covering the change

## Checklist

- [ ] `CHANGELOG.md` has a line under `[Unreleased]` if users will notice the change
- [ ] Docs updated if behaviour changed (README, `docs/`, or `docs-site/`)
