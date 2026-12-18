//! Conversation data model, shared by every provider.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::goal::{Goal, GoalNote, GoalStatus};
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
    /// Set on a user-role message the harness added to keep a goal going
    /// (see [`crate::goal`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_note: Option<GoalNote>,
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
            goal_note: None,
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
    /// A sub-thread's place among its primary's sub-threads, from 1, in the
    /// order they were started. Shown as "Sub-thread 1", "Sub-thread 2"...
    /// `None` for a primary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_number: Option<u32>,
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
    /// The goal this thread is working toward, set with `/goal`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<Goal>,
    /// Set on the sub-threads one `compare_models` call started: an id the
    /// runs of that comparison share. Their replies go back to the primary
    /// as the tool's result, not as messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comparison: Option<String>,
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
            sub_number: None,
            status: None,
            drop_mismatched_thinking: false,
            tool_set: None,
            goal: None,
            comparison: None,
            messages: Vec::new(),
        }
    }

    pub fn is_primary(&self) -> bool {
        self.parent_id.is_none()
    }

    /// The thread's role in its family: "Orchestrator" for a primary,
    /// "Sub-thread N" for a sub-thread.
    pub fn role(&self) -> String {
        role_label(self.parent_id.as_deref(), self.sub_number)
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
            sub_number: self.sub_number,
            role: self.role(),
            status: self.status.clone(),
            last_reply,
            goal_status: self.goal.as_ref().map(|g| g.status),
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
    pub sub_number: Option<u32>,
    /// "Orchestrator" or "Sub-thread N"; see [`Thread::role`].
    #[serde(default)]
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// The start of the latest assistant reply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reply: Option<String>,
    /// The state of the thread's goal, if it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_status: Option<GoalStatus>,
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

pub const ORCHESTRATOR: &str = "Orchestrator";

/// "Orchestrator" for a primary thread, "Sub-thread N" for a sub-thread
/// ("Sub-thread" if it has no number yet).
pub fn role_label(parent_id: Option<&str>, sub_number: Option<u32>) -> String {
    match (parent_id, sub_number) {
        (None, _) => ORCHESTRATOR.into(),
        (Some(_), Some(n)) => format!("Sub-thread {n}"),
        (Some(_), None) => "Sub-thread".into(),
    }
}

/// Longest automatic title, in characters.
pub const TITLE_MAX_CHARS: usize = 32;
/// Most words in an automatic title.
pub const TITLE_MAX_WORDS: usize = 6;

/// Openers that say nothing about the topic: greetings, fillers and polite
/// request phrasing. Matched case-insensitively at the start, repeatedly.
const FILLERS: &[&str] = &[
    "hi there",
    "hey there",
    "hello there",
    "hi",
    "hey",
    "hello",
    "yo",
    "ahh",
    "ah",
    "oh",
    "ok",
    "okay",
    "so",
    "um",
    "uh",
    "hmm",
    "well",
    "alright",
    "right",
    "cool",
    "great",
    "thanks",
    "please",
    "pls",
    "quick question",
    "can you",
    "could you",
    "would you",
    "will you",
    "can we",
    "could we",
    "should we",
    "let's",
    "lets",
    "let us",
    "i want you to",
    "i'd like you to",
    "i would like you to",
    "i need you to",
    "i want to",
    "i'd like to",
    "i would like to",
    "i need to",
    "help me",
    "go ahead and",
    "also",
    "now",
    "and",
    "then",
    "just",
];

/// Small words a title shouldn't end on.
const DANGLING: &[&str] = &[
    "a", "an", "the", "and", "or", "but", "to", "of", "for", "with", "in", "on", "at", "by",
    "from", "so", "that", "this", "my", "our", "your", "is", "are", "be", "it", "as", "into",
    "about", "bit",
];

/// A short, tidy title for a thread from the first message sent to it: the
/// first clause of its first line with greetings and request phrasing
/// ("hey, can you...") dropped, at most [`TITLE_MAX_WORDS`] words and
/// [`TITLE_MAX_CHARS`] characters, capitalised, without trailing
/// punctuation. Falls back to a plain cut of the first line when the clean-up
/// leaves nothing.
pub fn title_from(text: &str) -> String {
    let line = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    if line.is_empty() {
        return DEFAULT_TITLE.to_string();
    }
    let short = shorten(&first_clause(&strip_fillers(line)));
    if !short.is_empty() {
        return short;
    }
    let fallback = shorten(line);
    if fallback.is_empty() {
        DEFAULT_TITLE.to_string()
    } else {
        fallback
    }
}

/// Tidy a title someone chose (a model naming a sub-thread): keep its words,
/// but cap its length and capitalise it like an automatic title.
pub fn tidy_title(title: &str) -> String {
    let flat = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for w in flat.split(' ') {
        let next = if out.is_empty() {
            w.to_string()
        } else {
            format!("{out} {w}")
        };
        if next.chars().count() > TITLE_MAX_CHARS + 8 && !out.is_empty() {
            break;
        }
        out = next;
    }
    let out = out.trim_end_matches(|c: char| ",;:-–—".contains(c)).trim();
    capitalise(out)
}

fn strip_fillers(line: &str) -> String {
    let mut rest = line.trim().to_string();
    loop {
        let trimmed = rest
            .trim_start_matches(|c: char| c.is_whitespace() || ",.!;:-–—…".contains(c))
            .to_string();
        let lower = trimmed.to_lowercase();
        let hit = FILLERS.iter().find(|f| {
            lower.starts_with(*f)
                && lower[f.len()..]
                    .chars()
                    .next()
                    .is_none_or(|c| !c.is_alphanumeric() && c != '\'')
        });
        match hit {
            Some(f) => rest = trimmed[f.len()..].to_string(),
            None => return trimmed,
        }
    }
}

/// Up to the first sentence end, or a clause break when the line runs on.
fn first_clause(text: &str) -> String {
    let mut end = text.len();
    for (i, c) in text.char_indices() {
        if ".?!;\n".contains(c) && i > 0 {
            end = i;
            break;
        }
    }
    let s = &text[..end];
    // Run-on request: "fix X and add Y" -> "fix X".
    for sep in [
        " and then ",
        " and also ",
        " and add ",
        " and ",
        ", then ",
        " so that ",
        " because ",
        " but ",
    ] {
        if let Some(i) = s.to_lowercase().find(sep) {
            if s[..i].split_whitespace().count() >= 2 {
                return s[..i].to_string();
            }
        }
    }
    s.to_string()
}

fn shorten(text: &str) -> String {
    let mut words: Vec<&str> = Vec::new();
    let mut len = 0;
    for w in text.split_whitespace() {
        let add = w.chars().count() + usize::from(!words.is_empty());
        if words.len() == TITLE_MAX_WORDS || (len + add > TITLE_MAX_CHARS && !words.is_empty()) {
            break;
        }
        words.push(w);
        len += add;
    }
    // A single word longer than the limit is cut.
    if words.len() == 1 && len > TITLE_MAX_CHARS {
        let cut: String = words[0].chars().take(TITLE_MAX_CHARS).collect();
        return capitalise(&cut);
    }
    while words.len() > 1 {
        let last = words[words.len() - 1]
            .trim_end_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase();
        if DANGLING.contains(&last.as_str()) {
            words.pop();
        } else {
            break;
        }
    }
    let joined = words.join(" ");
    let joined = joined.trim_end_matches(|c: char| ",.;:!?-–—…(\"'".contains(c));
    capitalise(joined.trim())
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles() {
        assert_eq!(title_from("\n  hello world \nmore"), "World");
        assert_eq!(title_from("   "), DEFAULT_TITLE);
        assert_eq!(title_from("hello"), "Hello");
        let long = "a".repeat(100);
        assert_eq!(title_from(&long).chars().count(), TITLE_MAX_CHARS);
        assert_eq!(
            title_from("ahh, let's title the threads a bit nicer/shorter and add a sub-naming"),
            "Title the threads"
        );
        assert_eq!(
            title_from("I don't get the log button what's it show?"),
            "I don't get the log button"
        );
        assert_eq!(
            title_from("Can you fix the Safari export button? It does nothing."),
            "Fix the Safari export button"
        );
        assert_eq!(
            title_from("hey there, write a haiku about autumn leaves falling slowly"),
            "Write a haiku about autumn"
        );
        assert_eq!(title_from("Plan a trip to Tokyo"), "Plan a trip to Tokyo");
    }

    #[test]
    fn tidy() {
        assert_eq!(tidy_title("research:  options"), "Research: options");
        assert!(tidy_title(&"word ".repeat(30)).chars().count() <= TITLE_MAX_CHARS + 8);
    }

    #[test]
    fn roles() {
        assert_eq!(role_label(None, None), "Orchestrator");
        assert_eq!(role_label(Some("p"), Some(2)), "Sub-thread 2");
        assert_eq!(role_label(Some("p"), None), "Sub-thread");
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
