// Mirrors of the Rust types in crates/harness-core. Keep in sync.

export type Role = "user" | "assistant";

export type Part =
  | { type: "text"; text: string }
  | { type: "thinking"; text: string }
  | { type: "tool_call"; id: string; name: string; input: Record<string, unknown> }
  | { type: "tool_result"; tool_call_id: string; name: string; content: string; is_error?: boolean };

/** Why another thread put a message in this one. */
export type InboundKind = "message" | "task" | "subthread_result" | "ask";

/** The thread a message came from, as it was when it was sent. */
export interface ThreadRef {
  id: string;
  title: string;
  kind: InboundKind;
  /** The chain of automatic turns the message belongs to. */
  chain: string;
}

export interface Usage {
  input_tokens: number;
  output_tokens: number;
}

/** How hard a model thinks: speed and cost versus depth. */
export type Effort = "low" | "medium" | "high" | "xhigh" | "max";
export const EFFORTS: Effort[] = ["low", "medium", "high", "xhigh", "max"];

/** How capable (and costly) a model a turn needs. */
export type Tier = "fast" | "balanced" | "smart";
export const TIERS: Tier[] = ["fast", "balanced", "smart"];

/** Why a reply in an Auto thread ran on the model it ran on. */
export interface RouteDecision {
  tier: Tier;
  /** The model the reply ran on. */
  model: string;
  effort: Effort;
  reason: string;
  /** The tier's own model, when it isn't allowed and another ran instead. */
  wanted_model?: string;
  /** The decision model; missing when it failed and the balanced tier ran. */
  decided_by?: string;
  /** 0 to 1, from dedicated decision models. */
  confidence?: number;
  usage?: Usage;
}

export interface TierTarget {
  model: string;
  effort: Effort;
}

/** Where decisions come from: a chat model asked for JSON, or a dedicated
 * decision model (such as Jev) through a Decisions API. */
export type DecisionBackend = "model" | "decisions_api";

export interface DecisionSettings {
  backend: DecisionBackend;
  /** Decision model on the Decisions API, e.g. typesafe/jev-1.14. */
  decisions_model: string;
  /** Key (falls back to $OPENROUTER_API_KEY) and endpoint (OpenRouter). */
  decisions_api: ProviderSettings;
  /** The chat model that decides, and the fallback for the Decisions API. */
  model: string;
  effort: Effort;
  fast: TierTarget;
  balanced: TierTarget;
  smart: TierTarget;
  /** New threads start in Auto mode. */
  auto_route_new_threads: boolean;
  /** Offer agents the decide tool. */
  decide_tool: boolean;
}

export interface Message {
  id: string;
  role: Role;
  parts: Part[];
  created_at: string;
  provider?: string;
  model?: string;
  stop_reason?: string;
  usage?: Usage;
  error?: string;
  /** Set on a message another thread sent here. */
  from_thread?: ThreadRef;
  /** Set on a reply in an Auto thread: the decision model's pick. */
  route?: RouteDecision;
}

/** Parts of the message, if it carries only tool results. */
export const isToolResults = (m: Message) =>
  m.role === "user" && m.parts.length > 0 && m.parts.every((p) => p.type === "tool_result");

export interface Thread {
  id: string;
  title: string;
  created_at: string;
  updated_at: string;
  provider: string;
  model: string;
  system_prompt?: string;
  /** Set on a sub-thread: the primary thread it belongs to. */
  parent_id?: string;
  /** One line the thread's model keeps up to date. */
  status?: string;
  /** Auto mode: the decision model picks the model for each turn. */
  auto_route?: boolean;
  messages: Message[];
}

export interface ThreadSummary {
  id: string;
  title: string;
  updated_at: string;
  provider: string;
  model: string;
  message_count: number;
  parent_id?: string;
  status?: string;
  auto_route?: boolean;
  /** Start of the latest assistant reply. */
  last_reply?: string;
}

export type LogKind = "post" | "spawned" | "result" | "ask" | "status";

/** An entry in the log a primary thread shares with its sub-threads. */
export interface LogEntry {
  seq: number;
  at: string;
  thread_id: string;
  thread_title: string;
  kind: LogKind;
  text: string;
}

export interface ModelInfo {
  id: string;
  display_name: string;
}

export interface ProviderStatus {
  id: string;
  display_name: string;
  default_model: string;
  models: ModelInfo[];
  api_key_env?: string;
  /** null when the provider is ready to use. */
  problem: string | null;
}

export interface ProviderSettings {
  api_key?: string;
  base_url?: string;
}

export interface Settings {
  default_provider: string;
  default_model: string;
  default_system_prompt?: string;
  providers: Record<string, ProviderSettings>;
  /** Models that may be called. Empty means all. */
  allowed_models: string[];
  /** Give threads the coordination tools (status board, sub-threads, log). */
  thread_tools: boolean;
  /** How many times threads may wake each other per message from the user. */
  max_wakeups_per_chain: number;
  /** The decision model: routing for Auto threads and the decide tool. */
  decision: DecisionSettings;
}

export const isAllowed = (s: Settings | null, model: string) =>
  !s || s.allowed_models.length === 0 || s.allowed_models.includes(model);

export type ChatEvent =
  | { type: "routing"; thread_id: string }
  | { type: "started"; thread_id: string; message_id: string; model: string; route?: RouteDecision }
  | { type: "text_delta"; thread_id: string; message_id: string; text: string }
  | { type: "thinking_delta"; thread_id: string; message_id: string; text: string }
  | { type: "notice"; thread_id: string; message_id: string; message: string }
  | { type: "message_added"; thread_id: string; message: Message }
  | { type: "log_appended"; primary_id: string; entry: LogEntry }
  | { type: "finished"; thread_id: string; message: Message };
