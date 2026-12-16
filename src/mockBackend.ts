// In-memory stand-in for the Rust core, used only when the UI runs in a plain
// browser. It fakes streamed replies so the chat flow can be exercised,
// including threads working together. In a primary thread, mention
// "sub-thread" and the mock "model" starts two sub-threads that post to the
// family log and report back; mention another primary's title and it sends
// that thread a message. Threads in Auto mode get a canned routing decision
// (by keywords and length) before each turn, and a message with "decide"
// makes the mock call the decide tool.

import {
  isAllowed,
  type ChatEvent,
  type Message,
  type InboundKind,
  type LogEntry,
  type LogKind,
  type Part,
  type ProviderStatus,
  type RouteDecision,
  type Tier,
  type Settings,
  type Thread,
} from "./types";

const providers: ProviderStatus[] = [
  {
    id: "anthropic",
    display_name: "Claude (Anthropic)",
    default_model: "claude-opus-5-5",
    models: [
      { id: "claude-opus-5-5", display_name: "Claude Opus 5.5" },
      { id: "claude-sonnet-5-5", display_name: "Claude Sonnet 5.5" },
      { id: "claude-haiku-5-5", display_name: "Claude Haiku 5.5" },
      { id: "claude-fable-5-2", display_name: "Claude Fable 5.2" },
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
  decision: {
    backend: "model",
    decisions_model: "typesafe/jev-1.14",
    decisions_api: {},
    model: "claude-haiku-5-5",
    effort: "low",
    fast: { model: "claude-haiku-5-5", effort: "low" },
    balanced: { model: "claude-sonnet-5-5", effort: "medium" },
    smart: { model: "claude-opus-5-5", effort: "high" },
    auto_route_new_threads: true,
    decide_tool: true,
  },
};

/** The decision model's pick for the turn running in each Auto thread. */
const routes = new Map<string, RouteDecision>();

const NEAREST: Record<Tier, Tier[]> = {
  fast: ["balanced", "smart"],
  balanced: ["fast", "smart"],
  smart: ["balanced", "fast"],
};

/** Like the core's route(): a canned pick, kept inside the allowed models. */
function mockRoute(text: string): RouteDecision {
  const d = settings.decision;
  let tier: Tier = "balanced";
  let reason = "Everyday request; the balanced tier fits.";
  if (/design|architect|debug|prove|trade-?off|strategy|why does/i.test(text) || text.length > 400) {
    tier = "smart";
    reason = "Open-ended design question that needs careful reasoning.";
  } else if (text.length < 40 || /^(hi|hello|hey|thanks|thank you|ok)\b/i.test(text)) {
    tier = "fast";
    reason = "Short, simple message; a quick answer is enough.";
  }
  const jev = d.backend === "decisions_api";
  const confidence = jev ? (tier === "balanced" ? 0.64 : 0.88) : undefined;
  if (jev) reason = `Picked with ${tier === "balanced" ? 71 : 93}% probability.`;
  const want = d[tier];
  const model = isAllowed(settings, want.model)
    ? want.model
    : (NEAREST[tier].map((t) => d[t].model).find((m) => isAllowed(settings, m)) ?? settings.allowed_models[0]);
  return {
    tier,
    model,
    effort: want.effort,
    reason,
    wanted_model: model === want.model ? undefined : want.model,
    decided_by: jev ? `${d.decisions_model}-20261014` : d.model,
    confidence,
    usage: jev ? { input_tokens: 180, output_tokens: 1 } : { input_tokens: 310, output_tokens: 24 },
  };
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

/** Stream `thinking` then `text` as one assistant reply; calls `done` with the message. */
function streamReply(
  thread: Thread,
  thinking: string,
  text: string,
  extra: Part[],
  done: (msg: Message, stopped: boolean) => void,
) {
  const messageId = uid();
  const route = routes.get(thread.id);
  const model = route?.model ?? thread.model;
  emit({ type: "started", thread_id: thread.id, message_id: messageId, model, route });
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
      model,
      route,
      stop_reason: error ? undefined : extra.length ? "tool_use" : "end_turn",
      usage: error ? undefined : { input_tokens: 42, output_tokens: 64 },
      error,
    };
    done(msg, !!error);
  };
  const timer = setInterval(() => {
    const c = chunks[i++];
    if (!c) return finish();
    if (c.kind === "text") sent += c.t;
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
const textOf = (m?: Message) => m?.parts.map((p) => (p.type === "text" ? p.text : "")).join("") ?? "";

function log(primaryId: string, by: Thread, kind: LogKind, text: string) {
  const list = logs.get(primaryId) ?? [];
  const entry: LogEntry = {
    seq: list.length + 1,
    at: now(),
    thread_id: by.id,
    thread_title: by.title,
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
  routes.delete(thread.id);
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
  setTimeout(() => startTurn(target, chain, false), 150);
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
    case "decide":
      if (settings.decision.backend === "decisions_api" && Array.isArray(call.input.options) && call.input.depth !== "careful")
        return JSON.stringify({
          choice: call.input.options[0],
          confidence: 0.82,
          probabilities: Object.fromEntries(
            (call.input.options as string[]).map((o, i) => [o, i === 0 ? 0.87 : 0.13 / (call.input.options as string[]).length]),
          ),
          model: `${settings.decision.decisions_model}-20261014`,
          depth: "quick",
        });
      return JSON.stringify({
        choice: Array.isArray(call.input.options) ? call.input.options[0] : "yes",
        confidence: "medium",
        reason: "Canned by the browser mock: the first option is the safer default here.",
        model: settings.decision.model,
        depth: call.input.depth === "careful" ? "careful" : "quick",
      });
    case "post_to_log":
      log(family(thread), thread, "post", i.text);
      return `Posted as entry ${logs.get(family(thread))!.length}.`;
    case "spawn_subthread": {
      const sub: Thread = {
        id: uid(),
        title: i.title,
        created_at: now(),
        updated_at: now(),
        provider: thread.provider,
        model: thread.model,
        system_prompt: thread.system_prompt,
        parent_id: thread.id,
        auto_route: thread.auto_route,
        messages: [],
      };
      threads.set(sub.id, sub);
      log(thread.id, thread, "spawned", `Started "${sub.title}": ${i.task}`);
      const status = deliver(sub, [inbound(thread, "task", chain, i.task)]);
      return `Started sub-thread "${sub.title}" (thread_id ${sub.id}). ${status}`;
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
    thread.messages.push(msg);
    emit({ type: "message_added", thread_id: thread.id, message: msg });
    const results: Message = {
      id: uid(),
      role: "user",
      parts: parts.map((p) => {
        const call = p as Extract<Part, { type: "tool_call" }>;
        return { type: "tool_result", tool_call_id: call.id, name: call.name, content: runTool(thread, chain, call) };
      }),
      created_at: now(),
    };
    thread.messages.push(results);
    emit({ type: "message_added", thread_id: thread.id, message: results });
    streamReply(thread, "", closing, [], (final) => endTurn(thread, final, chain, byUser));
  });
}

/** Start a turn: in an Auto thread, ask the (mock) decision model first. */
function startTurn(thread: Thread, chain: string, byUser: boolean) {
  if (!thread.auto_route) return mockTurn(thread, chain, byUser);
  emit({ type: "routing", thread_id: thread.id });
  setTimeout(() => {
    routes.set(thread.id, mockRoute(textOf(thread.messages[thread.messages.length - 1])));
    mockTurn(thread, chain, byUser);
  }, 400);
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
      `Done. This is the browser mock, so the result is canned; in the real app ${thread.model} would work on: "${text}"`,
    );
  }
  if (from?.kind === "subthread_result") return done(`"${from.title}" reported back.`, `**${from.title}** finished:\n\n> ${text}`);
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
  if (settings.decision.decide_tool && /\bdecide\b/i.test(text)) {
    return toolRound(
      thread,
      chain,
      byUser,
      [
        {
          name: "decide",
          input: { question: text, options: ["Yes, go ahead", "No, hold off"], depth: "quick" },
        },
      ],
      "This is a judgment call. I'll ask the decision model rather than deliberate at length.",
      "The decision model says **yes, go ahead**. (Canned by the browser mock.)",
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
      "I started two sub-threads. Their results will arrive here, and you can follow along in the **Log**.",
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
              status: t.status,
              auto_route: t.auto_route,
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
          auto_route: settings.decision.auto_route_new_threads,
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
        t.auto_route = false;
        return r(touch(t));
      }
      case "set_thread_auto_route": {
        const t = get(args.id);
        t.auto_route = !!args.on;
        return r(touch(t));
      }
      case "set_system_prompt": {
        const t = get(args.id);
        t.system_prompt = args.prompt?.trim() || undefined;
        return r(touch(t));
      }
      case "send_message": {
        const t = get(args.threadId);
        const needs = t.auto_route ? settings.decision.model : t.model;
        if (!isAllowed(settings, needs)) throw `${needs} is not in the allowed models (change this in Settings)`;
        if (running.has(t.id)) throw "a reply is already being generated in this thread";
        const text = String(args.text).trim();
        if (t.messages.length === 0 && t.title === "New thread") t.title = text.split("\n")[0].slice(0, 48);
        t.messages.push({ id: uid(), role: "user", parts: [{ type: "text", text }], created_at: now() });
        const snapshot = touch(t);
        running.set(t.id, () => {});
        setTimeout(() => startTurn(t, uid(), true), 50);
        return r(snapshot);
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
