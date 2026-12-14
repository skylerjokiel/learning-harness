// Mirrors of the Rust types in crates/harness-core. Keep in sync.

export type Role = "user" | "assistant";

export type Part = { type: "text"; text: string } | { type: "thinking"; text: string };

export interface Usage {
  input_tokens: number;
  output_tokens: number;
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
}

export interface Thread {
  id: string;
  title: string;
  created_at: string;
  updated_at: string;
  provider: string;
  model: string;
  system_prompt?: string;
  messages: Message[];
}

export interface ThreadSummary {
  id: string;
  title: string;
  updated_at: string;
  provider: string;
  model: string;
  message_count: number;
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
}

export const isAllowed = (s: Settings | null, model: string) =>
  !s || s.allowed_models.length === 0 || s.allowed_models.includes(model);

export type ChatEvent =
  | { type: "started"; thread_id: string; message_id: string; model: string }
  | { type: "text_delta"; thread_id: string; message_id: string; text: string }
  | { type: "thinking_delta"; thread_id: string; message_id: string; text: string }
  | { type: "notice"; thread_id: string; message_id: string; message: string }
  | { type: "finished"; thread_id: string; message: Message };
