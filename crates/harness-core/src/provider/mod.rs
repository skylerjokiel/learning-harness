//! Model providers.
//!
//! A provider turns a provider-neutral [`ChatRequest`] into a stream of
//! [`StreamEvent`]s. Everything provider-specific (wire format, auth, quirks)
//! lives behind the [`Provider`] trait, so the rest of the harness never sees
//! an Anthropic or OpenAI type.
//!
//! Built in: Claude ([`anthropic`], Messages API), OpenAI ([`openai`],
//! Responses API) and Gemini ([`gemini`], `generateContent`). All three talk
//! raw HTTP and parse the Server-Sent Events stream themselves, so the wire
//! format of each is right there to read.
//!
//! To add a provider (a local model, ...):
//! 1. create a module next to [`anthropic`] implementing [`Provider`];
//! 2. register it in [`ProviderRegistry::with_defaults`].

pub mod anthropic;
pub mod gemini;
pub mod openai;
pub mod sse;

use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use futures::Stream;
use serde::{Deserialize, Serialize};

use crate::settings::ProviderSettings;
use crate::thread::{InboundKind, Message, Part, ProviderRaw, ThreadRef, Usage};
use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub display_name: String,
    /// Most input tokens one request can hold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Most output tokens one reply can have.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    /// List prices, for the inspector's cost estimates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<Pricing>,
}

/// US dollars per million tokens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pricing {
    pub input: f64,
    pub output: f64,
    pub cache_write: f64,
    pub cache_read: f64,
}

/// Static description of a provider, for the GUI's pickers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderInfo {
    pub id: String,
    pub display_name: String,
    pub default_model: String,
    pub models: Vec<ModelInfo>,
    /// Name of the environment variable the provider reads its key from, if any.
    pub api_key_env: Option<String>,
    /// Endpoint used when the settings don't override it.
    pub default_base_url: String,
}

/// A tool the model may call. The harness runs it and sends the result back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema for the tool's input object.
    pub input_schema: serde_json::Value,
}

/// What the harness asks a provider for: one assistant turn given the history.
#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub model: String,
    pub system: Option<String>,
    /// Full history, oldest first, ending with the newest user message (or
    /// tool results).
    pub messages: Vec<Message>,
    /// Tools offered to the model. Empty means none.
    pub tools: Vec<ToolSpec>,
    /// Drop earlier reasoning the provider can no longer verify (because
    /// something before it changed) instead of failing. See
    /// [`crate::Error::is_thinking_binding_mismatch`].
    pub drop_mismatched_thinking: bool,
}

/// The finished assistant turn, returned as the last event of a stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Completion {
    /// Model that actually answered (may differ from the requested one, e.g.
    /// after a server-side fallback).
    pub model: String,
    pub parts: Vec<Part>,
    pub raw: Option<ProviderRaw>,
    /// `"tool_use"` when the model is waiting for the results of the
    /// [`Part::ToolCall`]s in `parts`.
    pub stop_reason: Option<String>,
    pub usage: Usage,
    /// If set, the turn did not produce a usable answer (e.g. a refusal). The
    /// message is kept for display but not replayed to the model.
    pub error: Option<String>,
}

/// Incremental output of a provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    TextDelta {
        text: String,
    },
    ThinkingDelta {
        text: String,
    },
    /// Something worth surfacing that is not part of the answer, such as a
    /// switch to a fallback model.
    Notice {
        message: String,
    },
    Completed {
        completion: Completion,
    },
}

pub type EventStream = Pin<Box<dyn Stream<Item = Result<StreamEvent>> + Send>>;

#[async_trait]
pub trait Provider: Send + Sync {
    fn info(&self) -> ProviderInfo;

    /// `None` when the provider is ready to use; otherwise a human-readable
    /// reason (usually a missing API key).
    fn check_configured(&self, settings: &ProviderSettings) -> Option<String>;

    /// Start generating one assistant turn. The returned stream ends with a
    /// [`StreamEvent::Completed`] on success, or an `Err` item on failure.
    async fn stream(
        &self,
        settings: &ProviderSettings,
        request: ChatRequest,
    ) -> Result<EventStream>;

    /// The HTTP request [`Self::stream`] would send for `request`, as JSON
    /// (`method`, `url`, `headers` without secrets, `body`), so a person can
    /// see exactly what the model is given. `None` if the provider can't say.
    fn request_preview(
        &self,
        _settings: &ProviderSettings,
        _request: &ChatRequest,
    ) -> Option<serde_json::Value> {
        None
    }
}

/// Providers by id.
#[derive(Clone, Default)]
pub struct ProviderRegistry {
    providers: BTreeMap<String, Arc<dyn Provider>>,
}

impl ProviderRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registry with every built-in provider.
    pub fn with_defaults() -> Self {
        let mut r = Self::new();
        r.register(Arc::new(anthropic::AnthropicProvider::new()));
        r.register(Arc::new(openai::OpenAiProvider::new()));
        r.register(Arc::new(gemini::GeminiProvider::new()));
        r
    }

    pub fn register(&mut self, provider: Arc<dyn Provider>) {
        self.providers.insert(provider.info().id, provider);
    }

    pub fn get(&self, id: &str) -> Result<Arc<dyn Provider>> {
        self.providers
            .get(id)
            .cloned()
            .ok_or_else(|| Error::UnknownProvider(id.to_string()))
    }

    pub fn infos(&self) -> Vec<ProviderInfo> {
        self.providers.values().map(|p| p.info()).collect()
    }
}

// ----- helpers the providers share ---------------------------------------------

fn non_empty(s: Option<String>) -> Option<String> {
    s.filter(|v| !v.trim().is_empty())
}

/// The API key from the settings, else from the first of `envs` that is set.
pub(crate) fn api_key(settings: &ProviderSettings, envs: &[&str]) -> Option<String> {
    non_empty(settings.api_key.clone())
        .or_else(|| envs.iter().find_map(|e| non_empty(std::env::var(e).ok())))
}

/// The endpoint from the settings, else from `env`, else `default`, without
/// a trailing slash.
pub(crate) fn base_url(settings: &ProviderSettings, env: &str, default: &str) -> String {
    non_empty(settings.base_url.clone())
        .or_else(|| non_empty(std::env::var(env).ok()))
        .unwrap_or_else(|| default.to_string())
        .trim_end_matches('/')
        .to_string()
}

/// The "not configured" reason for a provider with no key.
pub(crate) fn missing_key(env: &str) -> String {
    format!("no API key: add one in Settings or set the {env} environment variable")
}

/// An HTTP error response as an [`Error::Api`]. All three APIs put a readable
/// message at `error.message`.
pub(crate) fn api_error(status: u16, body: &str) -> Error {
    let message = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
        .unwrap_or_else(|| {
            if body.is_empty() {
                "no response body".into()
            } else {
                body.to_string()
            }
        });
    Error::Api { status, message }
}

/// The text of a user-role message as a model should read it: a message from
/// another thread gets a header saying where it came from.
pub(crate) fn user_text(msg: &Message, text: &str) -> String {
    match &msg.from_thread {
        Some(from) => inbound_text(from, text),
        None => text.to_string(),
    }
}

/// How a message from another thread reads to the model.
pub fn inbound_text(from: &ThreadRef, text: &str) -> String {
    let (title, id) = (&from.title, &from.id);
    let header = match from.kind {
        InboundKind::Message => format!(
            "[Message from the primary thread \"{title}\" (thread_id {id}). It was not \
             written by your user. To answer, call send_to_primary with that thread_id.]"
        ),
        InboundKind::Task => format!(
            "[Task from your primary thread \"{title}\". You are a sub-thread: do the task \
             and end with the result. Your final reply goes back to the primary \
             automatically. Use post_to_log to share progress with the other sub-threads, \
             read_log to see theirs, and ask_primary if you need anything from outside \
             this family.]"
        ),
        InboundKind::SubthreadResult => {
            format!("[Your sub-thread \"{title}\" (thread_id {id}) finished a turn. Its reply:]")
        }
        InboundKind::Ask => format!("[Your sub-thread \"{title}\" (thread_id {id}) asks:]"),
    };
    format!("{header}\n\n{text}")
}
