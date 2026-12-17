//! Search across every thread: titles and the text of messages. Used by the
//! app's global search (Cmd/Ctrl+K).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::thread::{Part, Thread};

/// One place the query was found.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    pub thread_id: String,
    pub thread_title: String,
    /// "Orchestrator" or "Sub-thread N".
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// The message the text was found in; `None` for a match in the title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    /// "user" or "assistant" for a message hit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_role: Option<String>,
    /// The text around the first match, on one line.
    pub snippet: String,
    /// Matches in this message (or title).
    pub matches: usize,
    pub updated_at: DateTime<Utc>,
}

/// Most hits shown for one thread, so one long thread can't fill the list.
const HITS_PER_THREAD: usize = 3;
/// Characters of context kept before and after a match.
const BEFORE: usize = 40;
const AFTER: usize = 100;

/// Finds `query` (case-insensitive) in thread titles and message text.
/// Threads come most recently updated first; within a thread, a title match
/// comes first, then the newest messages.
pub fn search(threads: &[Thread], query: &str, limit: usize) -> Vec<SearchHit> {
    let needle = fold(query.trim());
    if needle.is_empty() {
        return Vec::new();
    }
    let mut sorted: Vec<&Thread> = threads.iter().collect();
    sorted.sort_by_key(|t| std::cmp::Reverse(t.updated_at));

    let mut hits = Vec::new();
    for t in sorted {
        let hit = |message_id: Option<String>, message_role: Option<String>, snippet, matches| SearchHit {
            thread_id: t.id.clone(),
            thread_title: t.title.clone(),
            role: t.role(),
            parent_id: t.parent_id.clone(),
            message_id,
            message_role,
            snippet,
            matches,
            updated_at: t.updated_at,
        };
        let mut found = 0;
        if let Some((snippet, n)) = find(&t.title, &needle) {
            hits.push(hit(None, None, snippet, n));
            found += 1;
        }
        for m in t.messages.iter().rev() {
            if found >= HITS_PER_THREAD || hits.len() >= limit {
                break;
            }
            let text: String = m
                .parts
                .iter()
                .filter_map(|p| match p {
                    Part::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            if let Some((snippet, n)) = find(&text, &needle) {
                let role = serde_json::to_value(m.role)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string));
                hits.push(hit(Some(m.id.clone()), role, snippet, n));
                found += 1;
            }
        }
        if hits.len() >= limit {
            hits.truncate(limit);
            break;
        }
    }
    hits
}

/// Lowercases char by char, keeping one char per char so positions line up.
fn fold(s: &str) -> Vec<char> {
    s.chars()
        .map(|c| c.to_lowercase().next().unwrap_or(c))
        .collect()
}

/// The snippet around the first match of `needle` in `text`, and how many
/// times it occurs.
fn find(text: &str, needle: &[char]) -> Option<(String, usize)> {
    let chars: Vec<char> = text.chars().collect();
    let hay = fold(text);
    if needle.len() > hay.len() {
        return None;
    }
    let mut first = None;
    let mut count = 0;
    let mut i = 0;
    while i + needle.len() <= hay.len() {
        if hay[i..i + needle.len()] == *needle {
            first.get_or_insert(i);
            count += 1;
            i += needle.len();
        } else {
            i += 1;
        }
    }
    let at = first?;
    let start = at.saturating_sub(BEFORE);
    let end = (at + needle.len() + AFTER).min(chars.len());
    let body: String = chars[start..end].iter().collect();
    let mut snippet = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if start > 0 {
        snippet.insert(0, '…');
    }
    if end < chars.len() {
        snippet.push('…');
    }
    Some((snippet, count))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thread::Message;

    #[test]
    fn finds_titles_and_messages_case_insensitively() {
        let mut a = Thread::new("anthropic", "m");
        a.title = "Plan the Trip".into();
        a.messages.push(Message::user("Where should the trip go?"));
        a.messages.push(Message::user("nothing here"));
        let mut b = Thread::new("anthropic", "m");
        b.messages.push(Message::user("A TRIP and a trip"));
        b.updated_at = a.updated_at + chrono::Duration::seconds(5);

        let hits = search(&[a.clone(), b.clone()], " trip ", 50);
        // Newest thread first; title before messages.
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].thread_id, b.id);
        assert_eq!(hits[0].matches, 2);
        assert_eq!(hits[0].message_role.as_deref(), Some("user"));
        assert_eq!(hits[1].thread_id, a.id);
        assert_eq!(hits[1].message_id, None);
        assert_eq!(hits[1].snippet, "Plan the Trip");
        assert_eq!(hits[2].message_id.as_deref(), Some(a.messages[0].id.as_str()));

        assert!(search(&[a.clone()], "  ", 50).is_empty());
        assert_eq!(search(&[a, b], "trip", 1).len(), 1);
    }

    #[test]
    fn snippets_are_trimmed_around_the_match() {
        let text = format!("{} needle {}", "a ".repeat(100), "b ".repeat(100));
        let (snippet, n) = find(&text, &fold("NEEDLE")).unwrap();
        assert_eq!(n, 1);
        assert!(snippet.starts_with('…') && snippet.ends_with('…'));
        assert!(snippet.contains("needle"));
        assert!(snippet.chars().count() < 160);
        assert!(find("short", &fold("missing")).is_none());
    }
}
