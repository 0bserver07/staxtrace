# Releasing

Only the maintainer picks a version, and only the maintainer releases. Agents don't change version numbers, changelog headings or tags, see [`AGENTS.md`](../AGENTS.md).

## Before

1. `main` is green: every workflow passed for its last commit.
2. If anything under `ui/src` changed, the built dashboard in `rust/assets/static/react` was rebuilt (`cd ui && npm ci && npm run build`) and committed. The binaries contain what is in that folder.
3. If `.github/workflows/release.yml` changed, its pull request has built all four archives and started the dashboard from each. A pull request that changes this file runs the whole build and publishes nothing.

## The release

The version is in one place, `rust/Cargo.toml`. For a version `X.Y.Z`:

1. Set `version` under `[workspace.package]` in `rust/Cargo.toml`, and run `cargo check` in `rust/`, which writes it to `Cargo.lock`.
2. In `CHANGELOG.md`, put the heading `## [X.Y.Z] - <date>` under `## [Unreleased]`, so that the notes below it belong to the release. This section becomes the text of the GitHub release.
3. Commit both as `release: X.Y.Z` and get that onto `main`.
4. Tag that commit and push the tag:

   ```sh
   git tag -a vX.Y.Z -m vX.Y.Z
   git push origin vX.Y.Z
   ```

Pushing the tag publishes. From here `.github/workflows/release.yml` does the rest:

| Job | |
|---|---|
| `build` | Builds `stax`, `stax-server` and `stax-hooks` for macOS (Apple silicon, Intel) and Linux (x86_64, arm64; static, so they run on any distribution). Each archive is unpacked on its own runner, started, and asked for the dashboard |
| `publish` | Only if all four worked: makes the checksums, signs where the archives were built, creates the GitHub release and attaches everything |
| `tap` | Writes the Homebrew formula for this version. With the repository secret `TAP_PUSH_TOKEN` (a fine-grained token that may write to `homebrew-tap` and nothing else) it is pushed there. Without it the formula is in the summary of the run, to be committed by hand |

## After

```sh
curl -fsSL https://raw.githubusercontent.com/0bserver07/staxtrace/main/install.sh | sh
stax --version
brew update && brew upgrade staxtrace
gh attestation verify staxtrace-vX.Y.Z-aarch64-apple-darwin.tar.gz --repo 0bserver07/staxtrace
```

## If something goes wrong

- **A build fails:** nothing is published. Repair it on `main`, delete the tag (`git push origin :vX.Y.Z`) and tag again.
- **A build is missing from a published release:** run the workflow by hand with the existing tag. It builds that tag and adds the files.
- **A release is broken:** publish the next version. Don't replace the files of one that people have installed.

## Between releases

Finished work goes under `## [Unreleased]` in `CHANGELOG.md` and stays there until the next release.
