// In-memory stand-in for the Rust core, used only when the UI runs in a plain
// browser. It fakes streamed replies so the chat flow can be exercised,
// including threads working together. In a primary thread, mention
// "sub-thread" and the mock "model" starts two sub-threads that post to the
// family log and report back; mention another primary's title and it sends
// that thread a message.

import createSkillMd from "../crates/harness-core/skills/create-skill/SKILL.md?raw";
import goalMd from "../crates/harness-core/skills/goal/SKILL.md?raw";
import {
  isAllowed,
  parseCommand,
  type ApprovalDecision,
  type ApprovalRequest,
  type Integration,
  type McpServerConfig,
  type McpServerStatus,
  type McpToolInfo,
  type ToolSet,
  type Skill,
  type ChatEvent,
  type Message,
  type ModelInfo,
  type RequestTrace,
  type ToolRun,
  type InboundKind,
  type LogEntry,
  type LogKind,
  type Part,
  type SearchHit,
  type ProviderStatus,
  type Settings,
  type Thread,
  type Goal,
  type GoalNote,
  type PlanStep,
} from "./types";

/** Same figures as MODELS in crates/harness-core/src/provider/anthropic.rs. */
function model(id: string, display_name: string, input: number, output: number, cache_read: number): ModelInfo {
  return {
    id,
    display_name,
    context_window: 1_000_000,
    max_output_tokens: 128_000,
    pricing: { input, output, cache_write: input * 1.25, cache_read },
  };
}

const providers: ProviderStatus[] = [
  {
    id: "anthropic",
    display_name: "Claude (Anthropic)",
    default_model: "claude-opus-5-5",
    models: [
      model("claude-opus-5-5", "Claude Opus 5.5", 4, 20, 0.2),
      model("claude-sonnet-5-5", "Claude Sonnet 5.5", 2, 10, 0.1),
      model("claude-haiku-5-5", "Claude Haiku 5.5", 0.1, 0.5, 0.01),
      model("claude-fable-5-2", "Claude Fable 5.2", 8, 40, 0.2),
    ],
    api_key_env: "ANTHROPIC_API_KEY",
    problem: null,
  },
];

let settings: Settings = {
  default_provider: "anthropic",
  default_model: "claude-haiku-5-5",
  providers: {},
  allowed_models: ["claude-haiku-5-5"],
  thread_tools: true,
  inspect_tools: true,
  max_wakeups_per_chain: 5,
  integrations_seeded: true,
  goal: { max_turns: 20, evaluator_model: "claude-haiku-5-5", max_wakeups_per_turn: 16 },
  mcp_servers: [
    { name: "time", enabled: true, transport: "stdio", command: "uvx", args: ["mcp-server-time"], approval: "allow_all" },
    { name: "fetch", enabled: true, transport: "stdio", command: "uvx", args: ["mcp-server-fetch"], approval: "ask" },
    {
      name: "memory",
      enabled: true,
      transport: "stdio",
      command: "npx",
      args: ["-y", "@modelcontextprotocol/server-memory"],
      env: { MEMORY_FILE_PATH: "~/Library/Application Support/dev.learningharness.app/memory.jsonl" },
      approval: "allow_read_only",
    },
    {
      name: "notes",
      enabled: true,
      transport: "stdio",
      command: "npx",
      args: ["-y", "@example/notes-mcp"],
      approval: "allow_read_only",
    },
    {
      name: "weather",
      enabled: true,
      transport: "http",
      url: "https://weather.example.com/mcp",
      headers: { Authorization: "Bearer demo" },
      approval: "ask",
    },
  ],
};

// ----- MCP servers (mock) ------------------------------------------------------

const mcpTools: Record<string, McpToolInfo[]> = {
  time: [
    { name: "get_current_time", description: "Get current time in a specific timezone", read_only: true },
    { name: "convert_time", description: "Convert time between timezones", read_only: true },
  ],
  fetch: [{ name: "fetch", description: "Fetches a URL from the internet and optionally extracts its contents as markdown.", read_only: true }],
  memory: [
    { name: "create_entities", description: "Create multiple new entities in the knowledge graph.", read_only: false },
    { name: "add_observations", description: "Add new observations to existing entities.", read_only: false },
    { name: "search_nodes", description: "Search for nodes in the knowledge graph.", read_only: true },
    { name: "read_graph", description: "Read the entire knowledge graph.", read_only: true },
  ],
  notes: [
    { name: "save_note", description: "Save a short note for later.", read_only: false },
    { name: "list_notes", description: "List the saved notes, oldest first.", read_only: true },
    { name: "search_notes", description: "Find notes that mention a word.", read_only: true },
  ],
  weather: [
    { name: "get_forecast", title: "Forecast", description: "The forecast for a city for the next few days.", read_only: true },
    { name: "get_alerts", description: "Active weather alerts for a region.", read_only: true },
  ],
};
const mcpConnected = new Set<string>();

const stdioTemplate = (name: string, command: string, args: string[], approval: McpServerConfig["approval"]): McpServerConfig => ({
  name,
  enabled: true,
  transport: "stdio",
  command,
  args,
  approval,
});
const NODE_HINT = "Install Node.js (brew install node, or nodejs.org) to get npx.";
const UV_HINT = "Install uv (brew install uv, or docs.astral.sh/uv) to get uvx.";
const home = (id: string) => `https://github.com/modelcontextprotocol/servers/tree/main/src/${id}`;
const integrations: Integration[] = [
  { id: "time", title: "Time", description: "The current time in any time zone, and converting between zones.", requires: "uvx", available: true, install_hint: UV_HINT, homepage: home("time"), fields: [], default_on: true, template: stdioTemplate("time", "uvx", ["mcp-server-time"], "allow_all") },
  { id: "fetch", title: "Web fetch", description: "Fetch a web page and read it as Markdown.", requires: "uvx", available: true, install_hint: UV_HINT, homepage: home("fetch"), fields: [], default_on: true, template: stdioTemplate("fetch", "uvx", ["mcp-server-fetch"], "ask") },
  { id: "memory", title: "Memory", description: "A knowledge graph models can save facts to and recall across threads. Kept in the app's data folder.", requires: "npx", available: true, install_hint: NODE_HINT, homepage: home("memory"), fields: [], default_on: true, template: stdioTemplate("memory", "npx", ["-y", "@modelcontextprotocol/server-memory"], "allow_read_only") },
  { id: "filesystem", title: "Files", description: "Read, write, search and move files in one folder you choose.", requires: "npx", available: true, install_hint: NODE_HINT, homepage: home("filesystem"), fields: [{ key: "folder", label: "Folder", placeholder: "~/Documents", folder: true, secret: false, help: "Models can read and change files only inside this folder." }], default_on: false, template: stdioTemplate("filesystem", "npx", ["-y", "@modelcontextprotocol/server-filesystem", "{folder}"], "allow_read_only") },
  { id: "git", title: "Git", description: "Status, diffs, log, branches and commits in one git repository.", requires: "uvx", available: true, install_hint: UV_HINT, homepage: home("git"), fields: [{ key: "repository", label: "Repository", placeholder: "~/code/my-project", folder: true, secret: false, help: "A folder that is a git repository." }], default_on: false, template: stdioTemplate("git", "uvx", ["mcp-server-git", "--repository", "{repository}"], "allow_read_only") },
  { id: "sequential-thinking", title: "Sequential thinking", description: "A scratchpad tool for working through a problem step by step, revising as it goes.", requires: "npx", available: false, install_hint: NODE_HINT, homepage: home("sequentialthinking"), fields: [], default_on: false, template: stdioTemplate("sequential-thinking", "npx", ["-y", "@modelcontextprotocol/server-sequential-thinking"], "allow_all") },
  { id: "github", title: "GitHub", description: "Repositories, issues, pull requests and code search, through GitHub's hosted MCP server.", available: true, homepage: "https://github.com/github/github-mcp-server", fields: [{ key: "token", label: "Personal access token", placeholder: "github_pat_…", folder: false, secret: true, help: "A personal access token from github.com/settings/personal-access-tokens. Stored in plain text in Settings, like API keys." }], default_on: false, template: { name: "github", enabled: true, transport: "http", url: "https://api.githubcopilot.com/mcp/", headers: { Authorization: "Bearer {token}" }, approval: "allow_read_only" } },
];
const notes: string[] = ["Book the dentist", "Renew passport before March"];

function mcpStatusOf(s: McpServerConfig): McpServerStatus {
  if (!s.enabled) return { name: s.name, state: "disabled", tools: [] };
  const tools = mcpTools[s.name];
  if (!tools)
    return mcpConnected.has(s.name)
      ? { name: s.name, state: "failed", error: `could not start \`${s.transport === "stdio" ? s.command : s.url}\` (browser mock: only "notes" and "weather" exist)`, tools: [] }
      : { name: s.name, state: "idle", tools: [] };
  if (!mcpConnected.has(s.name)) return { name: s.name, state: "idle", tools: [] };
  return {
    name: s.name,
    state: "connected",
    server_info: { name: `${s.name}-mcp`, version: "1.2.0" },
    protocol_version: s.name === "weather" ? "2026-07-28" : "2025-11-25",
    tools,
  };
}

const BUILTIN_DESCRIPTIONS: Record<string, string> = {
  list_threads: "The status board: every primary thread with its status and latest reply.",
  read_thread: "Read the recent messages of another primary thread or of a sub-thread.",
  send_to_primary: "Send a message to another primary thread.",
  spawn_subthread: "Start a sub-thread to work on a task in parallel.",
  ask_primary: "Ask your primary thread for something you can't do from here.",
  post_to_log: "Add an entry to the log your thread family shares.",
  read_log: "Read your thread family's shared log.",
  set_status: "Set the one-line status other threads see for this thread.",
  load_skill: "Load a skill: a saved set of instructions for a kind of task.",
  save_skill: "Create or replace a skill, which the user can then run by typing /name.",
  update_goal_plan: "Record the plan for this thread's goal (set by the user with /goal), replacing the previous one.",
  inspect_threads: "Inspect the harness's run data: every thread with its turns, calls, tokens, cost and time.",
  inspect_thread: "Inspect one thread's run data: totals, then its model calls one by one.",
  inspect_call: "Inspect one model call in full: prompt, tools, reasoning, reply and tool calls.",
  compare_models: "Run the same prompt on several models in sub-threads and compare the replies.",
};

/** The inspection tools (see tool_specs in inspect.rs). */
const inspectNames = (t: Thread) =>
  settings.inspect_tools === false
    ? []
    : ["inspect_threads", "inspect_thread", "inspect_call", ...(t.parent_id ? [] : ["compare_models"])];

function toolSetFor(thread: Thread): ToolSet {
  const builtin = [
    ...(settings.thread_tools
      ? thread.parent_id
        ? ["ask_primary", "post_to_log", "read_log", "set_status"]
        : ["list_threads", "read_thread", "send_to_primary", "spawn_subthread", "post_to_log", "read_log", "set_status"]
      : []),
    "load_skill",
    "save_skill",
    ...(thread.parent_id ? [] : ["update_goal_plan"]),
    ...inspectNames(thread),
  ].map((name) => ({ name, description: BUILTIN_DESCRIPTIONS[name] ?? name, input_schema: { type: "object" } }));
  const set: ToolSet = { tools: builtin, mcp: [] };
  for (const s of settings.mcp_servers ?? []) {
    if (!s.enabled || !mcpTools[s.name]) continue;
    mcpConnected.add(s.name);
    for (const t of mcpTools[s.name]) {
      const name = `mcp__${s.name}__${t.name}`;
      set.tools.push({ name, description: `[MCP server "${s.name}"] ${t.description}`, input_schema: { type: "object" } });
      set.mcp!.push({ name, server: s.name, tool: t.name, read_only: t.read_only });
    }
  }
  return set;
}

const approvalWaiters = new Map<string, { request: ApprovalRequest; resolve: (d: ApprovalDecision) => void }>();

/** What a mock MCP tool returns. */
function runMcpTool(server: string, tool: string, input: Record<string, unknown>): { content: string; is_error?: boolean } {
  if (server === "notes" && tool === "save_note") {
    notes.push(String(input.text ?? ""));
    return { content: `Saved note ${notes.length}.` };
  }
  if (server === "notes" && tool === "list_notes") return { content: notes.map((n, i) => `${i + 1}. ${n}`).join("\n") };
  if (server === "weather" && tool === "get_forecast")
    return {
      content: `${input.city}: Thursday 4°C, light rain. Friday 6°C, cloudy. Saturday 9°C, sunny spells.`,
    };
  return { content: `${tool} failed: not available in the browser mock`, is_error: true };
}

/**
 * Like toolRound, for MCP tools: each call waits for the user's approval when
 * the server's settings say so, then runs.
 */
function mcpRound(thread: Thread, chain: string, byUser: boolean, calls: Call[], thinking: string, closing: (results: string[]) => string) {
  const parts: Part[] = calls.map((c) => ({ type: "tool_call", id: `toolu_${uid().slice(0, 8)}`, ...c }));
  streamReply(thread, thinking, "", parts, async (msg, stopped) => {
    if (stopped) return endTurn(thread, msg, chain, byUser);
    const results: Part[] = [];
    let cancelled = false;
    running.set(thread.id, () => {
      cancelled = true;
      for (const w of approvalWaiters.values()) if (w.request.thread_id === thread.id) w.resolve("deny");
    });
    for (const p of parts) {
      const call = p as Extract<Part, { type: "tool_call" }>;
      const [, server, tool] = /^mcp__(.+?)__(.+)$/.exec(call.name)!;
      const cfg = settings.mcp_servers?.find((s) => s.name === server);
      const info = mcpTools[server]?.find((t) => t.name === tool);
      const ask =
        !cfg?.always_allow?.includes(tool) &&
        (cfg?.approval === "ask" || (cfg?.approval === "allow_read_only" && !info?.read_only));
      let decision: ApprovalDecision = "allow_once";
      if (ask && !cancelled) {
        const request: ApprovalRequest = {
          thread_id: thread.id,
          call_id: call.id,
          tool: call.name,
          server,
          server_tool: tool,
          input: call.input,
          read_only: !!info?.read_only,
        };
        decision = await new Promise<ApprovalDecision>((resolve) => {
          approvalWaiters.set(call.id, { request, resolve });
          emit({ type: "approval_requested", request });
        });
        approvalWaiters.delete(call.id);
        emit({ type: "approval_resolved", thread_id: thread.id, call_id: call.id, decision });
      }
      if (cancelled || decision === "deny") {
        results.push({
          type: "tool_result",
          tool_call_id: call.id,
          name: call.name,
          content: cancelled ? "Stopped: the user stopped this turn." : "The user declined to run this tool.",
          is_error: true,
        });
        continue;
      }
      emit({ type: "tool_started", thread_id: thread.id, call_id: call.id, name: call.name });
      await new Promise((r) => setTimeout(r, 400));
      const out = runMcpTool(server, tool, call.input);
      results.push({ type: "tool_result", tool_call_id: call.id, name: call.name, content: out.content, is_error: out.is_error });
    }
    thread.messages.push(msg);
    emit({ type: "message_added", thread_id: thread.id, message: msg });
    const resultMsg: Message = { id: uid(), role: "user", parts: results, created_at: now() };
    thread.messages.push(resultMsg);
    emit({ type: "message_added", thread_id: thread.id, message: resultMsg });
    if (cancelled) return endTurn(thread, { ...msg, id: uid(), parts: [], error: "Stopped." }, chain, byUser);
    streamReply(thread, "", closing(results.map((r) => (r.type === "tool_result" ? r.content : ""))), [], (final) =>
      endTurn(thread, final, chain, byUser),
    );
  });
}

/** Front matter `description:` and the body of a SKILL.md. */
function parseSkillMd(name: string, md: string, builtin: boolean): Skill {
  const m = /^---\r?\n([\s\S]*?)\r?\n---\r?\n([\s\S]*)$/.exec(md);
  const desc = m ? /^description:\s*(.*)$/m.exec(m[1])?.[1] ?? "" : "";
  return { name, description: desc.replace(/^"|"$/g, ""), builtin, instructions: (m ? m[2] : md).trim() };
}

const builtinSkills: Skill[] = [parseSkillMd("create-skill", createSkillMd, true), parseSkillMd("goal", goalMd, true)];
/** User skills, by name. Seeded with one so the slash menu has something to show. */
const userSkills = new Map<string, Skill>([
  [
    "release-notes",
    {
      name: "release-notes",
      description:
        "Drafts release notes from merged PRs, grouped by feature, fix and breaking change. Use when the user asks for release notes, a changelog or \"what shipped\".",
      builtin: false,
      instructions: "# Release notes\n\n1. List merged PRs since the last tag.\n2. Group them: Features, Fixes, Breaking.\n3. One line each, user-facing words.",
    },
  ],
  [
    "review-pr",
    {
      name: "review-pr",
      description: "Reviews a pull request for bugs, missing tests and unclear names. Use when the user asks for a code review or shares a PR link.",
      builtin: false,
      instructions: "# Review a PR\n\nCheck correctness first, then tests, then naming.",
    },
  ],
]);

function skillList(): Skill[] {
  const all = new Map(builtinSkills.map((s) => [s.name, s]));
  for (const s of userSkills.values()) all.set(s.name, s);
  return [...all.values()].sort((a, b) => a.name.localeCompare(b.name));
}

function findSkill(name: string): Skill {
  const s = skillList().find((x) => x.name === name);
  if (!s) throw `no skill named /${name} (type / to see the skills you have)`;
  return s;
}

function saveSkill(name: string, description: string, instructions: string): Skill {
  if (!/^[a-z0-9][a-z0-9-]{0,63}$/.test(name)) throw `invalid skill: "${name}" is not a valid skill name`;
  if (!description.trim()) throw "invalid skill: the description is empty";
  if (!instructions.trim()) throw "invalid skill: the instructions are empty";
  const s: Skill = { name, description: description.trim(), builtin: false, instructions: instructions.trim() };
  userSkills.set(name, s);
  return s;
}

const inbox = new Map<string, Message[]>();
const logs = new Map<string, LogEntry[]>();
/** Wake-ups used, by chain. */
const chains = new Map<string, number>();

const threads = new Map<string, Thread>();
const listeners = new Set<(e: ChatEvent) => void>();
const running = new Map<string, () => void>();

const uid = () => crypto.randomUUID();
const now = () => new Date().toISOString();
const emit = (e: ChatEvent) => listeners.forEach((l) => l(e));

function get(id: string): Thread {
  const t = threads.get(id);
  if (!t) throw `thread not found: ${id}`;
  return t;
}

function touch(t: Thread): Thread {
  t.updated_at = now();
  return structuredClone(t);
}

// ----- traces, so the inspector has something to show ----------------------------

/** Tools the core offers, by thread kind (see tool_specs in tools.rs). */
const toolNames = (t: Thread) => [
  ...(settings.thread_tools
    ? t.parent_id
      ? ["ask_primary", "post_to_log", "read_log", "set_status", "load_skill", "save_skill"]
      : ["list_threads", "read_thread", "send_to_primary", "spawn_subthread", "post_to_log", "read_log", "set_status", "load_skill", "save_skill"]
    : ["load_skill", "save_skill"]),
  ...inspectNames(t),
];

/** The turn each thread is in: its id and how many model calls it made. */
const turns = new Map<string, { id: string; round: number }>();

/** Rough tokens: about four characters each, plus ~260 per tool definition. */
function estimateInput(t: Thread): number {
  const chars = t.messages
    .filter((m) => !m.error)
    .reduce((a, m) => a + m.parts.reduce((b, p) => b + JSON.stringify(p).length, 0), 0);
  return Math.round((chars + (t.system_prompt?.length ?? 0)) / 4) + toolNames(t).length * 260 + 40;
}

function requestShape(t: Thread) {
  const history = t.messages.filter((m) => !m.error);
  const parts = history.flatMap((m) => m.parts);
  const tools = toolNames(t);
  return {
    messages: history.length,
    user_messages: history.filter((m) => m.role === "user").length,
    assistant_messages: history.filter((m) => m.role === "assistant").length,
    tool_results: parts.filter((p) => p.type === "tool_result").length,
    thinking_blocks: parts.filter((p) => p.type === "thinking").length,
    system_chars: t.system_prompt?.length ?? 0,
    tools,
    body_bytes: JSON.stringify(requestBody(t, history)).length,
    max_tokens: 64000,
    thinking: { type: "adaptive", display: "summarized", block_binding: { prefix_mismatch_behavior: "error" } },
  };
}

/** Roughly the body the core would send (see build_body in anthropic.rs). */
function requestBody(t: Thread, history: Message[]) {
  return {
    model: t.model,
    max_tokens: 64000,
    stream: true,
    thinking: { type: "adaptive", display: "summarized", block_binding: { prefix_mismatch_behavior: "error" } },
    ...(t.system_prompt ? { system: t.system_prompt } : {}),
    tools: toolNames(t).map((name) => ({ name, description: "(the browser mock leaves tool descriptions out)", input_schema: { type: "object" } })),
    messages: history.map((m) => ({
      role: m.role,
      content: m.parts.map((p) =>
        p.type === "text"
          ? { type: "text", text: p.text }
          : p.type === "thinking"
            ? { type: "thinking", thinking: p.text, signature: "(mock)" }
            : p.type === "tool_call"
              ? { type: "tool_use", id: p.id, name: p.name, input: p.input }
              : { type: "tool_result", tool_use_id: p.tool_call_id, content: p.content, is_error: p.is_error || undefined },
      ),
    })),
  };
}

/** Stream `thinking` then `text` as one assistant reply; calls `done` with the message. */
function streamReply(
  thread: Thread,
  thinking: string,
  text: string,
  extra: Part[],
  done: (msg: Message, stopped: boolean) => void,
) {
  const messageId = uid();
  const turn = turns.get(thread.id) ?? { id: uid(), round: 0 };
  turn.round++;
  turns.set(thread.id, turn);
  const shape = requestShape(thread);
  const input = estimateInput(thread);
  const startedAt = now();
  const t0 = performance.now();
  let firstToken: number | undefined;
  let firstText: number | undefined;
  const stream = { text_deltas: 0, thinking_deltas: 0, text_chars: 0, thinking_chars: 0 };
  emit({ type: "started", thread_id: thread.id, message_id: messageId, model: thread.model });
  const chunks = [
    ...(thinking.match(/.{1,12}/g) ?? []).map((t) => ({ kind: "thinking" as const, t })),
    ...(text.match(/[\s\S]{1,6}/g) ?? []).map((t) => ({ kind: "text" as const, t })),
  ];
  let i = 0;
  let sent = "";
  const finish = (error?: string) => {
    clearInterval(timer);
    const parts: Part[] = [{ type: "thinking", text: thinking }];
    if (error ? sent : text) parts.push({ type: "text", text: error ? sent : text });
    if (!error) parts.push(...extra);
    const msg: Message = {
      id: messageId,
      role: "assistant",
      parts,
      created_at: now(),
      provider: thread.provider,
      model: thread.model,
      stop_reason: error ? undefined : extra.length ? "tool_use" : "end_turn",
      usage: error
        ? undefined
        : {
            input_tokens: input,
            output_tokens: Math.round((thinking.length + text.length + JSON.stringify(extra).length) / 4) + 8,
          },
      error,
      raw: {
        provider: "anthropic",
        model: thread.model,
        content: parts.map((p) =>
          p.type === "thinking"
            ? { type: "thinking", thinking: p.text, signature: "(mock)" }
            : p.type === "tool_call"
              ? { type: "tool_use", id: p.id, name: p.name, input: p.input }
              : p,
        ),
      },
      trace: {
        turn_id: turn.id,
        round: turn.round,
        requested_model: thread.model,
        started_at: startedAt,
        first_token_ms: firstToken,
        first_text_ms: firstText,
        duration_ms: Math.round(performance.now() - t0),
        attempts: 1,
        request: shape,
        stream,
      } satisfies RequestTrace,
    };
    done(msg, !!error);
  };
  let wait = 12; // ticks before the first token, like a model thinking
  const timer = setInterval(() => {
    if (wait-- > 0) return;
    const c = chunks[i++];
    if (!c) return finish();
    if (c.kind === "text") sent += c.t;
    const at = Math.round(performance.now() - t0);
    firstToken ??= at;
    if (c.kind === "text") firstText ??= at;
    stream[c.kind === "text" ? "text_deltas" : "thinking_deltas"]++;
    stream[c.kind === "text" ? "text_chars" : "thinking_chars"] += c.t.length;
    emit({
      type: c.kind === "text" ? "text_delta" : "thinking_delta",
      thread_id: thread.id,
      message_id: messageId,
      text: c.t,
    });
  }, 20);
  running.set(thread.id, () => finish("Stopped."));
}

const family = (t: Thread) => t.parent_id ?? t.id;
const roleOf = (t: Thread) => (t.parent_id ? `Sub-thread${t.sub_number ? ` ${t.sub_number}` : ""}` : "Orchestrator");

// Same rules as `title_from` in crates/harness-core/src/thread.rs.
const FILLERS = [
  "hi there", "hey there", "hello there", "hi", "hey", "hello", "yo", "ahh", "ah", "oh", "ok", "okay", "so", "um",
  "uh", "hmm", "well", "alright", "right", "cool", "great", "thanks", "please", "pls", "quick question", "can you",
  "could you", "would you", "will you", "can we", "could we", "should we", "let's", "lets", "let us", "i want you to",
  "i'd like you to", "i would like you to", "i need you to", "i want to", "i'd like to", "i would like to",
  "i need to", "help me", "go ahead and", "also", "now", "and", "then", "just",
];
const DANGLING = new Set(
  "a an the and or but to of for with in on at by from so that this my our your is are be it as into about bit".split(" "),
);
const cap = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);
function shorten(text: string): string {
  const words: string[] = [];
  let len = 0;
  for (const w of text.split(/\s+/).filter(Boolean)) {
    const add = w.length + (words.length ? 1 : 0);
    if (words.length === 6 || (len + add > 32 && words.length)) break;
    words.push(w);
    len += add;
  }
  if (words.length === 1 && len > 32) return cap(words[0].slice(0, 32));
  while (words.length > 1 && DANGLING.has(words[words.length - 1].replace(/[^\p{L}\p{N}]+$/u, "").toLowerCase()))
    words.pop();
  return cap(words.join(" ").replace(/[,.;:!?\-–—…("']+$/, "").trim());
}
function titleFrom(text: string): string {
  const line = text.split("\n").find((l) => l.trim())?.trim() ?? "";
  if (!line) return "New thread";
  let rest = line;
  for (;;) {
    rest = rest.replace(/^[\s,.!;:\-–—…]+/, "");
    const lower = rest.toLowerCase();
    const f = FILLERS.find((f) => lower.startsWith(f) && !/^[\p{L}\p{N}']/u.test(lower.slice(f.length)));
    if (!f) break;
    rest = rest.slice(f.length);
  }
  let clause = rest.split(/(?<=.)[.?!;\n]/)[0];
  for (const sep of [" and then ", " and also ", " and add ", " and ", ", then ", " so that ", " because ", " but "]) {
    const i = clause.toLowerCase().indexOf(sep);
    if (i >= 0 && clause.slice(0, i).trim().split(/\s+/).length >= 2) {
      clause = clause.slice(0, i);
      break;
    }
  }
  return shorten(clause) || shorten(line) || "New thread";
}
const textOf = (m?: Message) => m?.parts.map((p) => (p.type === "text" ? p.text : "")).join("") ?? "";

/** Same rules as `search::search` in crates/harness-core/src/search.rs. */
function search(query: string, limit: number): SearchHit[] {
  const q = query.trim().toLowerCase();
  if (!q) return [];
  const find = (text: string) => {
    const lower = text.toLowerCase();
    const at = lower.indexOf(q);
    if (at < 0) return null;
    const start = Math.max(0, at - 40);
    const end = Math.min(text.length, at + q.length + 100);
    const snippet =
      (start > 0 ? "…" : "") + text.slice(start, end).split(/\s+/).filter(Boolean).join(" ") + (end < text.length ? "…" : "");
    return { snippet, matches: lower.split(q).length - 1 };
  };
  const hits: SearchHit[] = [];
  const sorted = [...threads.values()].sort((a, b) => b.updated_at.localeCompare(a.updated_at));
  for (const t of sorted) {
    const base = { thread_id: t.id, thread_title: t.title, role: roleOf(t), parent_id: t.parent_id, updated_at: t.updated_at };
    let found = 0;
    const title = find(t.title);
    if (title) {
      hits.push({ ...base, ...title });
      found++;
    }
    for (const m of [...t.messages].reverse()) {
      if (found >= 3 || hits.length >= limit) break;
      const f = find(m.parts.map((p) => (p.type === "text" ? p.text : "")).filter(Boolean).join("\n"));
      if (f) {
        hits.push({ ...base, ...f, message_id: m.id, message_role: m.role });
        found++;
      }
    }
    if (hits.length >= limit) break;
  }
  return hits.slice(0, limit);
}

function log(primaryId: string, by: Thread, kind: LogKind, text: string) {
  const list = logs.get(primaryId) ?? [];
  const entry: LogEntry = {
    seq: list.length + 1,
    at: now(),
    thread_id: by.id,
    thread_title: by.title,
    thread_role: roleOf(by),
    kind,
    text,
  };
  logs.set(primaryId, [...list, entry]);
  emit({ type: "log_appended", primary_id: primaryId, entry });
}

function inbound(from: Thread, kind: InboundKind, chain: string, text: string): Message {
  return {
    id: uid(),
    role: "user",
    parts: [{ type: "text", text }],
    created_at: now(),
    from_thread: { id: from.id, title: from.title, kind, chain },
  };
}

/** The other primary thread a user message names by title, if any. */
function mentionedPrimary(thread: Thread, text: string): Thread | undefined {
  const lower = text.toLowerCase();
  return [...threads.values()].find(
    (t) =>
      !t.parent_id &&
      t.id !== thread.id &&
      t.title !== "New thread" &&
      t.title.length >= 3 &&
      lower.includes(t.title.toLowerCase()),
  );
}

function endTurn(thread: Thread, last: Message, chain: string, byUser: boolean) {
  running.delete(thread.id);
  turns.delete(thread.id);
  thread.messages.push(last);
  touch(thread);
  emit({ type: "finished", thread_id: thread.id, message: last });
  const waiter = compareWaiters.get(thread.id);
  if (waiter) {
    compareWaiters.delete(thread.id);
    waiter(last);
  }
  // A sub-thread reports back to its primary (a comparison run only to the log).
  const parent = thread.parent_id && threads.get(thread.parent_id);
  const text = last.error ? `(the turn failed: ${last.error})` : textOf(last);
  if (parent && text) {
    log(parent.id, thread, "result", text);
    if (!byUser && !thread.comparison) deliver(parent, [inbound(thread, "subthread_result", chain, text)]);
  }
  const pending = inbox.get(thread.id);
  inbox.delete(thread.id);
  if (pending?.length) deliver(thread, pending);
  afterGoalTurn(thread, last);
}

/** Like the core's deliver(): append and wake the thread if the chain allows, or queue if busy. */
function deliver(target: Thread, messages: Message[]): string {
  const chain = messages[messages.length - 1].from_thread!.chain;
  if (running.has(target.id)) {
    inbox.set(target.id, [...(inbox.get(target.id) ?? []), ...messages]);
    return "That thread is busy; it gets the message when its current turn ends.";
  }
  for (const m of messages) {
    target.messages.push(m);
    emit({ type: "message_added", thread_id: target.id, message: m });
  }
  touch(target);
  const used = chains.get(chain) ?? 0;
  // A goal's chains get their own, larger allowance.
  const owner = target.parent_id ? threads.get(target.parent_id) : target;
  const max = owner?.goal?.status === "active" ? (settings.goal?.max_wakeups_per_turn ?? 16) : settings.max_wakeups_per_chain;
  if (used >= max)
    return `It was not woken: this chain of automatic turns used its limit of ${max} wake-ups. It will see the message the next time the user writes there.`;
  chains.set(chain, used + 1);
  running.set(target.id, () => {});
  setTimeout(() => mockTurn(target, chain, false), 150);
  return "It is working on it now.";
}

type Call = { name: string; input: Record<string, unknown> };

// ----- inspection and comparison (see crates/harness-core/src/inspect.rs) --------

const compareWaiters = new Map<string, (last: Message) => void>();

const priceOf = (id: string) => providers.flatMap((p) => p.models).find((m) => m.id === id)?.pricing;
const round6 = (x: number) => Math.round(x * 1e6) / 1e6;

function statsOf(messages: Message[]) {
  const s = {
    turns: 0,
    model_calls: 0,
    failed_calls: 0,
    input_tokens: 0,
    output_tokens: 0,
    cost_usd: 0,
    model_seconds: 0,
    tool_calls: 0,
    tool_errors: 0,
    tools_used: {} as Record<string, number>,
  };
  const turnIds = new Set<string>();
  let ms = 0;
  for (const m of messages) {
    if (m.role !== "assistant") continue;
    s.model_calls++;
    if (m.error) s.failed_calls++;
    s.input_tokens += m.usage?.input_tokens ?? 0;
    s.output_tokens += m.usage?.output_tokens ?? 0;
    const p = m.model ? priceOf(m.model) : undefined;
    if (p && m.usage) s.cost_usd += (m.usage.input_tokens * p.input + m.usage.output_tokens * p.output) / 1e6;
    turnIds.add(m.trace?.turn_id ?? m.id);
    ms += m.trace?.duration_ms ?? 0;
    for (const part of m.parts)
      if (part.type === "tool_call") {
        s.tool_calls++;
        s.tools_used[part.name] = (s.tools_used[part.name] ?? 0) + 1;
      }
    s.tool_errors += m.trace?.tool_runs?.filter((r) => r.is_error).length ?? 0;
  }
  s.turns = turnIds.size;
  s.cost_usd = round6(s.cost_usd);
  s.model_seconds = Math.round(ms / 100) / 10;
  return s;
}

function inspectThreads(self: Thread): string {
  const rows = [...threads.values()].map((t) => ({
    thread_id: t.id,
    title: t.title,
    role: roleOf(t),
    model: t.model,
    ...(t.parent_id ? { parent_id: t.parent_id } : {}),
    ...(t.comparison ? { compare_run: true } : {}),
    ...(t.id === self.id ? { this_thread: true } : {}),
    working: running.has(t.id),
    stats: statsOf(t.messages),
  }));
  const sum = (k: "turns" | "model_calls" | "input_tokens" | "output_tokens" | "cost_usd" | "tool_calls") =>
    rows.reduce((a, r) => a + r.stats[k], 0);
  return JSON.stringify({
    threads: rows,
    totals: {
      threads: rows.length,
      turns: sum("turns"),
      model_calls: sum("model_calls"),
      input_tokens: sum("input_tokens"),
      output_tokens: sum("output_tokens"),
      cost_usd: round6(sum("cost_usd")),
      tool_calls: sum("tool_calls"),
    },
    note: "cost_usd is an estimate at list prices.",
  });
}

/** A canned answer per model, of different lengths, so a comparison has something to compare. */
function cannedAnswer(modelId: string, prompt: string): { thinking: string; text: string } {
  const topic = prompt.replace(/[.?!]+$/, "");
  if (modelId.includes("opus"))
    return {
      thinking: "Worth covering the idea, a concrete example and the trap people fall into.",
      text:
        `**${topic}** (browser mock, canned by "Opus").\n\n` +
        `Recursion means a function solves a problem by calling itself on a smaller piece of the same problem, ` +
        `until it reaches a case small enough to answer directly (the *base case*).\n\n` +
        "```python\ndef factorial(n):\n    if n <= 1:      # base case\n        return 1\n    return n * factorial(n - 1)\n```\n\n" +
        `The usual trap is a missing or unreachable base case, which recurses until the stack overflows.`,
    };
  if (modelId.includes("sonnet"))
    return {
      thinking: "A definition and one example.",
      text: `**${topic}** (browser mock, canned by "Sonnet").\n\nA function that calls itself on a smaller input until it hits a base case. Example: factorial(n) = n × factorial(n − 1), with factorial(1) = 1.`,
    };
  return {
    thinking: "Keep it short.",
    text: `(browser mock, canned by "Haiku") A function that calls itself on a smaller version of the problem until it reaches a simple base case.`,
  };
}

/** compare_models, like the core's: one sub-thread per model, wait for all, return the replies. */
function compareRound(thread: Thread, chain: string, byUser: boolean, prompt: string, models: string[], title: string) {
  const callId = `toolu_${uid().slice(0, 8)}`;
  const call: Part = { type: "tool_call", id: callId, name: "compare_models", input: { prompt, models, title } };
  streamReply(
    thread,
    `The user wants the same prompt run on ${models.length} models. I'll use compare_models so each runs in its own sub-thread.`,
    "",
    [call],
    (msg, stopped) => {
      if (stopped) return endTurn(thread, msg, chain, byUser);
      thread.messages.push(msg);
      emit({ type: "message_added", thread_id: thread.id, message: msg });
      running.set(thread.id, () => {});
      const t0 = performance.now();
      const group = uid();
      let next = Math.max(0, ...[...threads.values()].filter((t) => t.parent_id === thread.id).map((t) => t.sub_number ?? 0));
      const all = providers.flatMap((p) => p.models);
      const subs = models.map((id) => {
        const info = all.find((m) => m.id === id)!;
        const sub: Thread = {
          id: uid(),
          title: `${info.display_name.replace(/^Claude /, "")} · ${title}`,
          created_at: now(),
          updated_at: now(),
          provider: "anthropic",
          model: id,
          system_prompt: thread.system_prompt,
          parent_id: thread.id,
          sub_number: ++next,
          comparison: group,
          messages: [],
        };
        sub.tool_set = toolSetFor(sub);
        threads.set(sub.id, sub);
        return { sub, info };
      });
      log(thread.id, thread, "spawned", `Comparing ${subs.map((s) => s.info.display_name).join(", ")} on "${title}": ${prompt}`);
      const done = new Map<string, { last: Message; seconds: number }>();
      const finishAll = () => {
        const results = subs.map(({ sub, info }) => {
          const s = statsOf(sub.messages);
          const r = done.get(sub.id)!;
          return {
            thread_id: sub.id,
            model: info.id,
            model_name: info.display_name,
            model_calls: s.model_calls,
            input_tokens: s.input_tokens,
            output_tokens: s.output_tokens,
            cost_usd: s.cost_usd,
            model_seconds: s.model_seconds,
            seconds: r.seconds,
            reply: textOf(r.last),
          };
        });
        const content = JSON.stringify({
          comparison: title,
          prompt,
          results,
          note: "Each run is a sub-thread (thread_id) you can look into with inspect_thread or inspect_call.",
        });
        const runs: ToolRun[] = [
          { tool_call_id: callId, name: "compare_models", duration_ms: Math.round(performance.now() - t0), result_chars: content.length, is_error: false },
        ];
        msg.trace!.tool_runs = runs;
        const resultMsg: Message = {
          id: uid(),
          role: "user",
          parts: [{ type: "tool_result", tool_call_id: callId, name: "compare_models", content }],
          created_at: now(),
        };
        thread.messages.push(resultMsg);
        emit({ type: "message_added", thread_id: thread.id, message: resultMsg });
        const longest = [...results].sort((a, b) => b.output_tokens - a.output_tokens)[0];
        const fastest = [...results].sort((a, b) => a.seconds - b.seconds)[0];
        const cheapest = [...results].sort((a, b) => a.cost_usd - b.cost_usd)[0];
        const closing =
          `Here's how the ${results.length} models compared on "${title}" (browser mock: the answers are canned, the numbers are measured).\n\n` +
          `| Model | Time | Output tokens | Est. cost |\n|---|---|---|---|\n` +
          results.map((r) => `| ${r.model_name} | ${r.seconds}s | ${r.output_tokens} | $${r.cost_usd.toFixed(5)} |`).join("\n") +
          `\n\n- **Fastest:** ${fastest.model_name}.\n- **Cheapest:** ${cheapest.model_name}.\n` +
          `- **Most thorough:** ${longest.model_name}, which added an example and a common mistake.\n\n` +
          `All agree on the core idea. Open a run's sub-thread to inspect its calls.`;
        streamReply(thread, "The runs are back; I'll compare length, speed and cost.", closing, [], (final) =>
          endTurn(thread, final, chain, byUser),
        );
      };
      subs.forEach(({ sub, info }, i) => {
        compareWaiters.set(sub.id, (last) => {
          done.set(sub.id, { last, seconds: Math.round((performance.now() - t0) / 100) / 10 });
          if (done.size === subs.length) finishAll();
        });
        const task = inbound(thread, "task", chain, prompt);
        sub.messages.push(task);
        emit({ type: "message_added", thread_id: sub.id, message: task });
        running.set(sub.id, () => {});
        const a = cannedAnswer(info.id, prompt);
        setTimeout(
          () => streamReply(sub, a.thinking, a.text, [], (m) => endTurn(sub, m, chain, false)),
          100 + i * 250,
        );
      });
    },
  );
}

/** Run one mock tool call, like the core's run_tool. */
function runTool(thread: Thread, chain: string, call: Call): string {
  const i = call.input as Record<string, string>;
  switch (call.name) {
    case "set_status":
      thread.status = i.status;
      log(family(thread), thread, "status", i.status);
      return "Status updated.";
    case "post_to_log":
      log(family(thread), thread, "post", i.text);
      return `Posted as entry ${logs.get(family(thread))!.length}.`;
    case "spawn_subthread": {
      const sub: Thread = {
        id: uid(),
        title: cap(i.title.trim()),
        created_at: now(),
        updated_at: now(),
        provider: thread.provider,
        model: thread.model,
        system_prompt: thread.system_prompt,
        parent_id: thread.id,
        sub_number:
          Math.max(0, ...[...threads.values()].filter((t) => t.parent_id === thread.id).map((t) => t.sub_number ?? 0)) + 1,
        messages: [],
      };
      threads.set(sub.id, sub);
      roundSpawns.set(thread.id, [...(roundSpawns.get(thread.id) ?? []), sub.id]);
      log(thread.id, thread, "spawned", `Started ${roleOf(sub)} "${sub.title}": ${i.task}`);
      const status = deliver(sub, [inbound(thread, "task", chain, i.task)]);
      return `Started ${roleOf(sub)} "${sub.title}" (thread_id ${sub.id}). ${status}`;
    }
    case "inspect_threads":
      return inspectThreads(thread);
    case "save_skill": {
      const s = saveSkill(i.name, i.description, i.instructions);
      return `Saved the skill /${s.name}. The user can run it by typing /${s.name} at the start of a message.`;
    }
    case "update_goal_plan": {
      if (!thread.goal) return "No goal is set in this thread. The user sets one with /goal.";
      const spawned = roundSpawns.get(thread.id) ?? [];
      thread.goal.plan = (call.input.steps as PlanStep[]).map((st) => ({
        ...st,
        thread_id: st.thread_id?.startsWith("#") ? spawned[Number(st.thread_id.slice(1)) - 1] : st.thread_id,
      }));
      emitGoal(thread);
      const done = thread.goal.plan.filter((x) => x.status === "done").length;
      return `Plan saved: ${done} of ${thread.goal.plan.length} steps done.`;
    }
    case "send_to_primary": {
      const target = get(i.thread_id);
      return `Delivered to "${target.title}". ${deliver(target, [inbound(thread, "message", chain, i.message)])}`;
    }
    default:
      return `${call.name} is not available in this thread`;
  }
}

/** One tool round: a reply that makes `calls`, their results, then a closing reply. */
function toolRound(thread: Thread, chain: string, byUser: boolean, calls: Call[], thinking: string, closing: string) {
  roundSpawns.delete(thread.id);
  const parts: Part[] = calls.map((c) => ({ type: "tool_call", id: `toolu_${uid().slice(0, 8)}`, ...c }));
  streamReply(thread, thinking, "", parts, (msg, stopped) => {
    if (stopped) return endTurn(thread, msg, chain, byUser);
    const runs: ToolRun[] = [];
    const results: Message = {
      id: uid(),
      role: "user",
      parts: parts.map((p) => {
        const call = p as Extract<Part, { type: "tool_call" }>;
        const t0 = performance.now();
        const content = runTool(thread, chain, call);
        // Mock tools are instant; pretend they took a little while.
        const duration_ms = Math.round(performance.now() - t0) + 40 + Math.round(Math.random() * 120);
        runs.push({ tool_call_id: call.id, name: call.name, duration_ms, result_chars: content.length, is_error: false });
        return { type: "tool_result", tool_call_id: call.id, name: call.name, content } as Part;
      }),
      created_at: now(),
    };
    msg.trace!.tool_runs = runs;
    thread.messages.push(msg);
    emit({ type: "message_added", thread_id: thread.id, message: msg });
    thread.messages.push(results);
    emit({ type: "message_added", thread_id: thread.id, message: results });
    streamReply(thread, "", closing, [], (final) => endTurn(thread, final, chain, byUser));
  });
}

/** The mock "model": decides a reply from the last message in the thread. */
function mockTurn(thread: Thread, chain: string, byUser: boolean) {
  const last = thread.messages[thread.messages.length - 1];
  const text = textOf(last);
  const from = last?.from_thread;
  const done = (thinking: string, reply: string) =>
    streamReply(thread, thinking, reply, [], (msg) => endTurn(thread, msg, chain, byUser));

  const goalReply = goalTurn(thread, chain, byUser, last);
  if (goalReply) return;
  if (from?.kind === "task") {
    return toolRound(
      thread,
      chain,
      byUser,
      [{ name: "post_to_log", input: { text: `Picked up the task; working on it.` } }],
      "I have a task from my primary thread. I'll note it in the log first.",
      `Done. This is the browser mock, so the result is canned; in the real app ${thread.model} would work on: "${text}"\n\n` +
        `1. First finding: a canned paragraph that stands in for a real answer, long enough to show how a sub-thread's reply looks in its primary.\n` +
        `2. Second finding: more canned text, because real sub-thread replies are often several paragraphs of notes, lists and caveats.\n` +
        `3. Third finding: the primary shows only the start of this reply until you expand it.\n\n` +
        `Open questions: none from the mock.`,
    );
  }
  if (from?.kind === "subthread_result") return done(`"${from.title}" reported back.`, `**${from.title}** finished. Its result is above.`);
  if (from?.kind === "ask") return done(`"${from.title}" has a question.`, `**${from.title}** asked: "${text}". Noted.`);
  if (from?.kind === "message") {
    if (text.startsWith("Answer from")) return done("A reply to my message.", `**${from.title}** replied:\n\n> ${text}`);
    const sender = threads.get(from.id);
    if (sender)
      return toolRound(
        thread,
        chain,
        byUser,
        [{ name: "send_to_primary", input: { thread_id: sender.id, message: `Answer from "${thread.title}" (canned by the browser mock).` } }],
        `"${from.title}" asked me something. I'll answer it.`,
        `Answered **${from.title}**.`,
      );
  }
  if (last?.skill) {
    const cmd = parseCommand(text);
    const input = cmd?.rest.trim() ?? "";
    if (last.skill.name === "create-skill") {
      if (!input)
        return done(
          "The user wants a new skill but didn't say what for.",
          "Happy to help you make a skill. A few quick questions:\n\n" +
            "1. What task should it handle? Two or three example requests help.\n" +
            "2. What does a good result look like?\n" +
            "3. Any rules or formats it must follow?",
        );
      const name = input.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "").split("-").slice(0, 3).join("-") || "my-skill";
      return toolRound(
        thread,
        chain,
        byUser,
        [
          {
            name: "save_skill",
            input: {
              name,
              description: `Handles ${input}. Use when the user asks about ${input}.`,
              instructions: `# ${input}\n\n1. Restate the goal.\n2. Do the task.\n3. Check the result against the request.`,
            },
          },
        ],
        "The browser mock skips the questions and saves a canned skill.",
        `Saved **/${name}**. Type \`/${name}\` to run it. (In the real app ${thread.model} would ask you a few questions and show you a draft first.)`,
      );
    }
    return done(
      `The user ran /${last.skill.name}.`,
      `Running **/${last.skill.name}** (browser mock, canned reply). Its instructions start:\n\n> ${last.skill.instructions.split("\n").find((l) => l.trim())?.replace(/^#+\s*/, "") ?? ""}` +
        (input ? `\n\nYour input: ${input}` : ""),
    );
  }
  const hasTool = (name: string) => thread.tool_set?.tools.some((t) => t.name === name);
  if (/\bnote\b|remember/i.test(text) && hasTool("mcp__notes__save_note")) {
    const note = text.replace(/^.*?(remember( to)?|note( that)?)\s*/i, "").replace(/[.!]+$/, "") || text;
    return mcpRound(
      thread,
      chain,
      byUser,
      [
        { name: "mcp__notes__save_note", input: { text: note } },
        { name: "mcp__notes__list_notes", input: {} },
      ],
      "The user wants this remembered. I'll save it with the notes server, then check the list.",
      (r) =>
        r[0].startsWith("Saved")
          ? `Saved. Your notes now:\n\n${r[1]}`
          : `I didn't save it, since you declined. Your notes are unchanged:\n\n${r[1]}`,
    );
  }
  const city = /weather in ([A-Z][a-zA-Z]+(?: [A-Z][a-zA-Z]+)*)/.exec(text)?.[1]?.trim();
  if (city && hasTool("mcp__weather__get_forecast")) {
    return mcpRound(
      thread,
      chain,
      byUser,
      [{ name: "mcp__weather__get_forecast", input: { city, days: 3 } }],
      `I'll get the forecast for ${city} from the weather server.`,
      (r) => (r[0].includes("°C") ? `Here's the next few days in **${city}**:\n\n${r[0]}` : `I couldn't get the forecast: ${r[0]}`),
    );
  }
  const models = providers.flatMap((p) => p.models);
  if (hasTool("compare_models") && /\bcompare\b/i.test(text)) {
    const named = models
      .map((m) => ({ id: m.id, at: text.toLowerCase().search(new RegExp(`\\b${m.id.split("-")[1]}\\b`)) }))
      .filter((m) => m.at >= 0)
      .sort((a, b) => a.at - b.at)
      .map((m) => m.id);
    const picked = named.length >= 2 ? named : named.length === 1 ? [named[0], named[0]] : ["claude-haiku-5-5", "claude-haiku-5-5"];
    const prompt = /[:"“](.+?)["”]?$/.exec(text)?.[1]?.trim() || "Explain recursion in two sentences.";
    return compareRound(thread, chain, byUser, prompt, picked.slice(0, 4), titleFrom(prompt));
  }
  if (hasTool("inspect_threads") && /\b(summari[sz]e|inspect|how many tokens|cost)\b/i.test(text)) {
    const data = JSON.parse(inspectThreads(thread));
    const rows = (data.threads as any[])
      .map((r) => `| ${r.title} | ${r.role} | ${r.stats.turns} | ${r.stats.model_calls} | ${r.stats.input_tokens + r.stats.output_tokens} | $${r.stats.cost_usd.toFixed(5)} |`)
      .join("\n");
    return toolRound(
      thread,
      chain,
      byUser,
      [{ name: "inspect_threads", input: {} }],
      "The user wants a summary of the run data. inspect_threads has every thread's totals.",
      `Here's what the harness has recorded so far (browser mock, real counts from this session):\n\n` +
        `| Thread | Role | Turns | Calls | Tokens | Est. cost |\n|---|---|---|---|---|---|\n${rows}\n\n` +
        `In all: ${data.totals.threads} threads, ${data.totals.model_calls} model calls, ` +
        `${data.totals.input_tokens + data.totals.output_tokens} tokens, about $${data.totals.cost_usd.toFixed(4)}. ` +
        `Ask me about any one thread and I'll read its calls with inspect_thread.`,
    );
  }
  const target = settings.thread_tools && !thread.parent_id ? mentionedPrimary(thread, text) : undefined;
  if (target) {
    return toolRound(
      thread,
      chain,
      byUser,
      [{ name: "send_to_primary", input: { thread_id: target.id, message: text } }],
      `The user wants me to check with "${target.title}".`,
      `I've sent your question to **${target.title}**. Its answer will show up here.`,
    );
  }
  if (settings.thread_tools && !thread.parent_id && /sub-?threads?/i.test(text)) {
    return toolRound(
      thread,
      chain,
      byUser,
      [
        { name: "set_status", input: { status: "Waiting on 2 sub-threads" } },
        { name: "spawn_subthread", input: { title: "Research: options", task: `List the options for: ${text}` } },
        { name: "spawn_subthread", input: { title: "Research: risks", task: `List the risks of: ${text}` } },
      ],
      "This splits into two independent questions. I'll start a sub-thread for each.",
      "I started two sub-threads. Their results will arrive here, and you can follow what they say to each other under **Inspect → Between threads**.",
    );
  }
  done(
    "The user is trying the harness in a browser, so this reply is canned.",
    `This is the **browser mock** of the Rust core, so no model was called.\n\n` +
      `Run \`npm run tauri dev\` to talk to ${thread.model} for real. In a primary thread, mention ` +
      `"sub-threads" to see it start two, or another thread's title to message it. You said:\n\n> ${text}`,
  );
}

export const mockBackend = {
  async invoke<T>(cmd: string, args: Record<string, any> = {}): Promise<T> {
    const r = (v: unknown) => structuredClone(v) as T;
    switch (cmd) {
      case "list_providers":
        return r(providers);
      case "check_provider_key": {
        // Pretend: keys starting sk-ant- work. An empty key falls back to the
        // environment variable, which the mock has unless the URL says ?nokey.
        await new Promise((ok) => setTimeout(ok, 300));
        const key: string = args.settings?.api_key?.trim() ?? "";
        if (!key)
          return r(
            new URLSearchParams(location.search).has("nokey")
              ? "no API key: add one in Settings or set the ANTHROPIC_API_KEY environment variable"
              : null,
          );
        return r(key.startsWith("sk-ant-") ? null : "the API key was rejected (invalid x-api-key)");
      }
      case "get_settings":
        return r(settings);
      case "update_settings":
        if (!isAllowed(args.settings, args.settings.default_model))
          throw `invalid settings: the default model ${args.settings.default_model} is not in the allowed models`;
        settings = args.settings;
        return r(settings);
      case "list_threads":
        return r(
          [...threads.values()]
            .sort((a, b) => b.updated_at.localeCompare(a.updated_at))
            .map((t) => ({
              id: t.id,
              title: t.title,
              updated_at: t.updated_at,
              provider: t.provider,
              model: t.model,
              message_count: t.messages.length,
              parent_id: t.parent_id,
              sub_number: t.sub_number,
              role: roleOf(t),
              status: t.status,
              last_reply: textOf([...t.messages].reverse().find((m) => m.role === "assistant" && textOf(m))),
              goal_status: t.goal?.status,
            })),
        );
      case "get_thread":
        return r(get(args.id));
      case "goal_action": {
        const t = get(args.threadId);
        goalAction(t, args.action);
        return r(t);
      }
      case "search_threads":
        return r(search(String(args.query ?? ""), args.limit ?? 50));
      case "get_log":
        return r(logs.get(args.primaryId) ?? []);
      case "create_thread": {
        const t: Thread = {
          id: uid(),
          title: "New thread",
          created_at: now(),
          updated_at: now(),
          provider: settings.default_provider,
          model: settings.default_model,
          system_prompt: settings.default_system_prompt,
          messages: [],
        };
        threads.set(t.id, t);
        return r(t);
      }
      case "delete_thread":
        for (const t of [...threads.values()].filter((t) => t.id === args.id || t.parent_id === args.id)) {
          running.get(t.id)?.();
          running.delete(t.id);
          inbox.delete(t.id);
          threads.delete(t.id);
        }
        logs.delete(args.id);
        return r(undefined);
      case "rename_thread": {
        const t = get(args.id);
        t.title = args.title.trim() || "New thread";
        return r(touch(t));
      }
      case "set_thread_model": {
        const t = get(args.id);
        if (!isAllowed(settings, args.model)) throw `${args.model} is not in the allowed models (change this in Settings)`;
        t.provider = args.provider;
        t.model = args.model;
        return r(touch(t));
      }
      case "set_system_prompt": {
        const t = get(args.id);
        t.system_prompt = args.prompt?.trim() || undefined;
        return r(touch(t));
      }
      case "send_message": {
        const t = get(args.threadId);
        if (!isAllowed(settings, t.model)) throw `${t.model} is not in the allowed models (change this in Settings)`;
        if (running.has(t.id)) throw "a reply is already being generated in this thread";
        const text = String(args.text).trim();
        const cmd = parseCommand(text);
        let goalCondition: string | null = null;
        if (cmd?.name === "goal") {
          goalCondition = goalCommand(t, cmd.rest);
          if (!goalCondition) return r(t);
        }
        const skill = cmd ? findSkill(cmd.name) : undefined;
        if (t.messages.length === 0 && t.title === "New thread") t.title = titleFrom(goalCondition ?? text);
        if (goalCondition) {
          t.goal = newGoal(t, goalCondition);
          emitGoal(t);
        }
        t.messages.push({
          id: uid(),
          role: "user",
          parts: [{ type: "text", text }],
          created_at: now(),
          skill: skill && { name: skill.name, instructions: skill.instructions },
        });
        if (!t.tool_set) t.tool_set = toolSetFor(t);
        const snapshot = touch(t);
        running.set(t.id, () => {});
        setTimeout(() => mockTurn(t, uid(), true), 50);
        return r(snapshot);
      }
      case "mcp_status":
        if (args.connect) for (const s of settings.mcp_servers ?? []) if (s.enabled) mcpConnected.add(s.name);
        await new Promise((res) => setTimeout(res, args.connect ? 600 : 0));
        return r((settings.mcp_servers ?? []).map(mcpStatusOf));
      case "reconnect_mcp":
        mcpConnected.add(args.name);
        return r((settings.mcp_servers ?? []).map(mcpStatusOf));
      case "test_mcp_server": {
        await new Promise((res) => setTimeout(res, 500));
        const c = args.config as McpServerConfig;
        const seen = mcpTools[c.name];
        if (!seen)
          return r({
            name: c.name,
            state: "failed",
            error: `could not start \`${c.transport === "stdio" ? c.command : c.url}\`: No such file or directory. Use the full path to the program if it isn't found.\n\n(browser mock: only "notes" and "weather" connect)`,
            tools: [],
          });
        mcpConnected.add(c.name);
        return r(mcpStatusOf({ ...c, enabled: true }));
      }
      case "list_integrations":
        return r(integrations);
      case "integration_config": {
        const i = integrations.find((x) => x.id === args.id);
        if (!i) throw `MCP: there is no integration named ${args.id}`;
        const vals = args.values as Record<string, string>;
        for (const f of i.fields) if (!vals[f.key]?.trim()) throw `MCP: ${i.title} needs a value for ${f.label}`;
        const sub = (x: string) => x.replace(/\{(\w+)\}/g, (_, k) => vals[k]?.trim() ?? "");
        const t = structuredClone(i.template);
        if (t.transport === "stdio") t.args = t.args?.map(sub);
        else t.headers = Object.fromEntries(Object.entries(t.headers ?? {}).map(([k, v]) => [k, sub(v)]));
        return r(t);
      }
      case "pending_approvals":
        return r([...approvalWaiters.values()].map((w) => w.request));
      case "resolve_approval": {
        const w = approvalWaiters.get(args.callId);
        if (!w) throw "MCP: that tool call is no longer waiting";
        if (args.decision === "always_allow") {
          const s = settings.mcp_servers?.find((x) => x.name === w.request.server);
          if (s && !s.always_allow?.includes(w.request.server_tool))
            s.always_allow = [...(s.always_allow ?? []), w.request.server_tool];
        }
        w.resolve(args.decision);
        return r(undefined);
      }
      case "list_skills":
        return r(skillList().map(({ instructions: _, ...info }) => info));
      case "get_skill":
        return r(findSkill(args.name));
      case "save_skill":
        return r(saveSkill(args.name, args.description, args.instructions));
      case "delete_skill": {
        if (!userSkills.delete(args.name)) throw `${args.name} is built in and can't be deleted`;
        return r(undefined);
      }
      case "skills_dir":
        return r("~/Library/Application Support/dev.learningharness.app/skills");
      case "inspect_request": {
        const t = get(args.threadId);
        const idx = t.messages.findIndex((m) => m.id === args.messageId);
        if (idx < 0) throw `no message ${args.messageId} in this thread`;
        const history = t.messages.slice(0, idx).filter((m) => !m.error);
        return r({
          notes: ["Browser mock: an approximation of the request the Rust core builds, with tool descriptions left out."],
          request: {
            method: "POST",
            url: "https://api.anthropic.com/v1/messages",
            headers: {
              "x-api-key": "(hidden)",
              "anthropic-version": "2026-10-21",
              "anthropic-beta": "thinking-binding-controls-2026-08-01",
              "content-type": "application/json",
            },
            body: requestBody(t, history),
          },
        });
      }
      case "stop_generation": {
        const stop = running.get(args.threadId);
        stop?.();
        return r(!!stop);
      }
      default:
        throw `mock: unknown command ${cmd}`;
    }
  },

  onChatEvent(handler: (e: ChatEvent) => void) {
    listeners.add(handler);
    return () => listeners.delete(handler);
  },
};

// ----- goals: a scripted run of the goal skill and the evaluator ------------

/** Sub-threads spawned in the current tool round, so a plan can link them as "#1", "#2". */
const roundSpawns = new Map<string, string[]>();

const emitGoal = (t: Thread) => emit({ type: "goal_updated", thread_id: t.id, goal: t.goal ? structuredClone(t.goal) : null });

const subsRunning = (t: Thread) => [...threads.values()].some((x) => x.parent_id === t.id && running.has(x.id));

function newGoal(t: Thread, condition: string): Goal {
  return {
    id: uid(),
    condition,
    status: "active",
    plan: [],
    started_at: now(),
    turns: 0,
    max_turns: settings.goal?.max_turns ?? 20,
    idle_turns: 0,
    from_message: t.messages.length,
    checked_upto: t.messages.length,
    checks: [],
  };
}

/** Like goal_command in the core: true when handled without a model turn. */
function goalCommand(t: Thread, rest: string): string | null {
  const r = rest.trim().toLowerCase();
  if (r === "" || r === "status") {
    if (!t.goal) throw "goal: no goal is set. Type /goal followed by the condition to reach";
    return "";
  }
  if (r === "pause" || r === "resume" || r === "continue" || ["clear", "stop", "off", "reset", "none", "cancel"].includes(r)) {
    goalAction(t, r === "pause" ? "pause" : r === "resume" || r === "continue" ? "resume" : "clear");
    return "";
  }
  if (t.parent_id) throw "goal: goals run in a primary (top-level) thread, which can start sub-threads";
  return rest.trim();
}

function goalAction(t: Thread, action: "pause" | "resume" | "clear") {
  if (!t.goal) throw "goal: no goal is set in this thread";
  if (action === "clear") t.goal = undefined;
  else if (action === "pause") {
    if (t.goal.status !== "active") throw "goal: the goal isn't active";
    t.goal.status = "paused";
    t.goal.status_reason = "Paused by you.";
  } else {
    if (t.goal.status === "active") throw "goal: the goal is already active";
    if (running.has(t.id)) throw "a reply is already being generated in this thread";
    Object.assign(t.goal, { status: "active", status_reason: undefined, ended_at: undefined, idle_turns: 0 });
    if (t.goal.turns >= t.goal.max_turns) t.goal.max_turns = t.goal.turns + (settings.goal?.max_turns ?? 20);
    goalNote(t, "resume", `The user resumed the goal: ${t.goal.condition}\n\nContinue from where the work stopped.`);
  }
  emitGoal(t);
  touch(t);
}

function goalNote(t: Thread, kind: GoalNote["kind"], text: string) {
  const m: Message = { id: uid(), role: "user", parts: [{ type: "text", text }], created_at: now(), goal_note: { goal_id: t.goal!.id, kind } };
  t.messages.push(m);
  emit({ type: "message_added", thread_id: t.id, message: m });
  running.set(t.id, () => {});
  setTimeout(() => mockTurn(t, uid(), false), 150);
}

/** After a turn: the evaluator's check, as in after_goal_turn. */
function afterGoalTurn(t: Thread, last: Message) {
  const g = t.goal;
  if (!g || g.status !== "active" || running.has(t.id)) return;
  if (last.error) {
    g.status = "paused";
    g.status_reason = last.error === "Stopped." ? "Paused because you stopped the turn." : `Paused because a turn failed: ${last.error}`;
    return emitGoal(t);
  }
  if (subsRunning(t)) return;
  setTimeout(() => {
    if (t.goal !== g || g.status !== "active" || running.has(t.id) || subsRunning(t)) return;
    const reply = textOf(last);
    const allDone = g.plan.length > 0 && g.plan.every((s) => s.status === "done");
    const met = allDone && /evidence/i.test(reply);
    const reason = met
      ? "Every step is done and the reply quotes the evidence for each part of the condition: the combined result and the review's three passing checks."
      : allDone
        ? "The reply says every step is done but doesn't show the final result or what the review checked, so there is no evidence the condition holds."
        : "The plan still has steps that aren't done.";
    const usedTools = t.messages.slice(g.checked_upto).some((m) => m.role === "assistant" && m.parts.some((p) => p.type === "tool_call"));
    g.turns++;
    g.checked_upto = t.messages.length;
    g.idle_turns = usedTools ? 0 : g.idle_turns + 1;
    g.checks.push({ turn: g.turns, verdict: met ? "met" : "not_met", reason, at: now(), model: settings.goal?.evaluator_model ?? "claude-haiku-5-5" });
    if (met) {
      g.status = "met";
      g.ended_at = now();
    } else if (g.idle_turns >= 2) {
      g.status = "paused";
      g.status_reason = "Paused: 2 goal turns in a row made no tool calls, so the work looks stuck. Send a message or /goal resume to go on.";
    } else if (g.turns >= g.max_turns) {
      g.status = "budget_limited";
      g.ended_at = now();
    }
    emitGoal(t);
    touch(t);
    if (g.status === "active")
      goalNote(
        t,
        "continue",
        `Goal check after turn ${g.turns} of ${g.max_turns}: not met yet. ${reason}\n\nKeep working toward the goal: ${g.condition}`,
      );
    else if (g.status === "budget_limited")
      goalNote(t, "budget", `Goal check: the goal used its budget of ${g.max_turns} turns without the condition holding.`);
  }, 700);
}

const step = (title: string, status: PlanStep["status"], note?: string, thread_id?: string): PlanStep => ({ title, status, note, thread_id });

/** The scripted goal skill. Returns true when it handled the turn. */
function goalTurn(t: Thread, chain: string, byUser: boolean, last?: Message): boolean {
  const g = t.goal;
  const from = last?.from_thread;
  if (from?.kind === "task" && t.parent_id && threads.get(t.parent_id)?.goal) {
    const task = textOf(last);
    const kind = /^Survey/.test(task) ? "survey" : /^Plan/.test(task) ? "plan" : /^Review/.test(task) ? "review" : "work";
    const replies = {
      survey:
        "Survey done. What exists: a README with build steps, a test script, and a PR template. What's missing: anything on first-time setup and how reviews work. Tools available: file reads and the web fetch integration.",
      plan: "Proposed plan:\n1. Gather what exists (done by the survey).\n2. Draft the setup and testing sections.\n3. Draft the contributing and review sections.\n4. Combine and review against the condition.\n\nSteps 2 and 3 are independent and can run at the same time.",
      work: "Drafted the section (about 300 words). Evidence: the text is below, each command was copied from the README and checked against the scripts in package.json.\n\n> (canned draft from the browser mock)",
      review:
        "Review done. Evidence: (1) every section the condition names is present, (2) each command in the guide matches the repo's scripts, (3) the page is one page (about 640 words). All three checks pass.",
    };
    toolRound(t, chain, byUser, [{ name: "post_to_log", input: { text: `Picked up: ${task.split("\n")[0].slice(0, 80)}` } }], "A task from the orchestrator. I'll log that I'm on it.", replies[kind]);
    return true;
  }
  if (!g || t.parent_id) return false;
  if (last?.skill?.name === "goal") {
    toolRound(
      t,
      chain,
      byUser,
      [
        { name: "set_status", input: { status: "Planning the goal" } },
        { name: "spawn_subthread", input: { title: "Survey", task: `Survey the current state for this goal and report facts only, no plan: ${g.condition}` } },
        { name: "spawn_subthread", input: { title: "Planner", task: `Plan 3 to 8 steps, each with a check, for this goal. Don't do the work yet: ${g.condition}` } },
      ],
      "The user set a goal. Before acting I'll pin down the condition and get a survey and a draft plan from two sub-threads.",
      `**Outcome:** ${g.condition}\n**Evidence:** the finished result, plus a review that checks each part of the condition\n**Stop if:** something only you can provide is missing\n\nI started a **Survey** and a **Planner** sub-thread. I'll merge their reports into a plan.`,
    );
    return true;
  }
  if (from?.kind === "subthread_result") {
    if (subsRunning(t)) {
      streamReply(t, `${from.title} reported. Others are still working.`, `**${from.title}** is in. Waiting for the rest.`, [], (m) => endTurn(t, m, chain, byUser));
      return true;
    }
    const inProgress = g.plan.filter((s) => s.status === "in_progress");
    if (g.plan.length === 0) {
      toolRound(
        t,
        chain,
        byUser,
        [
          { name: "spawn_subthread", input: { title: "Draft: setup and tests", task: `Step 2 of the goal "${g.condition}": draft the setup and testing sections. Report the text and how you checked it.` } },
          { name: "spawn_subthread", input: { title: "Draft: contributing", task: `Step 3 of the goal "${g.condition}": draft the contributing and review sections. Report the text and how you checked it.` } },
          {
            name: "update_goal_plan",
            input: {
              steps: [
                step("Gather what exists", "done", "Survey: README, test script, PR template; setup and reviews missing"),
                step("Draft setup and testing", "in_progress", "Check: every command matches package.json", "#1"),
                step("Draft contributing and review", "in_progress", "Check: covers opening a PR and reviews", "#2"),
                step("Combine and review against the condition", "pending", "Check: all parts present, one page"),
              ],
            },
          },
        ],
        "Both reports are in. I'll merge them into a four-step plan and start the two independent drafts in parallel.",
        "Plan recorded. Steps 2 and 3 are independent, so two sub-threads are drafting them at the same time.",
      );
      return true;
    }
    if (inProgress.length === 2) {
      toolRound(
        t,
        chain,
        byUser,
        [
          { name: "spawn_subthread", input: { title: "Review", task: `Review the combined draft against the goal "${g.condition}". Report each check and whether it passed.` } },
          {
            name: "update_goal_plan",
            input: {
              steps: [
                g.plan[0],
                { ...g.plan[1], status: "done", note: "Drafted; commands checked against package.json" },
                { ...g.plan[2], status: "done", note: "Drafted; covers PRs and reviews" },
                step("Combine and review against the condition", "in_progress", "Check: all parts present, one page", "#1"),
              ],
            },
          },
        ],
        "Both drafts passed their checks. Next is the review step.",
        "Steps 2 and 3 are done. A **Review** sub-thread is checking the combined draft.",
      );
      return true;
    }
    if (inProgress.length === 1) {
      toolRound(
        t,
        chain,
        byUser,
        [{ name: "update_goal_plan", input: { steps: g.plan.map((s) => ({ ...s, status: "done", note: s.status === "in_progress" ? "Review: 3 of 3 checks pass" : s.note })) } }],
        "The review is back. Marking the last step done.",
        "All four steps are done: the drafts are combined and the review is finished.",
      );
      return true;
    }
  }
  if (last?.goal_note?.kind === "continue") {
    toolRound(
      t,
      chain,
      byUser,
      [{ name: "post_to_log", input: { text: "Goal evidence: final guide saved; review checks 3/3 passed." } }],
      "The evaluator wants the evidence in the conversation, not just my word. I'll quote it.",
      "Evidence that the goal holds:\n\n- **Result:** the combined guide, saved, about 640 words (one page).\n- **Sections:** setup, running tests, opening a PR, reviews: all present (review check 1).\n- **Accuracy:** every command matches the repo's scripts (review check 2).\n- **Length:** one page (review check 3).",
    );
    return true;
  }
  if (last?.goal_note?.kind === "budget") {
    streamReply(t, "Out of turns.", "Summary: done so far is in the plan above. Next step: finish the open steps.", [], (m) => endTurn(t, m, chain, byUser));
    return true;
  }
  if (last?.goal_note?.kind === "resume") {
    streamReply(t, "The user resumed the goal.", "Picking the goal back up from the plan above.", [], (m) => endTurn(t, m, chain, byUser));
    return true;
  }
  return false;
}
