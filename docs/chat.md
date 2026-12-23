# Chat

Ask about your own sessions in plain words, on the right side of the dashboard: "what did I spend this month?", "which sessions touched the login page?", "is this file risky to edit?". The model looks the answer up in your store with the tools listed in [`meta-agent.md`](meta-agent.md).

The model runs on your computer, with [Ollama](https://ollama.com). staxtrace brings none.

## Set it up

1. Install Ollama and start it.
2. Get a model that can call tools. [Ollama lists them](https://ollama.com/search?c=tools); pick one that fits your computer's memory:
   ```sh
   ollama pull qwen3
   ```
3. Open the chat with the icon at the right edge of the dashboard. On a narrow window the icon is in the header.

The menu at the top of the chat shows the models Ollama has. A model that can't call tools is refused with a message that says so: it could only make answers up.

If the chat finds no model, check that Ollama answers:

```sh
curl http://localhost:11434/api/tags
```

## Use it

- "This project" and "here" mean the project you have open.
- Each lookup is shown above the answer. Open one to see what the model asked and what it got.
- Stop ends the model's work, and so does closing the page.
- Conversations are kept in your browser, not in the store. You can switch between them at the top of the chat.

A small model picks the wrong tool more often. If an answer looks off, look at its lookups, or try a larger model.

## Ollama on another computer

Set its address before you start the dashboard, and the key if it wants one:

```sh
STAXTRACE_OLLAMA_URL=http://192.0.2.10:11434 stax start
```

| Variable | |
|---|---|
| `STAXTRACE_OLLAMA_URL` or `OLLAMA_URL` | The address. Only `http://` works |
| `STAXTRACE_OLLAMA_API_KEY` or `OLLAMA_API_KEY` | Sent as `Authorization: Bearer …` |

`stax memory ask` uses the same address. If `stax start` runs as a service, the variable has to be set for the service.

## What leaves your computer

Nothing, as long as Ollama runs on it. With another address, your questions and everything the lookups return go there, unencrypted, so use only a network you trust.

The chat can only read the store, never change it.
