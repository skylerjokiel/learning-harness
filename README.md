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
- Threads working together (see below): a status board of the other primary
  threads, sub-threads a primary can start, a shared log per family, and a
  cap on automatic wake-ups so threads can't run away talking to each other
- A decision model (see below): Auto threads let a small, fast model pick
  the model and effort for each turn, and agents can hand it judgment calls
  with the `decide` tool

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
  src/tools.rs           the thread tools (status board, sub-threads, log)
  src/decision.rs        the decision model: Auto routing and the decide tool
  src/decisions_api.rs   client for dedicated decision models (Jev on OpenRouter)
  src/log.rs             the shared log, one JSONL file per family
  tests/harness_e2e.rs   end-to-end tests against a fake local API
  tests/thread_messaging.rs  sub-threads, family boundaries, the wake-up cap
  tests/decision_model.rs    routing, the allowlist, fallbacks, decide tool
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

### Threads working together

Threads come in two kinds. A **primary** thread is one you start. A
**sub-thread** is one a primary starts for a piece of its work; it shows
indented under its primary. A primary and its sub-threads are a **family**.

| Tool | Who has it | What it does |
|---|---|---|
| `list_threads` | primaries | Status board: every other primary's title, status and last reply, plus its own sub-threads |
| `read_thread` | primaries | Read the recent messages of another primary or of its own sub-thread |
| `send_to_primary` | primaries | Send a message to another primary |
| `spawn_subthread` | primaries | Start a sub-thread with a task; its reply comes back to the primary |
| `ask_primary` | sub-threads | Ask its own primary (for example, to contact another primary) |
| `post_to_log`, `read_log` | both | Write to and read the family's shared log |
| `set_status` | both | Set the one-line status the board shows |

Sub-threads can't start sub-threads, and they can't see or reach anything
outside their family; to talk to another primary they ask their own.

A thread that is busy gets its messages when its turn ends. Every time one
thread starts a turn in another (a sub-thread's task, a report back, a
message between primaries) it uses one **wake-up**. Each message you send
starts a fresh budget of `max_wakeups_per_chain` (5 by default, set in
Settings). When it runs out, messages are still delivered but nothing else
starts, and the sender is told so. Set it to 0 to stop all automatic turns,
or turn the thread tools off entirely.

### The decision model

A small, fast model (Haiku 5.5 at low effort by default) makes quick calls so
the expensive models only run when they are worth it. It lives in
`crates/harness-core/src/decision.rs` and works in two ways.

**Auto threads.** Pick *Auto* in a thread's model picker (new threads start
in Auto; change that in Settings). Before each turn the harness sends the
decision model the last few messages and asks, through structured output,
which tier the reply needs:

| Tier | Default model | Effort | For |
|---|---|---|---|
| Fast | Haiku 5.5 | low | greetings, quick answers, routine tool use |
| Balanced | Sonnet 5.5 | medium | everyday work |
| Smart | Opus 5.5 | high | hard reasoning, design, debugging, high stakes |

The whole turn, tool rounds included, runs on that model and effort. The
reply shows a chip with the tier, model, effort and the decision model's
reason. The allowed-models list always wins: a tier whose model isn't
allowed runs on the nearest allowed tier's model (with the tier's effort),
and the chip says so. If the decision model fails, the balanced tier runs.

**The `decide` tool.** Every agent gets a `decide` tool: a question, optional
options, context, and a depth. `quick` asks the decision model; `careful`
asks the Smart tier's model for a second opinion. It returns
`{choice, confidence, reason, model}`; with options, the choice is
constrained to one of them by the schema.

**Dedicated decision models.** Instead of a chat model asked for JSON,
decisions can come from a model built for them, through a Decisions API
(`src/decisions_api.rs`). The default is TypeSafe's Jev on OpenRouter
(`typesafe/jev-1.14`; key from Settings or `OPENROUTER_API_KEY`). It takes the
conversation as `state` and a `choice` question with the tiers (or the
decide tool's options) as `criteria`, and answers with the pick, a
probability per option and a confidence, which the chip shows. It routes
Auto threads and answers quick `decide` calls that have options; open
questions and `careful` ones still go to chat models. If it fails, the chat
decision model answers instead.

Tiers, the backend, the decision model, and both switches are in Settings >
Decision model.

### Claude request settings

- Models: Opus 5.5, Sonnet 5.5, Haiku 5.5 and Fable 5.2 are all listed.
  While testing, Settings > Allowed models restricts calls to **Haiku 5.5
  only** (the default). Other models stay visible but greyed out, and the core
  refuses to call them. Untick the restriction to use every model.
- `thinking: {type: "adaptive", display: "summarized"}`, so reasoning streams
  as readable text instead of a silent pause.
- `max_tokens: 64000`, streamed.
- `output_config.effort` when a turn is routed (the tier's effort), and
  `output_config.format` (JSON schema) for decision-model calls. Unrouted
  turns leave effort at the model's default.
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
