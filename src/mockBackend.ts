// In-memory stand-in for the Rust core, used only when the UI runs in a plain
// browser. It fakes a streamed reply so the chat flow can be exercised.

import { isAllowed, type ChatEvent, type Message, type ProviderStatus, type Settings, type Thread } from "./types";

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
};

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

function fakeReply(thread: Thread, prompt: string) {
  const messageId = uid();
  const thinking = "The user is trying the harness in a browser, so this reply is canned.";
  const answer =
    `This is the **browser mock** of the Rust core, so no model was called.\n\n` +
    `Run \`npm run tauri dev\` to talk to ${thread.model} for real. You said:\n\n> ${prompt}`;
  emit({ type: "started", thread_id: thread.id, message_id: messageId, model: thread.model });
  const chunks = [
    ...thinking.match(/.{1,12}/g)!.map((t) => ({ kind: "thinking" as const, t })),
    ...answer.match(/[\s\S]{1,6}/g)!.map((t) => ({ kind: "text" as const, t })),
  ];
  let i = 0;
  let text = "";
  const finish = (error?: string) => {
    clearInterval(timer);
    running.delete(thread.id);
    const msg: Message = {
      id: messageId,
      role: "assistant",
      parts: [
        { type: "thinking", text: thinking },
        { type: "text", text: error ? text : answer },
      ],
      created_at: now(),
      provider: thread.provider,
      model: thread.model,
      stop_reason: error ? undefined : "end_turn",
      usage: error ? undefined : { input_tokens: 42, output_tokens: 64 },
      error,
    };
    thread.messages.push(msg);
    touch(thread);
    emit({ type: "finished", thread_id: thread.id, message: msg });
  };
  const timer = setInterval(() => {
    const c = chunks[i++];
    if (!c) return finish();
    if (c.kind === "text") text += c.t;
    emit({
      type: c.kind === "text" ? "text_delta" : "thinking_delta",
      thread_id: thread.id,
      message_id: messageId,
      text: c.t,
    });
  }, 25);
  running.set(thread.id, () => finish("Stopped."));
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
            })),
        );
      case "get_thread":
        return r(get(args.id));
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
        running.get(args.id)?.();
        threads.delete(args.id);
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
        if (t.messages.length === 0 && t.title === "New thread") t.title = text.split("\n")[0].slice(0, 48);
        t.messages.push({ id: uid(), role: "user", parts: [{ type: "text", text }], created_at: now() });
        const snapshot = touch(t);
        setTimeout(() => fakeReply(t, text), 50);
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
