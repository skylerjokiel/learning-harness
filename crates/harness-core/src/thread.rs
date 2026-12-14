//! Conversation data model, shared by every provider.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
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
        }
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
            messages: Vec::new(),
        }
    }

    pub fn summary(&self) -> ThreadSummary {
        ThreadSummary {
            id: self.id.clone(),
            title: self.title.clone(),
            updated_at: self.updated_at,
            provider: self.provider.clone(),
            model: self.model.clone(),
            message_count: self.messages.len(),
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
