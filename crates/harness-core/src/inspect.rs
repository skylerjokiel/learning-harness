//! Inspection tools: let a model look at how the harness ran.
//!
//! The Inspector shows a person every model call a thread made. These tools
//! give a thread's model the same view, so the user can ask it questions
//! like "summarize what the other threads did", "why did you call that
//! tool?" or "which call used the most tokens?":
//!
//! * `inspect_threads`: every thread (primaries and sub-threads) with its run
//!   totals: turns, model calls, tokens, estimated cost, time, tool calls.
//! * `inspect_thread`: one thread's totals and its model calls one by one,
//!   optionally with the conversation.
//! * `inspect_call`: everything about one model call: the system prompt and
//!   tools it was sent, its reasoning, its reply, and the tools it ran.
//!
//! Primary threads also get `compare_models`, which runs one prompt in a
//! new sub-thread per model, waits for all of them, and returns the replies
//! side by side with their tokens, cost and timing. The sub-threads stay in
//! the sidebar so the runs can be opened and inspected like any other.
//!
//! The data comes from what the harness already saves on each message
//! ([`Message::usage`], [`Message::trace`]); nothing extra is recorded. A
//! call that is still running (such as the one asking) isn't saved yet, so
//! it doesn't show.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::harness::{ChatEvent, Emit, Harness};
use crate::log::LogKind;
use crate::provider::{ModelInfo, Pricing, ProviderInfo, ToolSpec};
use crate::thread::{excerpt, tidy_title, title_from, InboundKind, Message, Part, Role, Thread};
use crate::tools::{nonempty, transcript_line, CallContext};

pub const INSPECT_THREADS: &str = "inspect_threads";
pub const INSPECT_THREAD: &str = "inspect_thread";
pub const INSPECT_CALL: &str = "inspect_call";
pub const COMPARE_MODELS: &str = "compare_models";

/// Most models one `compare_models` call runs.
pub const MAX_COMPARE: usize = 4;
/// How long `compare_models` waits for its runs before stopping them.
pub const COMPARE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Most calls `inspect_thread` lists by default, and at most.
const CALLS_DEFAULT: usize = 20;
const CALLS_MAX: usize = 100;
/// Caps on the long texts the tools return, in characters.
const SYSTEM_MAX: usize = 4_000;
const LONG_TEXT_MAX: usize = 8_000;
const TOOL_RESULT_MAX: usize = 1_500;
const COMPARE_REPLY_MAX: usize = 6_000;

pub fn is_inspect_tool(name: &str) -> bool {
    matches!(
        name,
        INSPECT_THREADS | INSPECT_THREAD | INSPECT_CALL | COMPARE_MODELS
    )
}

fn spec(name: &str, description: &str, properties: Value, required: &[&str]) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        description: description.into(),
        input_schema: json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        }),
    }
}

/// The inspection tools for a primary thread or a sub-thread. Their
/// descriptions never change (a thread's tool list is fixed; see
/// [`crate::tools`]).
pub fn tool_specs(primary: bool) -> Vec<ToolSpec> {
    let thread_id = json!({
        "type": "string",
        "description": "A thread_id from inspect_threads, or part of a thread's title. Omit for this thread.",
    });
    let mut tools = vec![
        spec(
            INSPECT_THREADS,
            "Inspect the harness's run data: every thread in the app (top-level threads and \
             their sub-threads, including ones other than yours) with its totals: turns, model \
             calls, input and output tokens, estimated cost in USD at list prices, time spent \
             in model calls and tools, tool calls and failures. Use it to answer questions \
             about what threads did or cost, and to find a thread_id.",
            json!({}),
            &[],
        ),
        spec(
            INSPECT_THREAD,
            "Inspect one thread's run data: its totals, then its model calls one by one (turn, \
             round, model, tokens, cost, time to first token, duration, stop reason, tools \
             run, errors). Set transcript_last_n to also get its last messages as text. The \
             call that is running right now is not saved yet, so it does not show.",
            json!({
                "thread_id": thread_id,
                "last_n_calls": {
                    "type": "integer",
                    "description": format!("How many of the latest calls to list; {CALLS_DEFAULT} if omitted, at most {CALLS_MAX}."),
                },
                "transcript_last_n": {
                    "type": "integer",
                    "description": "Also return this many of the latest messages as plain text. 0 if omitted.",
                },
            }),
            &[],
        ),
        spec(
            INSPECT_CALL,
            "Inspect one model call in full: the message that started its turn, the system \
             prompt and tools it was sent, the request's shape and size, the model's reasoning \
             (as the provider returned it, often summarized), its reply, each tool it called \
             with the input and the result, and its tokens, cost and timing. Use it to explain \
             why a thread did something.",
            json!({
                "thread_id": thread_id,
                "call": {
                    "type": "integer",
                    "description": "The call's number from inspect_thread (1 is the thread's first). Omit for its latest saved call.",
                },
            }),
            &[],
        ),
    ];
    if primary {
        tools.push(spec(
            COMPARE_MODELS,
            "Run the same prompt on several models and compare them. Starts one sub-thread per \
             model with the prompt as its task, waits until all have answered (this can take a \
             few minutes), and returns each reply with its model calls, tools used, tokens, \
             estimated cost and time. The sub-threads keep their runs for inspect_thread and \
             the Inspector. Models must be allowed in Settings; the same model may appear more \
             than once to see how much its answers vary.",
            json!({
                "prompt": {
                    "type": "string",
                    "description": "The task every model gets, word for word. Make it self-contained: the sub-threads do not see this conversation.",
                },
                "models": {
                    "type": "array",
                    "items": {"type": "string"},
                    "minItems": 2,
                    "maxItems": MAX_COMPARE,
                    "description": "Model ids such as claude-haiku-5-5, or a unique part of a model's name such as \"haiku\".",
                },
                "title": {"type": "string", "description": "Short name for the comparison."},
            }),
            &["prompt", "models"],
        ));
    }
    tools
}

// ----- statistics --------------------------------------------------------------

/// A thread's run totals.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ThreadStats {
    pub messages: usize,
    /// Messages the user typed.
    pub user_messages: usize,
    /// Messages other threads sent (tasks, results, questions).
    pub thread_messages: usize,
    pub turns: usize,
    pub model_calls: usize,
    pub failed_calls: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub cache_read_tokens: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub cache_write_tokens: u64,
    /// The fullest context window of any call.
    pub peak_context_tokens: u64,
    /// At list prices. `None` when no call's model has known prices.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    pub model_seconds: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avg_first_token_ms: Option<u64>,
    pub tool_calls: usize,
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub tool_errors: usize,
    pub tool_seconds: f64,
    /// Calls per tool name.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub tools_used: BTreeMap<String, usize>,
    /// Calls per model that answered.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub models_used: BTreeMap<String, usize>,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

fn is_zero_usize(n: &usize) -> bool {
    *n == 0
}

/// Prices by model id, from every provider's model list.
pub fn price_list(providers: &[ProviderInfo]) -> HashMap<String, Pricing> {
    providers
        .iter()
        .flat_map(|p| p.models.iter())
        .filter_map(|m| m.pricing.clone().map(|p| (m.id.clone(), p)))
        .collect()
}

/// Estimated cost of one call, in USD.
pub fn call_cost(m: &Message, prices: &HashMap<String, Pricing>) -> Option<f64> {
    let usage = m.usage.as_ref()?;
    let model = m
        .model
        .as_deref()
        .or(m.trace.as_ref().map(|t| t.requested_model.as_str()))?;
    let p = prices.get(model)?;
    let plain = usage
        .input_tokens
        .saturating_sub(usage.cache_read_input_tokens + usage.cache_creation_input_tokens);
    Some(
        (plain as f64 * p.input
            + usage.cache_creation_input_tokens as f64 * p.cache_write
            + usage.cache_read_input_tokens as f64 * p.cache_read
            + usage.output_tokens as f64 * p.output)
            / 1_000_000.0,
    )
}

fn round_usd(x: f64) -> f64 {
    (x * 1_000_000.0).round() / 1_000_000.0
}

fn seconds(ms: u64) -> f64 {
    (ms as f64 / 100.0).round() / 10.0
}

/// Whether `m` is a model call (an assistant reply).
fn is_call(m: &Message) -> bool {
    m.role == Role::Assistant
}

fn is_tool_results(m: &Message) -> bool {
    m.role == Role::User
        && !m.parts.is_empty()
        && m.parts.iter().all(|p| matches!(p, Part::ToolResult { .. }))
}

impl ThreadStats {
    pub fn of(thread: &Thread, prices: &HashMap<String, Pricing>) -> Self {
        Self::of_messages(&thread.messages, prices)
    }

    pub fn of_messages(messages: &[Message], prices: &HashMap<String, Pricing>) -> Self {
        let mut s = Self {
            messages: messages.len(),
            ..Self::default()
        };
        let mut turns = HashSet::new();
        let mut cost = None::<f64>;
        let mut model_ms = 0u64;
        let mut tool_ms = 0u64;
        let mut first_tokens = Vec::new();
        for m in messages {
            if m.role == Role::User {
                if m.from_thread.is_some() {
                    s.thread_messages += 1;
                } else if !is_tool_results(m) {
                    s.user_messages += 1;
                }
                continue;
            }
            s.model_calls += 1;
            if m.error.is_some() {
                s.failed_calls += 1;
            }
            if let Some(model) = &m.model {
                *s.models_used.entry(model.clone()).or_default() += 1;
            }
            if let Some(u) = &m.usage {
                s.input_tokens += u.input_tokens;
                s.output_tokens += u.output_tokens;
                s.cache_read_tokens += u.cache_read_input_tokens;
                s.cache_write_tokens += u.cache_creation_input_tokens;
                s.peak_context_tokens = s.peak_context_tokens.max(u.input_tokens);
            }
            if let Some(c) = call_cost(m, prices) {
                *cost.get_or_insert(0.0) += c;
            }
            for (_, name, _) in m.tool_calls() {
                s.tool_calls += 1;
                *s.tools_used.entry(name.to_string()).or_default() += 1;
            }
            if let Some(t) = &m.trace {
                turns.insert(t.turn_id.clone());
                model_ms += t.duration_ms;
                first_tokens.extend(t.first_token_ms);
                for r in &t.tool_runs {
                    tool_ms += r.duration_ms;
                    if r.is_error {
                        s.tool_errors += 1;
                    }
                }
            } else {
                // Saved before traces existed: count each reply as its turn.
                turns.insert(m.id.clone());
            }
        }
        s.turns = turns.len();
        s.cost_usd = cost.map(round_usd);
        s.model_seconds = seconds(model_ms);
        s.tool_seconds = seconds(tool_ms);
        if !first_tokens.is_empty() {
            s.avg_first_token_ms =
                Some(first_tokens.iter().sum::<u64>() / first_tokens.len() as u64);
        }
        s
    }
}

/// The model calls of a thread, numbered from 1, with the turn each is in
/// (also from 1).
fn numbered_calls(thread: &Thread) -> Vec<(usize, usize, usize)> {
    let mut turn_of: HashMap<String, usize> = HashMap::new();
    let mut out = Vec::new();
    for (i, m) in thread.messages.iter().enumerate() {
        if !is_call(m) {
            continue;
        }
        let key = m
            .trace
            .as_ref()
            .map(|t| t.turn_id.clone())
            .unwrap_or_else(|| m.id.clone());
        let n = turn_of.len() + 1;
        let turn = *turn_of.entry(key).or_insert(n);
        out.push((out.len() + 1, turn, i));
    }
    out
}

/// The tool result answering `call_id`, in the message after `index`.
fn result_for<'a>(thread: &'a Thread, index: usize, call_id: &str) -> Option<&'a Part> {
    thread
        .messages
        .get(index + 1)?
        .parts
        .iter()
        .find(|p| matches!(p, Part::ToolResult { tool_call_id, .. } if tool_call_id == call_id))
}

fn reasoning(m: &Message) -> String {
    m.parts
        .iter()
        .filter_map(|p| match p {
            Part::Thinking { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The first `max` characters of `text`, keeping its lines.
fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        let cut: String = text.chars().take(max).collect();
        format!(
            "{}… [cut: {} characters in all]",
            cut.trim_end(),
            text.chars().count()
        )
    }
}

/// "Claude Haiku 5.5" -> "Haiku 5.5".
fn short_name(display: &str) -> &str {
    display.strip_prefix("Claude ").unwrap_or(display)
}

/// Find a model by id, or by a part of its id or name that only one model
/// has. Returns its provider's id and the model.
pub fn resolve_model(
    providers: &[ProviderInfo],
    query: &str,
) -> std::result::Result<(String, ModelInfo), String> {
    let q = query.trim().to_lowercase();
    let all = providers
        .iter()
        .flat_map(|p| p.models.iter().map(move |m| (p.id.clone(), m.clone())));
    if let Some(hit) = all.clone().find(|(_, m)| m.id.to_lowercase() == q) {
        return Ok(hit);
    }
    let hits: Vec<_> = all
        .clone()
        .filter(|(_, m)| {
            !q.is_empty()
                && (m.id.to_lowercase().contains(&q) || m.display_name.to_lowercase().contains(&q))
        })
        .collect();
    match hits.len() {
        1 => Ok(hits.into_iter().next().unwrap()),
        0 => Err(format!(
            "no model matches \"{query}\". Models: {}",
            all.map(|(_, m)| m.id).collect::<Vec<_>>().join(", ")
        )),
        _ => Err(format!(
            "\"{query}\" matches several models: {}",
            hits.into_iter()
                .map(|(_, m)| m.id)
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

// ----- the tools ---------------------------------------------------------------

impl Harness {
    pub(crate) async fn run_inspect(
        self: &Arc<Self>,
        cx: &CallContext<'_>,
        name: &str,
        input: &Value,
    ) -> std::result::Result<String, String> {
        match name {
            INSPECT_THREADS => self.tool_inspect_threads(cx),
            INSPECT_THREAD => self.tool_inspect_thread(cx, input),
            INSPECT_CALL => self.tool_inspect_call(cx, input),
            COMPARE_MODELS if cx.thread.is_primary() => self.tool_compare(cx, input).await,
            other => Err(format!("{other} is not available in this thread")),
        }
    }

    fn prices(&self) -> HashMap<String, Pricing> {
        price_list(&self.providers())
    }

    /// The thread `input.thread_id` names: an id, the start of one, or part
    /// of a title only one thread has. This thread when omitted.
    fn inspect_target(
        &self,
        cx: &CallContext<'_>,
        input: &Value,
    ) -> std::result::Result<Thread, String> {
        let Some(q) = input["thread_id"]
            .as_str()
            .map(str::trim)
            .filter(|q| !q.is_empty() && *q != "this")
        else {
            // Load afresh: the copy in the context may be older than the
            // latest saved call.
            return self.get_thread(&cx.thread.id).map_err(|e| e.to_string());
        };
        if let Ok(t) = self.get_thread(q) {
            return Ok(t);
        }
        let all = self.list_threads().map_err(|e| e.to_string())?;
        let lower = q.to_lowercase();
        let by_id: Vec<_> = all
            .iter()
            .filter(|t| q.len() >= 6 && t.id.starts_with(q))
            .collect();
        let hits = if by_id.is_empty() {
            all.iter()
                .filter(|t| t.title.to_lowercase().contains(&lower))
                .collect()
        } else {
            by_id
        };
        match hits.as_slice() {
            [one] => self.get_thread(&one.id).map_err(|e| e.to_string()),
            [] => Err(format!(
                "no thread matches \"{q}\"; call inspect_threads for the list"
            )),
            many => Err(format!(
                "\"{q}\" matches several threads: {}. Pass a thread_id.",
                many.iter()
                    .map(|t| format!("\"{}\" ({})", t.title, t.id))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }

    fn tool_inspect_threads(&self, cx: &CallContext<'_>) -> std::result::Result<String, String> {
        let prices = self.prices();
        let summaries = self.list_threads().map_err(|e| e.to_string())?;
        let mut total = ThreadStats::default();
        let mut total_cost = None::<f64>;
        let mut rows = Vec::new();
        for summary in &summaries {
            let Ok(t) = self.get_thread(&summary.id) else {
                continue;
            };
            let s = ThreadStats::of(&t, &prices);
            total.turns += s.turns;
            total.model_calls += s.model_calls;
            total.failed_calls += s.failed_calls;
            total.input_tokens += s.input_tokens;
            total.output_tokens += s.output_tokens;
            total.tool_calls += s.tool_calls;
            total.model_seconds += s.model_seconds;
            if let Some(c) = s.cost_usd {
                *total_cost.get_or_insert(0.0) += c;
            }
            let mut row = json!({
                "thread_id": t.id,
                "title": t.title,
                "role": t.role(),
                "model": t.model,
                "created_at": t.created_at,
                "updated_at": t.updated_at,
                "working": self.is_running(&t.id),
                "stats": {
                    "turns": s.turns,
                    "model_calls": s.model_calls,
                    "failed_calls": s.failed_calls,
                    "input_tokens": s.input_tokens,
                    "output_tokens": s.output_tokens,
                    "cost_usd": s.cost_usd,
                    "model_seconds": s.model_seconds,
                    "tool_calls": s.tool_calls,
                    "tool_errors": s.tool_errors,
                },
            });
            if let Some(p) = &t.parent_id {
                row["parent_id"] = json!(p);
            }
            if t.comparison.is_some() {
                row["compare_run"] = json!(true);
            }
            if let Some(st) = &t.status {
                row["status"] = json!(st);
            }
            if t.id == cx.thread.id {
                row["this_thread"] = json!(true);
            }
            rows.push(row);
        }
        Ok(json!({
            "threads": rows,
            "totals": {
                "threads": rows.len(),
                "turns": total.turns,
                "model_calls": total.model_calls,
                "failed_calls": total.failed_calls,
                "input_tokens": total.input_tokens,
                "output_tokens": total.output_tokens,
                "cost_usd": total_cost.map(round_usd),
                "model_seconds": (total.model_seconds * 10.0).round() / 10.0,
                "tool_calls": total.tool_calls,
            },
            "note": "cost_usd is an estimate at list prices.",
        })
        .to_string())
    }

    fn tool_inspect_thread(
        &self,
        cx: &CallContext<'_>,
        input: &Value,
    ) -> std::result::Result<String, String> {
        let t = self.inspect_target(cx, input)?;
        let prices = self.prices();
        let n = input["last_n_calls"]
            .as_u64()
            .map(|n| (n as usize).clamp(1, CALLS_MAX))
            .unwrap_or(CALLS_DEFAULT);
        let numbered = numbered_calls(&t);
        let start = numbered.len().saturating_sub(n);
        let calls: Vec<Value> = numbered[start..]
            .iter()
            .map(|&(call, turn, i)| {
                let m = &t.messages[i];
                let mut c = json!({
                    "call": call,
                    "turn": turn,
                    "at": m.created_at,
                    "model": m.model,
                    "stop_reason": m.stop_reason,
                });
                if let Some(u) = &m.usage {
                    c["input_tokens"] = json!(u.input_tokens);
                    c["output_tokens"] = json!(u.output_tokens);
                }
                if let Some(cost) = call_cost(m, &prices) {
                    c["cost_usd"] = json!(round_usd(cost));
                }
                if let Some(tr) = &m.trace {
                    c["round"] = json!(tr.round);
                    c["at"] = json!(tr.started_at);
                    if m.model.as_deref() != Some(tr.requested_model.as_str()) {
                        c["requested_model"] = json!(tr.requested_model);
                    }
                    c["first_token_ms"] = json!(tr.first_token_ms);
                    c["duration_ms"] = json!(tr.duration_ms);
                    c["reasoning_chars"] = json!(tr.stream.thinking_chars);
                    if tr.attempts > 1 {
                        c["attempts"] = json!(tr.attempts);
                    }
                    if !tr.notices.is_empty() {
                        c["notices"] = json!(tr.notices);
                    }
                    if !tr.tool_runs.is_empty() {
                        c["tools_run"] = Value::Array(
                            tr.tool_runs
                                .iter()
                                .map(|r| {
                                    let mut v = json!({"name": r.name, "ms": r.duration_ms});
                                    if r.is_error {
                                        v["error"] = json!(true);
                                    }
                                    if r.not_run {
                                        v["not_run"] = json!(true);
                                    }
                                    v
                                })
                                .collect(),
                        );
                    }
                }
                let text = m.text();
                if !text.trim().is_empty() {
                    c["reply_start"] = json!(excerpt(&text, 160));
                }
                if let Some(e) = &m.error {
                    c["error"] = json!(e);
                }
                c
            })
            .collect();
        let mut out = json!({
            "thread_id": t.id,
            "title": t.title,
            "role": t.role(),
            "model": t.model,
            "provider": t.provider,
            "working": self.is_running(&t.id),
            "has_system_prompt": t.system_prompt.is_some(),
            "tools_offered": t.tool_set.as_ref().map(|s| s.tools.len()).unwrap_or(0),
            "stats": ThreadStats::of(&t, &prices),
            "calls_shown": format!("{} of {}", calls.len(), numbered.len()),
            "calls": calls,
        });
        if let Some(p) = &t.parent_id {
            out["parent_id"] = json!(p);
        }
        if t.id == cx.thread.id {
            out["this_thread"] = json!(true);
        }
        let subs: Vec<Value> = self
            .list_threads()
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|s| s.parent_id.as_deref() == Some(t.id.as_str()))
            .map(|s| json!({"thread_id": s.id, "title": s.title, "role": s.role, "model": s.model}))
            .collect();
        if !subs.is_empty() {
            out["subthreads"] = Value::Array(subs);
        }
        let mut text = out.to_string();
        if let Some(k) = input["transcript_last_n"].as_u64().filter(|k| *k > 0) {
            let msgs: Vec<&Message> = t.messages.iter().collect();
            let from = msgs.len().saturating_sub(k.min(200) as usize);
            text.push_str(&format!("\n\nLast {} messages:\n", msgs.len() - from));
            for m in &msgs[from..] {
                text.push('\n');
                text.push_str(&transcript_line(m));
                if let Some(e) = &m.error {
                    text.push_str(&format!(" (failed: {e})"));
                }
            }
        }
        Ok(text)
    }

    fn tool_inspect_call(
        &self,
        cx: &CallContext<'_>,
        input: &Value,
    ) -> std::result::Result<String, String> {
        let t = self.inspect_target(cx, input)?;
        let numbered = numbered_calls(&t);
        let &(call, turn, i) = match input["call"].as_i64() {
            None => numbered.last(),
            Some(n) if n >= 1 => numbered.get(n as usize - 1),
            Some(_) => None,
        }
        .ok_or_else(|| match numbered.len() {
            0 => "this thread has no saved model calls yet".to_string(),
            n => format!("no such call; the thread has calls 1 to {n}"),
        })?;
        let m = &t.messages[i];
        // The message that started this call's turn: the last message before
        // it that is neither a reply nor tool results.
        let started_by = t.messages[..i]
            .iter()
            .rev()
            .find(|p| p.role == Role::User && !is_tool_results(p));
        let mut out = json!({
            "thread_id": t.id,
            "thread_title": t.title,
            "call": call,
            "of_calls": numbered.len(),
            "turn": turn,
            "model": m.model,
            "stop_reason": m.stop_reason,
            "usage": m.usage,
            "cost_usd": call_cost(m, &self.prices()).map(round_usd),
        });
        if let Some(p) = started_by {
            out["turn_started_by"] =
                json!(transcript_line(p).chars().take(1_000).collect::<String>());
        }
        if let Some(tr) = &m.trace {
            out["round"] = json!(tr.round);
            out["requested_model"] = json!(tr.requested_model);
            out["started_at"] = json!(tr.started_at);
            out["timing_ms"] = json!({
                "first_token": tr.first_token_ms,
                "first_text": tr.first_text_ms,
                "total": tr.duration_ms,
            });
            out["attempts"] = json!(tr.attempts);
            out["request"] = json!(tr.request);
            if !tr.notices.is_empty() {
                out["notices"] = json!(tr.notices);
            }
        }
        // The thread's system prompt and tools now; they don't change during
        // a thread, so they are what the call was sent.
        out["system_prompt"] = match &t.system_prompt {
            Some(s) => json!(clip(s, SYSTEM_MAX)),
            None => json!(null),
        };
        if let Some(set) = &t.tool_set {
            out["tools_offered"] = json!(set.tools.iter().map(|t| &t.name).collect::<Vec<_>>());
        }
        let r = reasoning(m);
        if !r.trim().is_empty() {
            out["reasoning"] = json!(clip(&r, LONG_TEXT_MAX));
        }
        let text = m.text();
        if !text.trim().is_empty() {
            out["reply"] = json!(clip(&text, LONG_TEXT_MAX));
        }
        let runs: HashMap<&str, &crate::trace::ToolRun> = m
            .trace
            .iter()
            .flat_map(|tr| tr.tool_runs.iter())
            .map(|r| (r.tool_call_id.as_str(), r))
            .collect();
        let calls: Vec<Value> = m
            .parts
            .iter()
            .filter_map(|p| match p {
                Part::ToolCall {
                    id, name, input, ..
                } => Some((id, name, input)),
                _ => None,
            })
            .map(|(id, name, input)| {
                let mut c = json!({"name": name, "input": input});
                if let Some(Part::ToolResult {
                    content, is_error, ..
                }) = result_for(&t, i, id)
                {
                    c["result"] = json!(clip(content, TOOL_RESULT_MAX));
                    if *is_error {
                        c["is_error"] = json!(true);
                    }
                }
                if let Some(r) = runs.get(id.as_str()) {
                    c["ms"] = json!(r.duration_ms);
                }
                c
            })
            .collect();
        if !calls.is_empty() {
            out["tool_calls"] = Value::Array(calls);
        }
        if let Some(e) = &m.error {
            out["error"] = json!(e);
        }
        Ok(out.to_string())
    }

    /// `compare_models`: run one prompt in a sub-thread per model and return
    /// the replies once all have finished. See the module docs.
    async fn tool_compare(
        self: &Arc<Self>,
        cx: &CallContext<'_>,
        input: &Value,
    ) -> std::result::Result<String, String> {
        let prompt = nonempty(input, "prompt")?.to_string();
        let wanted: Vec<&str> = input["models"]
            .as_array()
            .ok_or("models must be a list of model ids")?
            .iter()
            .map(|v| v.as_str().ok_or("models must be a list of model ids"))
            .collect::<std::result::Result<_, _>>()?;
        if !(2..=MAX_COMPARE).contains(&wanted.len()) {
            return Err(format!("give between 2 and {MAX_COMPARE} models"));
        }
        let providers = self.providers();
        let picks = wanted
            .iter()
            .map(|w| resolve_model(&providers, w))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let settings = self.settings().await;
        let blocked: Vec<&str> = picks
            .iter()
            .filter(|(_, m)| !settings.is_model_allowed(&m.id))
            .map(|(_, m)| m.id.as_str())
            .collect();
        if !blocked.is_empty() {
            return Err(format!(
                "not allowed in Settings > Models: {}. Allowed now: {}. Ask the user to allow \
                 them, or compare allowed models (the same model twice shows how much its \
                 answers vary).",
                blocked.join(", "),
                if settings.allowed_models.is_empty() {
                    "every model".to_string()
                } else {
                    settings.allowed_models.join(", ")
                }
            ));
        }
        let title = input["title"]
            .as_str()
            .map(tidy_title)
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| title_from(&prompt));
        let group = Uuid::new_v4().to_string();

        // Make the sub-threads.
        let siblings = self.list_threads().map_err(|e| e.to_string())?;
        let mut next = siblings
            .iter()
            .filter(|t| t.parent_id.as_deref() == Some(cx.thread.id.as_str()))
            .filter_map(|t| t.sub_number)
            .max()
            .unwrap_or(0);
        let mut subs = Vec::new();
        for (provider, model) in &picks {
            next += 1;
            let mut sub = Thread::new(provider, &model.id);
            sub.title = format!("{} · {title}", short_name(&model.display_name));
            sub.parent_id = Some(cx.thread.id.clone());
            sub.sub_number = Some(next);
            sub.system_prompt = cx.thread.system_prompt.clone();
            sub.comparison = Some(group.clone());
            self.save_new_thread(&sub).map_err(|e| e.to_string())?;
            subs.push((sub, model.clone()));
        }
        let names: Vec<&str> = subs.iter().map(|(_, m)| m.display_name.as_str()).collect();
        let note = format!(
            "Comparing {} on \"{title}\": {}",
            names.join(", "),
            excerpt(&prompt, 300)
        );
        self.log(&cx.thread.id, cx.thread, LogKind::Spawned, &note, cx.emit)
            .await;

        // Start them all, listening for each one's end.
        let ids: HashSet<String> = subs.iter().map(|(s, _)| s.id.clone()).collect();
        let (tx, mut rx) = mpsc::unbounded_channel::<(String, Message)>();
        let outer = cx.emit.clone();
        let watched = ids.clone();
        let emit: Emit = Arc::new(move |event: ChatEvent| {
            if let ChatEvent::Finished { thread_id, message } = &event {
                if watched.contains(thread_id) {
                    let _ = tx.send((thread_id.clone(), message.clone()));
                }
            }
            outer(event)
        });
        let started = Instant::now();
        let mut done: HashMap<String, (Message, Duration)> = HashMap::new();
        let mut failed_to_start: HashMap<String, String> = HashMap::new();
        for (sub, _) in &subs {
            let token = match self.begin_turn(&sub.id).await {
                Ok(t) => t,
                Err(e) => {
                    failed_to_start.insert(sub.id.clone(), e.to_string());
                    continue;
                }
            };
            let task = Message::from_thread(prompt.clone(), cx.from(InboundKind::Task));
            if let Err(e) = self.append_inbound(&sub.id, vec![task], &emit).await {
                self.end_turn(&sub.id);
                failed_to_start.insert(sub.id.clone(), e.to_string());
                continue;
            }
            self.spawn_turn(
                sub.id.clone(),
                cx.chain.to_string(),
                false,
                token,
                emit.clone(),
            );
        }

        // Wait for every run, the user stopping this turn, or the time limit.
        let deadline = tokio::time::sleep(COMPARE_TIMEOUT);
        tokio::pin!(deadline);
        let mut stopped = None;
        while done.len() + failed_to_start.len() < subs.len() {
            tokio::select! {
                got = rx.recv() => match got {
                    Some((id, message)) => {
                        done.entry(id).or_insert((message, started.elapsed()));
                    }
                    None => break,
                },
                _ = cx.token.cancelled() => {
                    stopped = Some("the user stopped this turn");
                    break;
                }
                _ = &mut deadline => {
                    stopped = Some("the time limit ran out");
                    break;
                }
            }
        }
        if stopped.is_some() {
            for id in &ids {
                if !done.contains_key(id) {
                    self.stop(id);
                }
            }
        }

        // Collect the results from the saved sub-threads.
        let prices = self.prices();
        let mut results = Vec::new();
        for (sub, model) in &subs {
            let mut r = json!({
                "thread_id": sub.id,
                "model": model.id,
                "model_name": model.display_name,
            });
            if let Some(e) = failed_to_start.get(&sub.id) {
                r["error"] = json!(format!("did not start: {e}"));
                results.push(r);
                continue;
            }
            let saved = self.get_thread(&sub.id).ok();
            let messages = saved.as_ref().map(|t| t.messages.as_slice()).unwrap_or(&[]);
            let s = ThreadStats::of_messages(messages, &prices);
            r["model_calls"] = json!(s.model_calls);
            r["input_tokens"] = json!(s.input_tokens);
            r["output_tokens"] = json!(s.output_tokens);
            r["cost_usd"] = json!(s.cost_usd);
            r["model_seconds"] = json!(s.model_seconds);
            r["avg_first_token_ms"] = json!(s.avg_first_token_ms);
            if !s.tools_used.is_empty() {
                r["tools_used"] = json!(s.tools_used);
            }
            if let Some(answered) = messages.iter().rev().find_map(|m| m.model.clone()) {
                if answered != model.id {
                    r["answered_by"] = json!(answered);
                }
            }
            match done.get(&sub.id) {
                Some((last, took)) => {
                    r["seconds"] = json!(seconds(took.as_millis() as u64));
                    r["reply"] = json!(clip(&last.text(), COMPARE_REPLY_MAX));
                    if let Some(e) = &last.error {
                        r["error"] = json!(e);
                    }
                }
                None => {
                    r["error"] = json!(format!(
                        "no reply: {}",
                        stopped.unwrap_or("the run ended without one")
                    ));
                }
            }
            results.push(r);
        }
        let mut out = json!({
            "comparison": title,
            "prompt": prompt,
            "results": results,
            "note": "Each run is a sub-thread (thread_id) you can look into with inspect_thread \
                     or inspect_call. cost_usd is an estimate at list prices; seconds is wall \
                     time from start to the final reply.",
        });
        if let Some(why) = stopped {
            out["stopped"] = json!(format!("Stopped waiting: {why}."));
        }
        Ok(out.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thread::Usage;
    use crate::ProviderRegistry;

    #[test]
    fn resolves_models_by_id_or_unique_name() {
        let providers: Vec<ProviderInfo> = ProviderRegistry::with_defaults().infos();
        assert_eq!(
            resolve_model(&providers, "claude-haiku-5-5").unwrap().1.id,
            "claude-haiku-5-5"
        );
        assert_eq!(
            resolve_model(&providers, "Haiku").unwrap().1.id,
            "claude-haiku-5-5"
        );
        assert!(resolve_model(&providers, "claude")
            .unwrap_err()
            .contains("several"));
        assert!(resolve_model(&providers, "gpt-9")
            .unwrap_err()
            .contains("no model"));
    }

    #[test]
    fn stats_add_up_calls_tokens_and_cost() {
        let providers: Vec<ProviderInfo> = ProviderRegistry::with_defaults().infos();
        let prices = price_list(&providers);
        let mut t = Thread::new("anthropic", "claude-haiku-5-5");
        t.messages.push(Message::user("hi"));
        let mut reply = Message::user("");
        reply.role = Role::Assistant;
        reply.parts = vec![Part::Text {
            text: "hello".into(),
        }];
        reply.model = Some("claude-haiku-5-5".into());
        reply.usage = Some(Usage {
            input_tokens: 1_000_000,
            output_tokens: 0,
            ..Usage::default()
        });
        t.messages.push(reply.clone());
        let s = ThreadStats::of(&t, &prices);
        assert_eq!(s.user_messages, 1);
        assert_eq!(s.model_calls, 1);
        assert_eq!(s.turns, 1);
        assert_eq!(s.input_tokens, 1_000_000);
        let haiku = prices["claude-haiku-5-5"].input;
        assert_eq!(s.cost_usd, Some(round_usd(haiku)));
        assert_eq!(numbered_calls(&t), vec![(1, 1, 1)]);
    }
}
