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
  /** Every input token the model read, cached or not: how full the context was. */
  input_tokens: number;
  output_tokens: number;
  /** Part of input_tokens written to the prompt cache. */
  cache_creation_input_tokens?: number;
  /** Part of input_tokens read from the prompt cache. */
  cache_read_input_tokens?: number;
}

/** What the request a model call sent held. Mirrors trace::RequestShape. */
export interface RequestShape {
  messages: number;
  user_messages: number;
  assistant_messages: number;
  tool_results: number;
  thinking_blocks: number;
  system_chars: number;
  tools: string[];
  body_bytes?: number;
  max_tokens?: number;
  thinking?: Record<string, unknown>;
  drop_mismatched_thinking?: boolean;
}

/** A tool call the harness handled. Mirrors trace::ToolRun. */
export interface ToolRun {
  tool_call_id: string;
  name: string;
  duration_ms: number;
  result_chars: number;
  is_error: boolean;
  not_run?: boolean;
}

/** How one model call went. Mirrors trace::RequestTrace. */
export interface RequestTrace {
  turn_id: string;
  round: number;
  requested_model: string;
  started_at: string;
  first_token_ms?: number;
  first_text_ms?: number;
  duration_ms: number;
  attempts: number;
  request: RequestShape;
  stream: { text_deltas: number; thinking_deltas: number; text_chars: number; thinking_chars: number };
  notices?: string[];
  tool_runs?: ToolRun[];
}

/** A rebuilt HTTP request, from the inspect_request command. */
export interface InspectedRequest {
  notes: string[];
  request: { method: string; url: string; headers: Record<string, string>; body: unknown };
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
  /** Set on a user message that ran a skill with a slash command. */
  skill?: SkillUse;
  /** The list of skills sent to the model with this message, when it changed. */
  skills_list?: string;
  /** The provider's own form of an assistant reply (its content blocks). */
  raw?: { provider: string; model: string; content: unknown };
  /** How the model call behind an assistant reply went. */
  trace?: RequestTrace;
  /** Set on a message the harness added to keep a goal going. */
  goal_note?: GoalNote;
}

// ----- goals (crates/harness-core/src/goal.rs) -----

export type GoalStatus = "active" | "paused" | "met" | "impossible" | "budget_limited";
export type StepStatus = "pending" | "in_progress" | "done" | "blocked";
export type Verdict = "met" | "not_met" | "impossible";
export type GoalAction = "pause" | "resume" | "clear";

export interface PlanStep {
  title: string;
  status: StepStatus;
  note?: string;
  /** The sub-thread working on the step. */
  thread_id?: string;
}

/** One evaluation of the goal's condition, after a turn. */
export interface GoalCheck {
  turn: number;
  verdict: Verdict;
  reason: string;
  at: string;
  model: string;
}

export interface Goal {
  id: string;
  condition: string;
  status: GoalStatus;
  /** Why the harness paused or stopped it. */
  status_reason?: string;
  plan: PlanStep[];
  started_at: string;
  ended_at?: string;
  turns: number;
  max_turns: number;
  idle_turns: number;
  from_message: number;
  checked_upto: number;
  checks: GoalCheck[];
}

export interface GoalNote {
  goal_id: string;
  kind: "continue" | "budget" | "resume";
}

export interface GoalSettings {
  max_turns: number;
  evaluator_model: string;
  max_wakeups_per_turn: number;
}

/** A skill as listed in the slash menu and in Settings. */
export interface SkillInfo {
  name: string;
  description: string;
  /** Compiled into the harness rather than saved by the user. */
  builtin: boolean;
  /** Other files in the skill's folder. */
  files?: string[];
}

export interface Skill extends SkillInfo {
  instructions: string;
}

/** The skill a message ran, with its instructions as they were then. */
export interface SkillUse {
  name: string;
  instructions: string;
}

/**
 * The slash command a message starts with: `/name` or `\name`, then a space
 * or the end. Mirrors `parse_command` in crates/harness-core/src/skills.rs.
 */
export function parseCommand(text: string): { prefix: string; name: string; rest: string } | null {
  const m = /^\s*([/\\])([A-Za-z0-9_-]+)(?=\s|$)([\s\S]*)$/.exec(text);
  return m ? { prefix: m[1], name: m[2], rest: m[3] } : null;
}

/** Parts of the message, if it carries only tool results. */
export const isToolResults = (m: Message) =>
  m.role === "user" && m.parts.length > 0 && m.parts.every((p) => p.type === "tool_result");

export interface Thread {
  id: string;
  /** Earlier reasoning that no longer matches is dropped instead of failing. */
  drop_mismatched_thinking?: boolean;
  title: string;
  created_at: string;
  updated_at: string;
  provider: string;
  model: string;
  system_prompt?: string;
  /** Set on a sub-thread: the primary thread it belongs to. */
  parent_id?: string;
  /** A sub-thread's number among its primary's sub-threads, from 1. */
  sub_number?: number;
  /** Set on the sub-threads one compare_models call started. */
  comparison?: string;
  /** One line the thread's model keeps up to date. */
  status?: string;
  /** The tools this thread offers its model, fixed at its first request. */
  tool_set?: ToolSet;
  /** The goal this thread works toward, set with /goal. */
  goal?: Goal;
  messages: Message[];
}

export interface ToolSpec {
  name: string;
  description: string;
  input_schema: Record<string, unknown>;
}

/** An MCP server's tool in a thread's tool set. */
export interface McpToolRef {
  /** The name the model sees: mcp__server__tool. */
  name: string;
  server: string;
  tool: string;
  read_only?: boolean;
}

export interface ToolSet {
  tools: ToolSpec[];
  mcp?: McpToolRef[];
}

/** `mcp__server__tool` split into its parts, or null for a built-in tool. */
export function mcpName(name: string): { server: string; tool: string } | null {
  const m = /^mcp__(.+?)__(.+)$/.exec(name);
  return m ? { server: m[1], tool: m[2] } : null;
}

export type McpTransport =
  | { transport: "stdio"; command: string; args?: string[]; env?: Record<string, string>; cwd?: string }
  | { transport: "http"; url: string; headers?: Record<string, string> };

/** When the user is asked before a server's tool runs. */
export type ApprovalMode = "ask" | "allow_read_only" | "allow_all";

export type McpServerConfig = {
  name: string;
  enabled: boolean;
  approval: ApprovalMode;
  /** Tools the user chose "Always allow" for. */
  always_allow?: string[];
} & McpTransport;

export type McpState = "disabled" | "idle" | "connected" | "failed";

export interface McpToolInfo {
  name: string;
  title?: string;
  description: string;
  read_only: boolean;
}

export interface McpServerStatus {
  name: string;
  state: McpState;
  error?: string;
  server_info?: { name: string; version?: string };
  protocol_version?: string;
  tools: McpToolInfo[];
}

/** A value the user fills in before adding an integration. */
export interface IntegrationField {
  key: string;
  label: string;
  placeholder?: string;
  folder: boolean;
  secret: boolean;
  help?: string;
}

/** A built-in integration: a well-known MCP server, added with one click. */
export interface Integration {
  id: string;
  title: string;
  description: string;
  /** The program it runs with (npx, uvx). */
  requires?: string;
  /** Whether that program is installed. */
  available: boolean;
  install_hint?: string;
  homepage: string;
  fields: IntegrationField[];
  default_on: boolean;
  template: McpServerConfig;
}

/** A tool call waiting for the user to allow it. */
export interface ApprovalRequest {
  thread_id: string;
  call_id: string;
  tool: string;
  server: string;
  server_tool: string;
  input: Record<string, unknown>;
  read_only: boolean;
}

export type ApprovalDecision = "allow_once" | "always_allow" | "deny";

export interface ThreadSummary {
  id: string;
  title: string;
  updated_at: string;
  provider: string;
  model: string;
  message_count: number;
  parent_id?: string;
  sub_number?: number;
  /** "Orchestrator" for a primary thread, "Sub-thread N" for a sub-thread. */
  role: string;
  status?: string;
  /** Start of the latest assistant reply. */
  last_reply?: string;
  /** The state of the thread's goal, if it has one. */
  goal_status?: GoalStatus;
}

export type LogKind = "post" | "spawned" | "result" | "ask" | "status";

/** An entry in the log a primary thread shares with its sub-threads. */
export interface LogEntry {
  seq: number;
  at: string;
  thread_id: string;
  thread_title: string;
  /** The writer's role when it wrote; missing in older entries. */
  thread_role?: string;
  kind: LogKind;
  text: string;
}

export interface ModelInfo {
  id: string;
  display_name: string;
  context_window?: number;
  max_output_tokens?: number;
  /** US dollars per million tokens. */
  pricing?: { input: number; output: number; cache_write: number; cache_read: number };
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
  /** Give threads the inspection tools (run data of any thread, compare_models). */
  inspect_tools: boolean;
  /** How many times threads may wake each other per message from the user. */
  max_wakeups_per_chain: number;
  /** MCP servers whose tools models may use. */
  mcp_servers?: McpServerConfig[];
  /** Set once the default integrations were added. */
  integrations_seeded?: boolean;
  /** How /goal runs. */
  goal?: GoalSettings;
}

export const isAllowed = (s: Settings | null, model: string) =>
  !s || s.allowed_models.length === 0 || s.allowed_models.includes(model);

export type ChatEvent =
  | { type: "started"; thread_id: string; message_id: string; model: string }
  | { type: "text_delta"; thread_id: string; message_id: string; text: string }
  | { type: "thinking_delta"; thread_id: string; message_id: string; text: string }
  | { type: "notice"; thread_id: string; message_id: string; message: string }
  | { type: "message_added"; thread_id: string; message: Message }
  | { type: "tool_started"; thread_id: string; call_id: string; name: string }
  | { type: "approval_requested"; request: ApprovalRequest }
  | { type: "approval_resolved"; thread_id: string; call_id: string; decision: ApprovalDecision }
  | { type: "log_appended"; primary_id: string; entry: LogEntry }
  | { type: "finished"; thread_id: string; message: Message }
  | { type: "goal_updated"; thread_id: string; goal: Goal | null };

/** A global search result. Mirrors search::SearchHit. */
export interface SearchHit {
  thread_id: string;
  thread_title: string;
  role: string;
  parent_id?: string;
  /** Unset for a match in the thread's title. */
  message_id?: string;
  message_role?: "user" | "assistant";
  snippet: string;
  matches: number;
  updated_at: string;
}
