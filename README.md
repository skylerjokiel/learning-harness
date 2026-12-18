# Learning Harness

A small desktop chat app for learning how AI harnesses work. The core is
Rust, the shell is [Tauri 2](https://v2.tauri.app), and the UI is React.
It talks to Claude today and is built so other providers (Codex, local
models, ...) can be added without touching the rest of the app.

![An orchestrator thread that started two sub-threads; their results come back as one-line summaries](docs/screenshots/readme/chat-subthreads.png)

## A tool for learning how a harness works

The app shows its own workings, so you can watch what a harness does on
every turn instead of guessing.

| | |
|---|---|
| ![Inspector, Thread view: calls, tokens, cost, context window and timing](docs/screenshots/readme/inspector-thread.png) | ![Inspector, Request view: a plain-language account of one model call](docs/screenshots/readme/inspector-request.png) |
| **Thread view.** Every model call in the thread: tokens in and out, estimated cost, how full the context window got, and where the time went. | **Request view.** One call taken apart: what happened, timing, tokens by kind and what the request held. |
| ![Inspector: the exact HTTP request the core sent, API key hidden](docs/screenshots/readme/inspector-http.png) | ![Inspector, Between threads: the family log of what threads said to each other](docs/screenshots/readme/inspector-between-threads.png) |
| **The exact HTTP request**, rebuilt by the core byte for byte (API key hidden), next to the stop reason and raw response blocks. | **Between threads.** The shared log where an orchestrator and its sub-threads report to each other. |
| ![A tool call from an MCP server waiting for approval](docs/screenshots/readme/mcp-approval.png) | ![Typing / opens the skills menu](docs/screenshots/readme/skills-menu.png) |
| **Tool calls you approve.** MCP tools pause the turn until you allow, always allow or deny them. | **Skills.** Type `/` to run a saved set of instructions. |

The screenshots come from the browser mock (`npm run dev`), so the replies
are canned. `node scripts/readme-screenshots.cjs` regenerates them.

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
- An inspector (see below) for learning how the harness works: per thread,
  every model call, the tokens it used, how full the context window got and
  where the time went; per call, what was sent, what came back, the tools run
  and the exact HTTP request
- Self-inspection (see below): threads can read the run data of any thread
  (calls, tokens, cost, timing, reasoning, tool calls) to answer questions
  about it, and run one prompt on several models to compare the answers
- Skills (see below): type `/` to pick a saved set of instructions and run
  it; a built-in `/create-skill` writes new ones with you
- Goals (see below): `/goal <condition>` plans with sub-threads, hands each
  step to a sub-thread, and keeps going turn after turn until an evaluator
  model judges the condition met
- MCP servers (see below): add stdio or HTTP servers in Settings and models
  can call their tools, after you allow each call (or not, per server)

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

### Stay on the latest pushed commit

Fixes for this app are often pushed to a branch from somewhere else (a cloud
agent, another machine). Instead of `npm run tauri dev`, run:

```bash
npm run dev:live                          # follow the branch you're on
npm run dev:live -- --branch claude/foo   # switch to a branch and follow it
```

It runs `tauri dev` and checks `origin` every 10 seconds (`--interval N`).
When the branch has new commits it fast-forwards your checkout, and the app
updates by itself:

| What changed | What happens |
|---|---|
| `src/` (UI) | Vite hot-reloads it in the open window, no restart |
| `src-tauri/`, `crates/` (Rust) | `tauri dev` rebuilds and relaunches the app |
| `package.json`, `package-lock.json` | `npm install`, then the dev command restarts |
| root `Cargo.toml`, `Cargo.lock` | the dev command restarts |

It never throws work away. If you have uncommitted changes to tracked files,
or the branch was force-pushed or has local commits, it prints what's wrong
(and shows a macOS notification) and leaves the checkout alone until you sort
it out. `--cmd "npm run dev"` follows the branch with the browser-only UI
instead of the desktop app.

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
  src/log.rs             the shared log, one JSONL file per family
  tests/harness_e2e.rs   end-to-end tests against a fake local API
  tests/thread_messaging.rs  sub-threads, family boundaries, the wake-up cap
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

### Skills

A skill is a folder with a `SKILL.md`: front matter with a `name` and a
`description`, then Markdown instructions, plus any reference files. It is
the same layout Claude Code uses, so skills can be copied across. User skills
live in the app's data folder under `skills/`; built-in ones are compiled in
from `crates/harness-core/skills/` (`create-skill` and `goal`), and a user
skill with the same name replaces a built-in.

- **Run one**: start a message with `/name` (or `\name`). Typing the slash
  opens a menu of skills with their descriptions; arrows choose, Tab or Enter
  picks. A known command is highlighted; an unknown one is underlined and is
  refused on send without touching the thread.
- **What the model sees**: the thread keeps the message as typed and records
  the skill's instructions on it; the request puts those instructions in
  front of the user's text. Old messages replay the instructions as they were
  when they ran.
- **Models use skills too**: every request has a `load_skill` tool, so a
  model can load a skill when a request fits, and a `save_skill` tool, which
  `/create-skill` uses to save what it writes. The list of skills goes with a
  user message whenever it changes, not in the tool descriptions: Claude's
  earlier reasoning is bound to everything before it (system prompt, tools,
  messages), so the harness keeps threads append-only. If a thread still holds
  such a change (say, tools added by an upgrade), the API refuses it; the
  harness then asks the API to drop the stale reasoning for that thread
  (`thinking.block_binding.prefix_mismatch_behavior: "drop_block"`) and
  retries once.
- **Manage them** in Settings: list, edit, customize a built-in, delete.

### Goals

`/goal <condition>` sets a finish line for a primary thread and keeps the
thread working until it is reached. It takes what Claude Code's
[`/goal`](https://code.claude.com/docs/en/goal) and Codex's
[goals](https://developers.openai.com/cookbook/examples/codex/using_goals_in_codex)
have in common, and adds planning with sub-threads:

- **Plan, then execute**: the built-in `goal` skill has the model pin the
  condition down, start a *Survey* and a *Planner* sub-thread, merge their
  reports into 3 to 8 checkable steps (saved with the `update_goal_plan`
  tool and shown above the chat), then hand each step to an executor
  sub-thread, independent steps in parallel, and check each report.
- **A separate judge**: after every turn, an evaluator model (Haiku by
  default) reads the conversation and answers *met*, *not met* or
  *impossible* with a reason. It has no tools, so only evidence in the
  conversation counts. "Not met" adds a goal-check message with the reason
  and starts the next turn. The check waits while sub-threads still work.
- **Limits**: a turn budget (20 by default; when it runs out the model
  summarises what's done and left), a stuck guard (two goal turns in a row
  with no tool calls pause the goal), and a failed or stopped turn pauses
  it. Goal turns get their own wake-up allowance (16 per turn) since each
  sub-thread step takes two.
- **Control it** with `/goal` (status), `/goal pause`, `/goal resume`,
  `/goal clear`, or the panel's buttons. Settings → Threads → Goals holds the
  budget, wake-ups and evaluator model.

![A goal in progress: the condition, a four-step plan with sub-threads, and the evaluator's latest check](docs/screenshots/goal/goal-working.png)

![Settings: sections on the left (models, threads, skills, integrations, API keys), the chosen one on the right](docs/screenshots/readme/settings.png)

### Tools and MCP servers

Models get tools from two places: the harness's built-in tools
(`crates/harness-core/src/tools.rs`: thread coordination and skills) and
**MCP servers** the user adds in Settings (`crates/harness-core/src/mcp/`).

- **The tool set is fixed per thread.** At a thread's first request the
  harness builds its list (built-in tools as the settings are then, plus the
  tools of every enabled MCP server that answers) and stores it in the
  thread (`Thread.tool_set`). Every later request sends that same list, even if
  servers or settings change, because Claude's reasoning is bound to the tools
  it saw and prompt caching needs an unchanged prefix. New settings apply to
  new threads; the **Tools** button in a thread shows its list.
- **Naming.** An MCP tool reaches the model as `mcp__<server>__<tool>`, its
  description prefixed with the server's name.
- **Transports.** *stdio*: the harness starts the program and speaks
  newline-delimited JSON-RPC on its stdin/stdout (stderr is kept for error
  messages; common install folders such as `/opt/homebrew/bin` are added to
  `PATH`, since apps opened from the Finder get a bare one). *Streamable
  HTTP*: one POST per message; the answer is JSON or an SSE stream.
- **Protocol versions.** MCP 2026-07-28 dropped the `initialize` handshake and
  sessions: every request carries its version and client info in `_meta`, and
  servers answer `server/discover`. Most servers still speak the older,
  handshake-based revisions, so the client is dual-era, as the spec suggests:
  it probes with `server/discover` and falls back to `initialize` (and, over
  HTTP, the `Mcp-Session-Id` session) when that fails.
- **Approval.** Each server has a setting: ask before every tool (default),
  ask unless the server marks the tool read-only, or never ask. When a call
  needs approval the turn pauses and the thread shows a card: *Allow once*,
  *Always allow* (saved for that tool) or *Deny* (the model is told the user
  declined). Stopping the turn denies it.

  ![A finished MCP tool call and the reply that used it](docs/screenshots/readme/mcp-tool-call.png)
- **Not supported yet:** sign-in (OAuth) for remote servers (a token can go
  in a header), resources and prompts, and servers asking the client for
  input (elicitation, sampling).
- **Try it:** `cargo run -p harness-core --example mcp-probe -- npx -y
  @modelcontextprotocol/server-everything` connects to a server and lists its
  tools. `target/debug/mock-mcp-server` (built with the crate) is a small
  notes server for tests and demos; `--legacy`, `--modern-only`, `--http
  ADDR` and `--sse` pick how it behaves.
#### Built-in integrations

Settings > Integrations offers a catalog of official MCP servers
(`crates/harness-core/src/mcp/catalog.rs`) that need no account:

| Integration | Runs | Default |
| --- | --- | --- |
| Time | `uvx mcp-server-time` | on, never asks |
| Web fetch | `uvx mcp-server-fetch` | on, asks before each fetch |
| Memory | `npx -y @modelcontextprotocol/server-memory` (file in the app's data folder) | on, asks unless read-only |
| Files | `server-filesystem` on a folder you pick | one click |
| Git | `uvx mcp-server-git` on a repository you pick | one click |
| Sequential thinking | `server-sequential-thinking` | one click |
| GitHub | GitHub's hosted server, with a personal access token | one click |

On first launch the app adds Time, Web fetch and Memory (turned on only if
`uvx`/`npx` are installed) and records that it did, so removing one sticks.
Integrations need Node.js (`npx`) or uv (`uvx`); the picker shows an install
hint when one is missing. Each added integration is an ordinary MCP server
entry that you can edit.

### Inspector

Click **Inspect** in a thread's header, or **Inspect** next to any reply.

![Inspector: where the time went, each turn with its calls, and the tools used](docs/screenshots/readme/inspector-thread-timeline.png)

- **Thread** sums up every model call: calls and turns, tool calls, tokens in
  and out (with how much came from the prompt cache), model time, an estimated
  cost at list prices, how full the context window got, a chart of what each
  call read and wrote, a timeline of where the time went (waiting for the
  first token, streaming, running tools), every turn with its calls, and the
  tools used.
- **Request** takes one call apart, starting with a plain-language account of
  what happened: timing (time to first token, first visible text, total),
  tokens by kind, what the request held (messages, tool results, earlier
  reasoning replayed, system prompt, tools offered, reasoning settings, body
  size), the stop reason and what it means, the reasoning summary, the raw
  response blocks, the tools the harness ran and how long each took, and the
  full HTTP request, rebuilt by the core exactly as it was sent (the API key
  hidden).

A *turn* starts when a message wakes a thread and loops (model call, run
tools, model call...) until a reply asks for no tools; each loop is a
*round*. The data comes from a `trace` the core saves on every assistant
message (`crates/harness-core/src/trace.rs`). Replies saved before the
inspector existed show their tokens and content but no timings.

### Self-inspection and model comparison

The models can read the same run data, so you can ask a thread things like
"summarize what my other threads did and what it cost", "why did you call
that tool?" or "compare Haiku and Sonnet on this prompt". The tools live in
`crates/harness-core/src/inspect.rs` (Settings → Threads turns them off):

| Tool | Who | What it returns |
|---|---|---|
| `inspect_threads` | all threads | Every thread (sub-threads too) with its turns, calls, tokens, estimated cost, model and tool time |
| `inspect_thread` | all threads | One thread's totals and its calls one by one; optionally its last messages |
| `inspect_call` | all threads | One call in full: what started the turn, system prompt, tools offered, request shape, reasoning, reply, each tool call with input and result |
| `compare_models` | primaries | Runs one prompt in a new sub-thread per model (2 to 4, the same model twice is fine), waits for all, and returns the replies with tokens, cost and time |

The chat shows a comparison as answers side by side, each with a link to its
sub-thread. Comparison runs report back only as the tool's result, so they
don't wake the primary again, and they can only use allowed models.

![compare_models: three models' answers side by side](docs/screenshots/self-inspect/compare.png)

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

The data folder is named after the app identifier, `dev.learningharness.app`
(on macOS `~/Library/Application Support/dev.learningharness.app`). The app
used to be called Simple AI Harness with identifier `dev.simpleharness.app`;
on start it moves anything left in that old folder into the new one, never
overwriting what is already there (`src-tauri/src/migrate.rs`).

## Adding a provider

1. Add `crates/harness-core/src/provider/<name>.rs` implementing `Provider`:
   `info()` (id, models), `check_configured()`, and `stream()`, which turns a
   `ChatRequest` into a stream of `StreamEvent`s ending in `Completed`.
2. Register it in `ProviderRegistry::with_defaults()`.

The UI lists providers and models from the core, so it needs no change.

## License

MIT. See [LICENSE](LICENSE).
