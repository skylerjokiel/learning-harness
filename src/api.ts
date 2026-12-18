// Bridge to the Rust core. Inside Tauri this calls the commands defined in
// src-tauri/src/lib.rs; in a plain browser (`npm run dev`) it falls back to an
// in-memory mock so the UI can be worked on without the desktop shell.

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type {
  ApprovalDecision,
  ApprovalRequest,
  ChatEvent,
  InspectedRequest,
  Integration,
  LogEntry,
  McpServerConfig,
  McpServerStatus,
  ProviderSettings,
  ProviderStatus,
  SearchHit,
  Settings,
  Skill,
  SkillInfo,
  GoalAction,
  Thread,
  ThreadSummary,
} from "./types";
import { mockBackend } from "./mockBackend";

const inTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  return inTauri ? invoke<T>(cmd, args) : mockBackend.invoke<T>(cmd, args);
}

export const api = {
  isMock: !inTauri,
  listProviders: () => call<ProviderStatus[]>("list_providers"),
  /** Calls the provider to check a key (unsaved values allowed). null when it works, else why not. */
  checkProviderKey: (providerId: string, settings: ProviderSettings) =>
    call<string | null>("check_provider_key", { providerId, settings }),
  getSettings: () => call<Settings>("get_settings"),
  updateSettings: (settings: Settings) => call<Settings>("update_settings", { settings }),
  /** Each MCP server's state and tools; with connect, connects first. */
  mcpStatus: (connect: boolean) => call<McpServerStatus[]>("mcp_status", { connect }),
  reconnectMcp: (name: string) => call<McpServerStatus[]>("reconnect_mcp", { name }),
  /** Connect to a server without saving it, list its tools, disconnect. */
  testMcpServer: (config: McpServerConfig) => call<McpServerStatus>("test_mcp_server", { config }),
  listIntegrations: () => call<Integration[]>("list_integrations"),
  integrationConfig: (id: string, values: Record<string, string>) =>
    call<McpServerConfig>("integration_config", { id, values }),
  pendingApprovals: () => call<ApprovalRequest[]>("pending_approvals"),
  resolveApproval: (callId: string, decision: ApprovalDecision) =>
    call<void>("resolve_approval", { callId, decision }),
  listThreads: () => call<ThreadSummary[]>("list_threads"),
  getThread: (id: string) => call<Thread>("get_thread", { id }),
  /** Find text in every thread's title and messages. */
  searchThreads: (query: string, limit?: number) => call<SearchHit[]>("search_threads", { query, limit }),
  getLog: (primaryId: string) => call<LogEntry[]>("get_log", { primaryId }),
  listSkills: () => call<SkillInfo[]>("list_skills"),
  getSkill: (name: string) => call<Skill>("get_skill", { name }),
  saveSkill: (name: string, description: string, instructions: string) =>
    call<Skill>("save_skill", { name, description, instructions }),
  deleteSkill: (name: string) => call<void>("delete_skill", { name }),
  skillsDir: () => call<string>("skills_dir"),
  createThread: () => call<Thread>("create_thread"),
  deleteThread: (id: string) => call<void>("delete_thread", { id }),
  renameThread: (id: string, title: string) => call<Thread>("rename_thread", { id, title }),
  setThreadModel: (id: string, provider: string, model: string) =>
    call<Thread>("set_thread_model", { id, provider, model }),
  setSystemPrompt: (id: string, prompt: string | null) =>
    call<Thread>("set_system_prompt", { id, prompt }),
  sendMessage: (threadId: string, text: string) =>
    call<Thread>("send_message", { threadId, text }),
  /** Pause, resume or clear a thread's goal. */
  goalAction: (threadId: string, action: GoalAction) => call<Thread>("goal_action", { threadId, action }),
  inspectRequest: (threadId: string, messageId: string) =>
    call<InspectedRequest>("inspect_request", { threadId, messageId }),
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
