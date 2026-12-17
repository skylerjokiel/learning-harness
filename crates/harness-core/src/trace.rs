//! What the inspector shows about each model call.
//!
//! Every assistant message the harness saves carries a [`RequestTrace`]: when
//! the call started, how long the model took to start answering and to
//! finish, what the request held (how many messages, which tools, how big),
//! what streamed back, and the tools the harness ran on the reply. None of it
//! is sent to a model; it exists so a person can see how the harness and the
//! model worked through a turn.

use std::time::Instant;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::provider::ChatRequest;
use crate::thread::{Part, Role};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestTrace {
    /// The turn this call belongs to. A turn starts when a message (from the
    /// user or another thread) wakes the thread, and ends with a reply that
    /// calls no more tools.
    pub turn_id: String,
    /// 1 for the turn's first model call, 2 for the call after the first
    /// round of tool results, and so on.
    pub round: u32,
    /// The model the harness asked for. The message's `model` is the one that
    /// answered; they differ after a server-side fallback.
    pub requested_model: String,
    pub started_at: DateTime<Utc>,
    /// From sending the request to the first streamed token of any kind
    /// (reasoning or text).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_token_ms: Option<u64>,
    /// From sending the request to the first token of visible text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_text_ms: Option<u64>,
    /// From sending the request to the end of the reply (or its failure).
    pub duration_ms: u64,
    /// How many times the request was sent. 2 means the harness retried it,
    /// for example after the API refused earlier reasoning.
    pub attempts: u32,
    pub request: RequestShape,
    pub stream: StreamStats,
    /// Notices raised during the call, such as a switch to a fallback model.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notices: Vec<String>,
    /// The tools the harness ran (or refused to run) for this reply.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_runs: Vec<ToolRun>,
}

/// What the request sent to the provider held.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct RequestShape {
    /// Messages in the history sent, after failed replies were left out.
    pub messages: usize,
    pub user_messages: usize,
    pub assistant_messages: usize,
    /// Tool results among the user messages' parts.
    pub tool_results: usize,
    /// Reasoning blocks from earlier replies that were sent back.
    pub thinking_blocks: usize,
    /// Characters in the system prompt (0 when there is none).
    pub system_chars: usize,
    /// Names of the tools offered, in the order they were sent.
    pub tools: Vec<String>,
    /// Size of the JSON body sent, when the provider can say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_bytes: Option<usize>,
    /// Most output tokens the request allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    /// Reasoning settings sent, as the provider spells them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<serde_json::Value>,
    /// Earlier reasoning that no longer matched was dropped instead of failing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub drop_mismatched_thinking: bool,
}

impl RequestShape {
    /// Describe `request`. `body` is the provider's request body, if it can
    /// show one.
    pub fn of(request: &ChatRequest, body: Option<&serde_json::Value>) -> Self {
        let mut shape = Self {
            messages: request.messages.len(),
            system_chars: request.system.as_deref().map_or(0, |s| s.chars().count()),
            tools: request.tools.iter().map(|t| t.name.clone()).collect(),
            drop_mismatched_thinking: request.drop_mismatched_thinking,
            ..Self::default()
        };
        for m in &request.messages {
            match m.role {
                Role::User => shape.user_messages += 1,
                Role::Assistant => shape.assistant_messages += 1,
            }
            for p in &m.parts {
                match p {
                    Part::ToolResult { .. } => shape.tool_results += 1,
                    Part::Thinking { .. } => shape.thinking_blocks += 1,
                    _ => {}
                }
            }
        }
        if let Some(body) = body {
            shape.body_bytes = serde_json::to_vec(body).ok().map(|b| b.len());
            // Claude, OpenAI and Gemini each spell these differently.
            let gen = &body["generationConfig"];
            shape.max_tokens = body["max_tokens"]
                .as_u64()
                .or_else(|| body["max_output_tokens"].as_u64())
                .or_else(|| gen["maxOutputTokens"].as_u64());
            shape.thinking = [
                &body["thinking"],
                &body["reasoning"],
                &gen["thinkingConfig"],
            ]
            .into_iter()
            .find(|v| !v.is_null())
            .cloned();
        }
        shape
    }
}

/// What streamed back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct StreamStats {
    pub text_deltas: u32,
    pub thinking_deltas: u32,
    pub text_chars: usize,
    pub thinking_chars: usize,
}

/// One tool call the harness handled.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolRun {
    pub tool_call_id: String,
    pub name: String,
    /// How long the tool took. 0 when it was not run.
    pub duration_ms: u64,
    /// Characters in the result sent back to the model.
    pub result_chars: usize,
    pub is_error: bool,
    /// The harness did not run the tool (the turn was stopped, the reply was
    /// cut off, or the turn reached its tool-round limit).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub not_run: bool,
}

impl ToolRun {
    pub fn of(result: &Part, duration_ms: u64, not_run: bool) -> Option<Self> {
        match result {
            Part::ToolResult {
                tool_call_id,
                name,
                content,
                is_error,
            } => Some(Self {
                tool_call_id: tool_call_id.clone(),
                name: name.clone(),
                duration_ms,
                result_chars: content.chars().count(),
                is_error: *is_error,
                not_run,
            }),
            _ => None,
        }
    }
}

/// Collects timings while a model call streams.
pub(crate) struct Stopwatch {
    started: Instant,
    pub started_at: DateTime<Utc>,
    pub first_token_ms: Option<u64>,
    pub first_text_ms: Option<u64>,
    pub stream: StreamStats,
}

impl Stopwatch {
    pub fn start() -> Self {
        Self {
            started: Instant::now(),
            started_at: Utc::now(),
            first_token_ms: None,
            first_text_ms: None,
            stream: StreamStats::default(),
        }
    }

    pub fn elapsed_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    pub fn text(&mut self, text: &str) {
        let ms = self.elapsed_ms();
        self.first_token_ms.get_or_insert(ms);
        self.first_text_ms.get_or_insert(ms);
        self.stream.text_deltas += 1;
        self.stream.text_chars += text.chars().count();
    }

    pub fn thinking(&mut self, text: &str) {
        self.first_token_ms.get_or_insert(self.elapsed_ms());
        self.stream.thinking_deltas += 1;
        self.stream.thinking_chars += text.chars().count();
    }

    /// Start counting a new attempt's stream, keeping the overall clock.
    pub fn restart_stream(&mut self) {
        self.first_token_ms = None;
        self.first_text_ms = None;
        self.stream = StreamStats::default();
    }
}
