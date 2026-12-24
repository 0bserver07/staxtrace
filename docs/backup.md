# Backups

Coding agents rewrite and delete their own session files. Claude Code, for one, removes sessions after 30 days unless told otherwise. What staxtrace has read stays in its store, but the original logs are gone. `stax backup` keeps a copy of them, with the store.

```sh
stax backup create                  # copy now
stax backup list                    # what there is
stax backup verify                  # is the newest one complete?
stax backup restore NAME --dry-run  # what would come back
stax backup auto --enable           # every day at 03:00
```

Nothing is uploaded, unless you name another machine with `--to`.

## What is in a backup

Each backup is a folder `~/.staxtrace/backups/YYYYMMDD-HHMMSS`, with your label at the end if you gave one:

| In the folder | From |
|---|---|
| everything at the top | `~/.claude`, if you use Claude Code |
| `sources/<agent>/<n>-<folder>/` | the session folders of every other agent you have |
| `sources/manifest.json` | where each of those folders belongs |
| `staxtrace-state/` | `store.db`, `search_index.db`, `qa_pairs.db` and `tags.json` |

Parts of `~/.claude` that can be made again are left out: `debug/`, `plugins/`, `cache/`, `statsig/`, `telemetry/`, `paste-cache/`, `ccnotify/`, `session-env/`, `downloads/` and Claude Code's own `backups/`.

Session files that did not change since the last backup are hard links to it, so they take no space again. The four staxtrace files are full copies each time, and the store can be large. `rsync` does the copying. Without it, every backup is a full copy.

Backups are not encrypted. They hold everything the sessions hold.

## Options of `create`

| Option | Default | |
|---|---|---|
| `--label TEXT` | none | Added to the name. Letters, digits, `_` and `-` |
| `--keep N` | 10 | The oldest backups beyond this many are deleted |
| `--to ssh://[user@]host[:port]/path` | none | Also copies the backup to another machine |

## Getting something back

```sh
stax backup list
stax backup restore 20260514-150000 --dry-run
stax backup restore 20260514-150000
```

`restore` puts back `~/.claude`, and asks first. It overwrites files that are in both places and leaves the others alone, so sessions you had since then stay.

The rest is copied by hand, because an agent may be running:

- **Another agent's sessions**: `sources/manifest.json` says which folder goes where.
- **The store**: stop staxtrace, copy the files from `staxtrace-state/` to `~/.staxtrace/`, and start it again. To only look at it, copy `staxtrace-state/` to `~/restored`, say, and run `stax start --data-dir ~/restored --port 8099`; a running dashboard adds new sessions to the store it shows, so don't point it at the backup itself.

`stax backup verify` checks that the four staxtrace files are there. It says "not in use" for one you never had, and ends with exit code 1 when something is missing. `--name NAME` checks an older backup.

## Every day

`stax backup auto --enable` sets up a daily backup at 03:00 that keeps the last 10. On a Mac it is a launchd job (`com.staxtrace.backup`) and logs to `~/.staxtrace/backup.log`. On Linux it prints a line for your crontab and changes nothing itself. `--disable` undoes it.
