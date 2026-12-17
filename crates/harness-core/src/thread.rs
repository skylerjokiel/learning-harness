//! Conversation data model, shared by every provider.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::skills::SkillUse;
use crate::tools::ToolSet;
use crate::trace::RequestTrace;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

/// A provider-neutral piece of a message. This is what the GUI renders and
/// what a provider falls back to when it has to translate another provider's
/// message into its own format.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    Text {
        text: String,
    },
    /// Model reasoning (a summary of it, for Claude). Shown collapsed in the UI.
    Thinking {
        text: String,
    },
    /// The model asked the harness to run a tool (assistant messages).
    ToolCall {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    /// What a tool returned (user-role messages, as the APIs expect).
    ToolResult {
        tool_call_id: String,
        name: String,
        content: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        is_error: bool,
    },
}

/// The raw, provider-specific form of an assistant message, kept so it can be
/// sent back to the same provider byte-for-byte. Claude, for example, needs its
/// thinking blocks (with signatures) replayed unchanged on later turns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderRaw {
    pub provider: String,
    pub model: String,
    pub content: serde_json::Value,
}

/// Tokens a model call used, as the provider reported them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Usage {
    /// Every input token the model read, cached or not (the sum of the three
    /// kinds below plus the uncached rest). This is how full the context
    /// window was for the call.
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Part of `input_tokens` written to the prompt cache by this call.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cache_creation_input_tokens: u64,
    /// Part of `input_tokens` read from the prompt cache (billed at a fraction
    /// of the normal price).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cache_read_input_tokens: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub role: Role,
    pub parts: Vec<Part>,
    pub created_at: DateTime<Utc>,
    /// Which provider/model produced this message (assistant messages only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<ProviderRaw>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// Set when generation failed or was stopped partway; the text received so
    /// far is kept, but the message is not replayed to the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Set on a user-role message that another thread sent here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_thread: Option<ThreadRef>,
    /// Set on a user message that ran a skill with a slash command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<SkillUse>,
    /// The list of skills, sent with this message because it changed since
    /// the last one the thread saw. Kept in the history rather than in the
    /// tool list so earlier requests stay unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills_list: Option<String>,
    /// How the model call that produced this assistant message went: timing,
    /// what was sent, what streamed back, and the tools it ran. For the
    /// inspector; never sent to a model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<RequestTrace>,
}

/// Why another thread put a message in this one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboundKind {
    /// A primary thread messaged another primary (`send_to_primary`).
    Message,
    /// A primary gave a new sub-thread its task (`spawn_subthread`).
    Task,
    /// A sub-thread finished a turn its primary started; this is its reply.
    SubthreadResult,
    /// A sub-thread asked its primary for something (`ask_primary`).
    Ask,
}

/// Names the thread a message came from, as it was when it was sent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadRef {
    pub id: String,
    pub title: String,
    pub kind: InboundKind,
    /// The chain of automatic turns this message belongs to. Every chain
    /// starts with a message from the user and has a limited number of
    /// wake-ups (see [`crate::tools`]).
    pub chain: String,
}

impl Message {
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            role: Role::User,
            parts: vec![Part::Text { text: text.into() }],
            created_at: Utc::now(),
            provider: None,
            model: None,
            raw: None,
            stop_reason: None,
            usage: None,
            error: None,
            from_thread: None,
            skill: None,
            skills_list: None,
            trace: None,
        }
    }

    /// A user-role message carrying tool results.
    pub fn tool_results(results: Vec<Part>) -> Self {
        let mut m = Self::user("");
        m.parts = results;
        m
    }

    /// A message that another thread sent to this one.
    pub fn from_thread(text: impl Into<String>, from: ThreadRef) -> Self {
        let mut m = Self::user(text);
        m.from_thread = Some(from);
        m
    }

    pub fn tool_calls(&self) -> impl Iterator<Item = (&str, &str, &serde_json::Value)> {
        self.parts.iter().filter_map(|p| match p {
            Part::ToolCall { id, name, input } => Some((id.as_str(), name.as_str(), input)),
            _ => None,
        })
    }

    /// Concatenated visible text, ignoring thinking.
    pub fn text(&self) -> String {
        self.parts
            .iter()
            .filter_map(|p| match p {
                Part::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Thread {
    pub id: String,
    pub title: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// Provider and model this thread talks to. Each thread can use a
    /// different one; switching mid-thread is allowed.
    pub provider: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    /// The primary thread this sub-thread belongs to. `None` for a primary
    /// (top-level) thread. Sub-threads can't have sub-threads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// One line the thread's model keeps up to date with `set_status`, so
    /// other threads can see what it is doing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Set once the API refused this thread's earlier reasoning because
    /// something before it changed; from then on such reasoning is dropped
    /// instead of failing the request.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub drop_mismatched_thinking: bool,
    /// The tools this thread offers its model, fixed at its first request so
    /// every later request sends the same list (Claude's reasoning is bound
    /// to it, and prompt caching needs it). `None` until then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_set: Option<ToolSet>,
    pub messages: Vec<Message>,
}

pub const DEFAULT_TITLE: &str = "New thread";

impl Thread {
    pub fn new(provider: impl Into<String>, model: impl Into<String>) -> Self {
        let now = Utc::now();
        Self {
            id: Uuid::new_v4().to_string(),
            title: DEFAULT_TITLE.to_string(),
            created_at: now,
            updated_at: now,
            provider: provider.into(),
            model: model.into(),
            system_prompt: None,
            parent_id: None,
            status: None,
            drop_mismatched_thinking: false,
            tool_set: None,
            messages: Vec::new(),
        }
    }

    pub fn is_primary(&self) -> bool {
        self.parent_id.is_none()
    }

    /// The primary thread whose family this thread is in: itself, or its parent.
    pub fn primary_id(&self) -> &str {
        self.parent_id.as_deref().unwrap_or(&self.id)
    }

    pub fn summary(&self) -> ThreadSummary {
        let last_reply = self
            .messages
            .iter()
            .rev()
            .filter(|m| m.role == Role::Assistant && m.error.is_none())
            .map(|m| m.text())
            .find(|t| !t.trim().is_empty())
            .map(|t| excerpt(&t, 200));
        ThreadSummary {
            id: self.id.clone(),
            title: self.title.clone(),
            updated_at: self.updated_at,
            provider: self.provider.clone(),
            model: self.model.clone(),
            message_count: self.messages.len(),
            parent_id: self.parent_id.clone(),
            status: self.status.clone(),
            last_reply,
        }
    }

    /// Messages that should be sent to the model: everything except failed or
    /// stopped assistant replies.
    pub fn history(&self) -> impl Iterator<Item = &Message> {
        self.messages.iter().filter(|m| m.error.is_none())
    }
}

/// Lightweight listing entry for the sidebar.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadSummary {
    pub id: String,
    pub title: String,
    pub updated_at: DateTime<Utc>,
    pub provider: String,
    pub model: String,
    pub message_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// The start of the latest assistant reply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reply: Option<String>,
}

/// The first `max` characters of `text` on one line, with an ellipsis if cut.
pub fn excerpt(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        let cut: String = flat.chars().take(max).collect();
        format!("{}…", cut.trim_end())
    }
}

/// Title derived from the first user message: its first line, cut at ~48 chars.
pub fn title_from(text: &str) -> String {
    let line = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    if line.is_empty() {
        return DEFAULT_TITLE.to_string();
    }
    const MAX: usize = 48;
    if line.chars().count() <= MAX {
        line.to_string()
    } else {
        let cut: String = line.chars().take(MAX).collect();
        format!("{}…", cut.trim_end())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles() {
        assert_eq!(title_from("\n  hello world \nmore"), "hello world");
        assert_eq!(title_from("   "), DEFAULT_TITLE);
        let long = "a".repeat(100);
        let t = title_from(&long);
        assert!(t.ends_with('…'));
        assert_eq!(t.chars().count(), 49);
    }

    #[test]
    fn history_skips_failed() {
        let mut t = Thread::new("p", "m");
        t.messages.push(Message::user("hi"));
        let mut bad = Message::user("x");
        bad.role = Role::Assistant;
        bad.error = Some("boom".into());
        t.messages.push(bad);
        assert_eq!(t.history().count(), 1);
    }
}
