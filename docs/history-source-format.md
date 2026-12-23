# Importing sessions staxtrace can't read

Some tools leave no session log on your machine, or one that staxtrace doesn't know. If you can write a command that prints their history, staxtrace can import it:

```sh
stax import --history-source PATH
```

You supply a small manifest that names your command. The command prints one JSON object per line, in the format below. staxtrace checks everything and stores it as sessions of the provider `custom`.

> The command is your own code and runs as you. staxtrace starts it without a shell, with a nearly empty environment, and with limits on time and output. That prevents accidents. It doesn't protect you from a hostile command, so only name one you trust.

## A complete example

`my-export.sh`, executable:

```sh
#!/bin/sh
cat <<'END'
{"type":"session","session_id":"s-1","project":"demo"}
{"type":"message","session_id":"s-1","seq":0,"role":"user","content":"Add a retry","timestamp":"2026-06-01T10:00:00+00:00"}
{"type":"message","session_id":"s-1","seq":1,"role":"assistant","content":"Done.","model":"m-1","output_tokens":3,"timestamp":"2026-06-01T10:00:01+00:00"}
{"type":"file_touch","session_id":"s-1","seq":2,"path":"/work/demo/app.py","operation":"edit"}
{"type":"cursor","cursor":"2026-06-01T10:00:01+00:00"}
END
```

`staxtrace-history-plugin.json` next to it:

```json
{
  "schema": "staxtrace-history-jsonl-v1",
  "source_id": "demo",
  "command": ["./my-export.sh"]
}
```

```sh
stax import --history-source ./staxtrace-history-plugin.json
```

## The manifest

| Field | | Meaning |
|---|---|---|
| `source_id` | required | Name of the source: letters, digits, `.`, `_` and `-`. Its projects are named after it |
| `command` | required | The command as a list of arguments. No shell sees it, so nothing is split or expanded. It starts in the manifest's folder |
| `schema` | | If given, `staxtrace-history-jsonl-v1` |
| `cursor` | | What the command is given on its very first run, see [below](#importing-only-what-is-new) |
| `timeout_seconds` | | 120 if not given, 3600 at most |
| `max_output_bytes` | | 64 MiB if not given, 512 MiB at most. More output than that fails the import |
| `env_passthrough` | | Names of variables the command may see, such as a token it needs |

`--history-source` takes the manifest, the folder it is in, or a name. A name is looked up in `~/.staxtrace/history-plugins/<name>/` and nowhere else, so a repository you happen to be in can't offer its own command under a name you use. For a manifest inside a repository give the path: `./tools/export`.

## What the command prints

UTF-8, one JSON object per line, blank lines ignored.

### `session`

```json
{"type": "session", "session_id": "s-42", "project": "billing-service", "cwd": "/work/billing-service", "title": "retry storm", "first_timestamp": "2026-06-01T10:00:00+00:00", "last_timestamp": "2026-06-01T10:05:00+00:00"}
```

Only `session_id` is required. With a `project` the session goes into the project `<source_id>--<project>`, without one into `<source_id>`. The whole line may be left out: a message can name a session that was never announced.

### `message`

```json
{"type": "message", "session_id": "s-42", "seq": 1, "timestamp": "2026-06-01T10:01:00+00:00", "role": "assistant", "content": "I'll add exponential backoff.", "model": "amp-large", "input_tokens": 1200, "output_tokens": 340, "cache_read_tokens": 100, "cache_creation_tokens": 0, "tools": ["Edit"]}
```

- `session_id`, `seq` and `role` are required. `role` is `user`, `assistant`, `system` or `tool`.
- `seq` is a whole number from 0 up, used once per session across messages and file touches, in the order things happened. It identifies the line: importing it again changes nothing.
- `timestamp` is ISO 8601. Give it if you can: without it the message appears in no period.
- `tools` lists the names of the tools used in this message.

### `file_touch`

```json
{"type": "file_touch", "session_id": "s-42", "seq": 2, "path": "/work/billing-service/service.py", "operation": "edit", "timestamp": "2026-06-01T10:02:00+00:00"}
```

`session_id`, `seq` and `path` are required. `operation` is `edit` unless you say `read`, `write`, `create` or `delete`. `stax memory file <path>` then finds the session.

### `cursor`

```json
{"type": "cursor", "cursor": "opaque-token-abc123"}
```

Optional, usually last. If there are several, the last one counts.

## Importing only what is new

The cursor saves the command from printing everything each time. staxtrace stores it and gives it back without looking at it.

1. Your command finds the last cursor in `STAXTRACE_HISTORY_CURSOR`: the stored one, or the manifest's on the first run.
2. It prints what came after that, and a `cursor` line with its new position.
3. Once everything is stored, the new cursor is too, in `~/.staxtrace/history_sources/<source_id>.cursor.json`.

Printing something twice does no harm, so a command may also ignore the cursor and print everything.

## What the command sees

`PATH`, `HOME`, `LANG`, `LC_ALL`, `LC_CTYPE`, `TZ`, `STAXTRACE_HISTORY_CURSOR`, and the variables you list in `env_passthrough`. Nothing else.

## When something is wrong

The whole output is checked before anything is stored. If one line is malformed, or the command fails, takes too long or prints too much, nothing is imported and the cursor stays where it was, so the next run tries the same again.

## Limits

Imported sessions can be searched and read like any other, but they have no cost: `stax report` and the cost pages leave them out.
