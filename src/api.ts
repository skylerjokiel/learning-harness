// Bridge to the Rust core. Inside Tauri this calls the commands defined in
// src-tauri/src/lib.rs; in a plain browser (`npm run dev`) it falls back to an
// in-memory mock so the UI can be worked on without the desktop shell.

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { ChatEvent, LogEntry, ProviderStatus, Settings, Thread, ThreadSummary } from "./types";
import { mockBackend } from "./mockBackend";

const inTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  return inTauri ? invoke<T>(cmd, args) : mockBackend.invoke<T>(cmd, args);
}

export const api = {
  isMock: !inTauri,
  listProviders: () => call<ProviderStatus[]>("list_providers"),
  getSettings: () => call<Settings>("get_settings"),
  updateSettings: (settings: Settings) => call<Settings>("update_settings", { settings }),
  listThreads: () => call<ThreadSummary[]>("list_threads"),
  getThread: (id: string) => call<Thread>("get_thread", { id }),
  getLog: (primaryId: string) => call<LogEntry[]>("get_log", { primaryId }),
  createThread: () => call<Thread>("create_thread"),
  deleteThread: (id: string) => call<void>("delete_thread", { id }),
  renameThread: (id: string, title: string) => call<Thread>("rename_thread", { id, title }),
  setThreadModel: (id: string, provider: string, model: string) =>
    call<Thread>("set_thread_model", { id, provider, model }),
  setThreadAutoRoute: (id: string, on: boolean) => call<Thread>("set_thread_auto_route", { id, on }),
  setSystemPrompt: (id: string, prompt: string | null) =>
    call<Thread>("set_system_prompt", { id, prompt }),
  sendMessage: (threadId: string, text: string) =>
    call<Thread>("send_message", { threadId, text }),
  stopGeneration: (threadId: string) => call<boolean>("stop_generation", { threadId }),

  /** Subscribe to streaming events. Returns an unsubscribe function. */
  onChatEvent(handler: (e: ChatEvent) => void): () => void {
    if (!inTauri) return mockBackend.onChatEvent(handler);
    let unlisten: (() => void) | null = null;
    let cancelled = false;
    listen<ChatEvent>("chat-event", (e) => handler(e.payload)).then((u) => {
      if (cancelled) u();
      else unlisten = u;
    });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  },
};
