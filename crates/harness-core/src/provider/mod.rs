//! Model providers.
//!
//! A provider turns a provider-neutral [`ChatRequest`] into a stream of
//! [`StreamEvent`]s. Everything provider-specific (wire format, auth, quirks)
//! lives behind the [`Provider`] trait, so the rest of the harness never sees
//! an Anthropic or OpenAI type.
//!
//! To add a provider (Codex, a local model, ...):
//! 1. create a module next to [`anthropic`] implementing [`Provider`];
//! 2. register it in [`ProviderRegistry::with_defaults`].

pub mod anthropic;
pub mod sse;

use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use futures::Stream;
use serde::{Deserialize, Serialize};

use crate::settings::ProviderSettings;
use crate::thread::{Message, Part, ProviderRaw, Usage};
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

    /// Check that the credentials in `settings` actually work, with a cheap
    /// call that uses no tokens. `None` when they do; otherwise why not.
    /// Providers that can't check fall back to [`Self::check_configured`].
    async fn verify_key(&self, settings: &ProviderSettings) -> Option<String> {
        self.check_configured(settings)
    }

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
