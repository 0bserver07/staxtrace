# Security Policy

## Reporting a Vulnerability

If you discover a security vulnerability in staxtrace, please report it
privately — **do not** open a public GitHub issue.

- Use GitHub's [private vulnerability reporting](https://github.com/0bserver07/staxtrace/security/advisories/new)
  (Security tab → "Report a vulnerability"), or
- email the maintainer at the address on their GitHub profile.

Include a description of the issue and the steps to reproduce it. Please allow
reasonable time for a fix before any public disclosure.

## Scope and model

staxtrace runs entirely on your machine. It ingests the session transcripts your
AI coding tools write on disk into a local SQLite store under `~/.staxtrace/`,
serves a local dashboard + JSON API, and can optionally sync between your own
machines. Treat the store as sensitive: it holds your conversation transcripts
and tool output in plain, unencrypted SQLite.

Things worth knowing:

- **The store and its backups are unencrypted.** `~/.staxtrace/store.db` and the
  copies `stax backup create` writes under `~/.staxtrace/backups/` are plain
  SQLite. `config.json` (which holds any configured remotes) sits beside them.
  Protect these like any other local file; on a shared machine, keep your home
  directory unreadable by other accounts.

- **The server binds to localhost by default** (`127.0.0.1`). `stax start`
  defaults to port 8081; a standalone `stax-server` to 8096. `--host`,
  `$STAX_HOST` or a `host` in `config.json` changes the bind address (the bare
  `HOST` variable that other tools export is ignored). The API has **no
  authentication**: anything that can reach it is treated as authorized. So a
  bind beyond loopback is refused unless `$STAX_ALLOWED_HOSTS` names the hosts
  clients will use — the explicit opt-in to expose it to your LAN/tailnet — and
  then every request needs the access token kept in `access-token` in the data
  directory (mode 0600): open `http://<host>:<port>/?token=<token>` once, or send
  `Authorization: Bearer <token>`. On loopback there is no token.

- **Anti-rebinding / anti-CSRF guard.** The server refuses requests whose `Host`
  header is not loopback, and refuses state-changing requests from another
  site's page (`Sec-Fetch-Site: cross-site`/`same-site`, or, from a browser that
  does not send that, an `Origin` other than the host asked for). This blocks a
  malicious web page from reading your store via DNS rebinding or driving the
  write routes. If you
  deliberately bind to a non-loopback address, list the host(s) you reach it by
  in `$STAX_ALLOWED_HOSTS` (comma-separated `host` or `host:port`). This guard is
  not a substitute for real authentication; do not expose the dashboard to an
  untrusted network.

- **Webhook secrets.** The optional PR/CI webhook receiver verifies an
  HMAC-SHA256 signature (GitHub/GitLab) against a secret read from an environment
  variable, with a constant-time comparison; it returns 503 when the secret is
  unset. Keep that secret out of source control.

## Outbound network

staxtrace sends **no automatic telemetry**. It makes no outbound request unless
you run a verb that needs one. The calls that exist, and what they send:

- **Semantic recall and the dashboard's chat** (`stax memory embed`, `stax memory
  ask`, the chat sidebar): send text to the Ollama address you configure
  (`$STAXTRACE_OLLAMA_URL` / `$OLLAMA_URL`; without one, the Ollama on this
  machine), with the configured API key as `Authorization: Bearer …`. The first
  two send your stored message text. The chat sends the conversation and whatever
  its read-only lookups find in the store. **Nothing else uploads transcript
  content.** They speak **plain HTTP only** (an `https://` address is refused), so
  do not point them at a remote endpoint over an untrusted network. A local
  Ollama (`http://localhost:11434`) keeps the data on your machine.

- **GitHub ingest** (`stax ingest github --repo …`): calls `api.github.com` with
  the repo slug and your token (`--token` / `$STAXTRACE_GITHUB_TOKEN` /
  `$GITHUB_TOKEN`) to pull PR/CI metadata.

- **Session grading** calls `http://localhost:11434` only (your local Ollama).
  So does the server's `/ollama-api/` route, except for the list of models, which
  comes from the address above.

- **Sync / remotes** (`stax sync`, `--at`, `stax observe`, `stax msg`): connect
  by SSH to the hosts you register. Sync shards are age-encrypted before they
  leave; `backup create --to` copies over SSH **unencrypted**.

There is **no pricing or FX network call** in the current build (pricing is
resolved from a compiled-in snapshot; both have offline behavior).

## Verifying a release

Release archives are built in a job that holds no write token, then signed
with GitHub build provenance by a separate job that runs no repository code.
To check that an archive was built by this repository's release workflow:

```bash
gh attestation verify staxtrace-<tag>-<target>.tar.gz --repo 0bserver07/staxtrace
```

The `.sha256` file next to each archive is made by that same publish job.
Releases before this change (v1.0.0 and earlier) carry no attestation.

## Supported Versions

Only the latest release receives security updates.
