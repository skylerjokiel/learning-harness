# Simple AI Harness

A small desktop chat app for learning how AI harnesses work. The core is
Rust, the shell is [Tauri 2](https://v2.tauri.app), and the UI is React.
It talks to Claude today and is built so other providers (Codex, local
models, ...) can be added without touching the rest of the app.

## Features

- Chat with Claude, with replies streamed token by token
- Threads: create, switch, rename, delete; titles come from the first message
- Per-thread model picker and system prompt
- Allowed-models list (Haiku only by default) so testing stays cheap
- Claude's reasoning summary shown in a collapsible "Thought process"
- Stop a reply mid-stream; failed or stopped replies are kept on screen but
  not sent back to the model
- Threads saved as readable JSON files you can inspect

## Run it

Prerequisites: Rust (stable), Node 20+, and
[Tauri's system dependencies](https://v2.tauri.app/start/prerequisites/)
for your OS (on Ubuntu: `libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev`).

```bash
npm install
export ANTHROPIC_API_KEY=sk-ant-...   # or paste a key in the app's Settings
npm run tauri dev
```

`npm run tauri build` produces an installable bundle.

`npm run dev` alone opens the UI in a plain browser against an in-memory
mock of the Rust core (no model is called). It's handy for UI work.

Tests: `cargo test --workspace`.

## How it's built

```
crates/harness-core/   the harness, no GUI code
  src/thread.rs          Thread / Message / Part data model
  src/provider/mod.rs    Provider trait + ProviderRegistry
  src/provider/anthropic.rs  Claude via the Messages API (raw HTTP + SSE)
  src/provider/sse.rs    incremental Server-Sent Events parser
  src/harness.rs         the turn loop: history -> request -> stream -> save
  src/store.rs           one JSON file per thread
  src/settings.rs        API keys, default model, default system prompt
  tests/harness_e2e.rs   end-to-end tests against a fake local API
src-tauri/             Tauri app: commands that call harness-core, and a
                       `chat-event` event that streams replies to the window
src/                   React UI (sidebar, chat view, composer, settings)
```

A turn works like this:

1. The UI calls `send_message`. The harness appends the user message to the
   thread, saves it, and starts the reply in the background.
2. It builds a provider-neutral `ChatRequest` from the thread's history and
   hands it to the thread's provider.
3. The provider streams `StreamEvent`s (text deltas, thinking deltas,
   notices) and finishes with a `Completion`.
4. The harness forwards each event to the UI as a `ChatEvent`, then appends
   the finished assistant message to the thread and saves it.

Messages store provider-neutral `parts` for display plus the provider's
`raw` content. Claude's own replies are replayed from `raw`, so thinking
blocks and their signatures go back unchanged, as the API requires. A reply
from a different provider is replayed as plain text.

### Claude request settings

- Models: Opus 5.5, Sonnet 5.5, Haiku 5.5 and Fable 5.2 are all listed.
  While testing, Settings > Allowed models restricts calls to **Haiku 5.5
  only** (the default). Other models stay visible but greyed out, and the core
  refuses to call them. Untick the restriction to use every model.
- `thinking: {type: "adaptive", display: "summarized"}`, so reasoning streams
  as readable text instead of a silent pause.
- `max_tokens: 64000`, streamed.
- Server-side fallbacks (`fallbacks: "default"`, beta
  `server-side-fallback-2026-07-01`) on models that support them: if a
  safety classifier declines a request, the API continues it on a fallback
  model and the UI shows a notice. A refusal with no fallback is shown as a
  failed reply.
- API key from Settings, else `ANTHROPIC_API_KEY`. Base URL from Settings,
  else `ANTHROPIC_BASE_URL`, else `https://api.anthropic.com`.

Keys entered in Settings are stored in plain text in the app's data folder
(`settings.json`). Using the environment variable avoids that.

## Adding a provider

1. Add `crates/harness-core/src/provider/<name>.rs` implementing `Provider`:
   `info()` (id, models), `check_configured()`, and `stream()`, which turns a
   `ChatRequest` into a stream of `StreamEvent`s ending in `Completed`.
2. Register it in `ProviderRegistry::with_defaults()`.

The UI lists providers and models from the core, so it needs no change.
