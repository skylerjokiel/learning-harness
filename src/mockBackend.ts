// In-memory stand-in for the Rust core, used only when the UI runs in a plain
// browser. It fakes streamed replies so the chat flow can be exercised,
// including threads working together. In a primary thread, mention
// "sub-thread" and the mock "model" starts two sub-threads that post to the
// family log and report back; mention another primary's title and it sends
// that thread a message.

import createSkillMd from "../crates/harness-core/skills/create-skill/SKILL.md?raw";
import {
  isAllowed,
  parseCommand,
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
  type ProviderStatus,
  type Settings,
  type Thread,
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
  max_wakeups_per_chain: 5,
};

/** Front matter `description:` and the body of a SKILL.md. */
function parseSkillMd(name: string, md: string, builtin: boolean): Skill {
  const m = /^---\r?\n([\s\S]*?)\r?\n---\r?\n([\s\S]*)$/.exec(md);
  const desc = m ? /^description:\s*(.*)$/m.exec(m[1])?.[1] ?? "" : "";
  return { name, description: desc.replace(/^"|"$/g, ""), builtin, instructions: (m ? m[2] : md).trim() };
}

const builtinSkills: Skill[] = [parseSkillMd("create-skill", createSkillMd, true)];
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
const toolNames = (t: Thread) =>
  settings.thread_tools
    ? t.parent_id
      ? ["ask_primary", "post_to_log", "read_log", "set_status", "load_skill", "save_skill"]
      : ["list_threads", "read_thread", "send_to_primary", "spawn_subthread", "post_to_log", "read_log", "set_status", "load_skill", "save_skill"]
    : ["load_skill", "save_skill"];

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
  // A sub-thread reports back to its primary.
  const parent = thread.parent_id && threads.get(thread.parent_id);
  const text = last.error ? `(the turn failed: ${last.error})` : textOf(last);
  if (parent && text) {
    log(parent.id, thread, "result", text);
    if (!byUser) deliver(parent, [inbound(thread, "subthread_result", chain, text)]);
  }
  const pending = inbox.get(thread.id);
  inbox.delete(thread.id);
  if (pending?.length) deliver(thread, pending);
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
  if (used >= settings.max_wakeups_per_chain)
    return `It was not woken: this chain of automatic turns used its limit of ${settings.max_wakeups_per_chain} wake-ups. It will see the message the next time the user writes there.`;
  chains.set(chain, used + 1);
  running.set(target.id, () => {});
  setTimeout(() => mockTurn(target, chain, false), 150);
  return "It is working on it now.";
}

type Call = { name: string; input: Record<string, unknown> };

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
      log(thread.id, thread, "spawned", `Started ${roleOf(sub)} "${sub.title}": ${i.task}`);
      const status = deliver(sub, [inbound(thread, "task", chain, i.task)]);
      return `Started ${roleOf(sub)} "${sub.title}" (thread_id ${sub.id}). ${status}`;
    }
    case "save_skill": {
      const s = saveSkill(i.name, i.description, i.instructions);
      return `Saved the skill /${s.name}. The user can run it by typing /${s.name} at the start of a message.`;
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
            })),
        );
      case "get_thread":
        return r(get(args.id));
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
        const skill = cmd ? findSkill(cmd.name) : undefined;
        if (t.messages.length === 0 && t.title === "New thread") t.title = titleFrom(text);
        t.messages.push({
          id: uid(),
          role: "user",
          parts: [{ type: "text", text }],
          created_at: now(),
          skill: skill && { name: skill.name, instructions: skill.instructions },
        });
        const snapshot = touch(t);
        running.set(t.id, () => {});
        setTimeout(() => mockTurn(t, uid(), true), 50);
        return r(snapshot);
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
        return r("~/Library/Application Support/dev.simpleharness.app/skills");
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
