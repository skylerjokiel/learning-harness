//! Claude, through the Anthropic Messages API (`POST /v1/messages`).
//!
//! There is no official Anthropic SDK for Rust, so this talks raw HTTP and
//! parses the Server-Sent Events stream itself. The pieces:
//!
//! * [`build_body`] turns a [`ChatRequest`] into the JSON request body;
//! * [`Accumulator`] consumes SSE events, emits deltas for the UI, and
//!   rebuilds the full assistant message so it can be stored and replayed.

use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{json, Map, Value};

use super::sse::{SseEvent, SseParser};
use super::{
    ChatRequest, Completion, EventStream, ModelInfo, Pricing, Provider, ProviderInfo, StreamEvent,
};
use crate::settings::ProviderSettings;
use crate::thread::{InboundKind, Message, Part, ProviderRaw, Role, ThreadRef, Usage};
use crate::{Error, Result};

pub const PROVIDER_ID: &str = "anthropic";
pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
pub const API_VERSION: &str = "2026-10-21";
pub const API_KEY_ENV: &str = "ANTHROPIC_API_KEY";
pub const BASE_URL_ENV: &str = "ANTHROPIC_BASE_URL";
/// Server-side fallbacks: if a safety classifier declines a request, the API
/// retries it on a suitable fallback model within the same stream.
pub const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";
/// Lets a request say what to do with a thinking block whose prefix changed
/// (`thinking.block_binding.prefix_mismatch_behavior`).
pub const THINKING_BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";
pub const DEFAULT_MODEL: &str = "claude-opus-5-5";
/// Cheapest model, allowed by default while testing.
pub const TEST_MODEL: &str = "claude-haiku-5-5";
pub const MAX_TOKENS: u32 = 64_000;
/// Every current Claude model reads up to 1M tokens and writes up to 128K.
pub const CONTEXT_WINDOW: u64 = 1_000_000;
pub const MAX_OUTPUT_TOKENS: u64 = 128_000;

struct Model {
    id: &'static str,
    name: &'static str,
    /// List prices, US dollars per million input / output tokens.
    price: (f64, f64),
    /// Per million tokens read from the prompt cache.
    cache_read: f64,
    /// Whether the model accepts `fallbacks: "default"`.
    fallbacks: bool,
}

const MODELS: &[Model] = &[
    Model {
        id: "claude-opus-5-5",
        price: (4.0, 20.0),
        cache_read: 0.20,
        name: "Claude Opus 5.5",
        fallbacks: true,
    },
    Model {
        id: "claude-sonnet-5-5",
        price: (2.0, 10.0),
        cache_read: 0.10,
        name: "Claude Sonnet 5.5",
        fallbacks: true,
    },
    Model {
        id: "claude-haiku-5-5",
        price: (0.10, 0.50),
        cache_read: 0.01,
        name: "Claude Haiku 5.5",
        fallbacks: false,
    },
    Model {
        id: "claude-fable-5-2",
        price: (8.0, 40.0),
        cache_read: 0.20,
        name: "Claude Fable 5.2",
        fallbacks: true,
    },
];

fn supports_fallbacks(model: &str) -> bool {
    MODELS.iter().any(|m| m.id == model && m.fallbacks)
}

pub struct AnthropicProvider {
    http: reqwest::Client,
}

impl AnthropicProvider {
    pub fn new() -> Self {
        Self {
            http: reqwest::Client::new(),
        }
    }

    fn api_key(settings: &ProviderSettings) -> Option<String> {
        settings
            .api_key
            .clone()
            .filter(|k| !k.trim().is_empty())
            .or_else(|| {
                std::env::var(API_KEY_ENV)
                    .ok()
                    .filter(|k| !k.trim().is_empty())
            })
    }

    fn base_url(settings: &ProviderSettings) -> String {
        settings
            .base_url
            .clone()
            .filter(|u| !u.trim().is_empty())
            .or_else(|| {
                std::env::var(BASE_URL_ENV)
                    .ok()
                    .filter(|u| !u.trim().is_empty())
            })
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string())
            .trim_end_matches('/')
            .to_string()
    }
}

impl Default for AnthropicProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Provider for AnthropicProvider {
    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            id: PROVIDER_ID.into(),
            display_name: "Claude (Anthropic)".into(),
            default_model: DEFAULT_MODEL.into(),
            models: MODELS
                .iter()
                .map(|m| ModelInfo {
                    id: m.id.into(),
                    display_name: m.name.into(),
                    context_window: Some(CONTEXT_WINDOW),
                    max_output_tokens: Some(MAX_OUTPUT_TOKENS),
                    pricing: Some(Pricing {
                        input: m.price.0,
                        output: m.price.1,
                        // Cache writes (5-minute) cost 1.25x the input price.
                        cache_write: m.price.0 * 1.25,
                        cache_read: m.cache_read,
                    }),
                })
                .collect(),
            api_key_env: Some(API_KEY_ENV.into()),
        }
    }

    fn check_configured(&self, settings: &ProviderSettings) -> Option<String> {
        match Self::api_key(settings) {
            Some(_) => None,
            None => Some(format!(
                "no API key: add one in Settings or set the {API_KEY_ENV} environment variable"
            )),
        }
    }

    async fn verify_key(&self, settings: &ProviderSettings) -> Option<String> {
        let Some(key) = Self::api_key(settings) else {
            return self.check_configured(settings);
        };
        // Listing models is free and needs a working key.
        let base = Self::base_url(settings);
        let resp = self
            .http
            .get(format!("{base}/v1/models?limit=1"))
            .header("x-api-key", key)
            .header("anthropic-version", API_VERSION)
            .timeout(std::time::Duration::from_secs(15))
            .send()
            .await;
        let resp = match resp {
            Ok(r) => r,
            Err(e) => return Some(format!("couldn't reach {base} to check the key: {e}")),
        };
        let status = resp.status();
        if status.is_success() {
            return None;
        }
        let text = resp.text().await.unwrap_or_default();
        let detail = match api_error(status.as_u16(), &text) {
            Error::Api { message, .. } => message,
            e => e.to_string(),
        };
        Some(match status.as_u16() {
            401 => format!("the API key was rejected ({detail})"),
            403 => format!("the API key isn't allowed to use the API ({detail})"),
            code => format!("checking the key failed with HTTP {code} ({detail})"),
        })
    }

    async fn stream(
        &self,
        settings: &ProviderSettings,
        request: ChatRequest,
    ) -> Result<EventStream> {
        let key = Self::api_key(settings).ok_or_else(|| Error::NotConfigured {
            provider: PROVIDER_ID.into(),
            reason: self.check_configured(settings).unwrap_or_default(),
        })?;
        let url = format!("{}/v1/messages", Self::base_url(settings));
        let fallbacks = supports_fallbacks(&request.model);
        let body = build_body(&request, fallbacks);

        let resp = self
            .http
            .post(url)
            .header("x-api-key", key)
            .header("anthropic-version", API_VERSION)
            .header("content-type", "application/json")
            .header("anthropic-beta", betas(fallbacks))
            .json(&body)
            .send()
            .await?;

        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(api_error(status.as_u16(), &text));
        }

        let mut bytes = resp.bytes_stream();
        let requested_model = request.model.clone();
        let stream = async_stream::try_stream! {
            let mut parser = SseParser::new();
            let mut acc = Accumulator::new(requested_model);
            while let Some(chunk) = bytes.next().await {
                let chunk = chunk?;
                for ev in parser.push(&chunk) {
                    for out in acc.handle(&ev)? {
                        yield out;
                    }
                }
                if acc.is_done() {
                    break;
                }
            }
            if let Some(ev) = parser.finish() {
                for out in acc.handle(&ev)? {
                    yield out;
                }
            }
            if !acc.is_done() {
                Err(Error::Stream("connection closed before the reply finished".into()))?;
            }
            yield StreamEvent::Completed { completion: acc.into_completion() };
        };
        Ok(Box::pin(stream))
    }

    fn request_preview(&self, settings: &ProviderSettings, request: &ChatRequest) -> Option<Value> {
        let fallbacks = supports_fallbacks(&request.model);
        Some(json!({
            "method": "POST",
            "url": format!("{}/v1/messages", Self::base_url(settings)),
            "headers": {
                "x-api-key": "(hidden)",
                "anthropic-version": API_VERSION,
                "anthropic-beta": betas(fallbacks),
                "content-type": "application/json",
            },
            "body": build_body(request, fallbacks),
        }))
    }
}

/// The `anthropic-beta` header for a request.
fn betas(fallbacks: bool) -> String {
    if fallbacks {
        format!("{FALLBACK_BETA},{THINKING_BINDING_BETA}")
    } else {
        THINKING_BINDING_BETA.to_string()
    }
}

fn api_error(status: u16, body: &str) -> Error {
    let message = serde_json::from_str::<Value>(body)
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

/// Build the Messages API request body.
pub fn build_body(request: &ChatRequest, fallbacks: bool) -> Value {
    let mut messages: Vec<Value> = Vec::new();
    for msg in &request.messages {
        let role = match msg.role {
            Role::User => "user",
            Role::Assistant => "assistant",
        };
        let content = message_content(msg);
        if content.is_empty() {
            continue;
        }
        // The API wants user/assistant turns; fold runs of the same role
        // (e.g. two user messages around a failed reply) into one turn.
        if let Some(last) = messages.last_mut() {
            if last["role"] == role {
                last["content"].as_array_mut().unwrap().extend(content);
                continue;
            }
        }
        messages.push(json!({ "role": role, "content": content }));
    }

    let mut body = Map::new();
    body.insert("model".into(), json!(request.model));
    body.insert("max_tokens".into(), json!(MAX_TOKENS));
    body.insert("stream".into(), json!(true));
    // Adaptive thinking with readable summaries, so the UI can show reasoning
    // as it streams instead of a long silent pause.
    // A thinking block is bound to everything before it (system, tools,
    // earlier messages). The harness keeps threads append-only, so a change
    // there is a bug: by default it fails the request. A thread that already
    // holds such a change is retried with "drop_block" (see Harness).
    let mismatch = if request.drop_mismatched_thinking {
        "drop_block"
    } else {
        "error"
    };
    body.insert(
        "thinking".into(),
        json!({
            "type": "adaptive",
            "display": "summarized",
            "block_binding": { "prefix_mismatch_behavior": mismatch },
        }),
    );
    if let Some(system) = request.system.as_ref().filter(|s| !s.trim().is_empty()) {
        body.insert("system".into(), json!(system));
    }
    if fallbacks {
        body.insert("fallbacks".into(), json!("default"));
    }
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.input_schema,
                })
            })
            .collect();
        body.insert("tools".into(), Value::Array(tools));
    }
    body.insert("messages".into(), Value::Array(messages));
    Value::Object(body)
}

/// Content blocks for one stored message. Claude's own replies are replayed
/// from their raw blocks (thinking signatures included); anything else, such
/// as a reply from another provider, is rebuilt from its parts.
fn message_content(msg: &Message) -> Vec<Value> {
    if let Some(raw) = &msg.raw {
        if raw.provider == PROVIDER_ID {
            if let Some(blocks) = raw.content.as_array() {
                return sanitize_for_replay(blocks);
            }
        }
    }
    let mut out = Vec::new();
    // Tool results must open a user turn, ahead of any text.
    for p in &msg.parts {
        if let Part::ToolResult {
            tool_call_id,
            content,
            is_error,
            ..
        } = p
        {
            let mut block = json!({
                "type": "tool_result",
                "tool_use_id": tool_call_id,
                "content": content,
            });
            if *is_error {
                block["is_error"] = json!(true);
            }
            out.push(block);
        }
    }
    for p in &msg.parts {
        match p {
            Part::Text { text } if !text.is_empty() => {
                let text = match &msg.from_thread {
                    Some(from) => inbound_text(from, text),
                    None => text.clone(),
                };
                out.push(json!({ "type": "text", "text": text }));
            }
            Part::ToolCall { id, name, input } => out.push(json!({
                "type": "tool_use",
                "id": id,
                "name": name,
                "input": input,
            })),
            _ => {}
        }
    }
    out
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

/// Prepare stored assistant blocks for sending back. After a mid-output
/// fallback, blocks before the last `fallback` marker other than text must be
/// left out, but the marker itself stays where it was. Empty text blocks are
/// rejected by the API, so they are dropped too.
pub fn sanitize_for_replay(blocks: &[Value]) -> Vec<Value> {
    let boundary = blocks.iter().rposition(|b| b["type"] == "fallback");
    blocks
        .iter()
        .enumerate()
        .filter(|(i, b)| {
            let ty = b["type"].as_str().unwrap_or("");
            if ty == "text" && b["text"].as_str().unwrap_or("").is_empty() {
                return false;
            }
            match boundary {
                Some(at) if *i < at => matches!(ty, "text" | "fallback"),
                _ => true,
            }
        })
        .map(|(_, b)| b.clone())
        .collect()
}

/// Rebuilds the assistant message from stream events.
#[derive(Debug)]
pub struct Accumulator {
    model: String,
    blocks: Vec<Value>,
    partial_json: Vec<String>,
    stop_reason: Option<String>,
    refusal_category: Option<String>,
    usage: Usage,
    done: bool,
}

impl Accumulator {
    pub fn new(model: String) -> Self {
        Self {
            model,
            blocks: Vec::new(),
            partial_json: Vec::new(),
            stop_reason: None,
            refusal_category: None,
            usage: Usage::default(),
            done: false,
        }
    }

    pub fn is_done(&self) -> bool {
        self.done
    }

    pub fn handle(&mut self, ev: &SseEvent) -> Result<Vec<StreamEvent>> {
        if ev.data.is_empty() {
            return Ok(vec![]);
        }
        let data: Value = serde_json::from_str(&ev.data)?;
        let ty = data["type"].as_str().or(ev.event.as_deref()).unwrap_or("");
        let mut out = Vec::new();
        match ty {
            "message_start" => {
                let m = &data["message"];
                if let Some(model) = m["model"].as_str() {
                    self.model = model.to_string();
                }
                self.add_usage(&m["usage"]);
            }
            "content_block_start" => {
                let i = index(&data)?;
                let block = data["content_block"].clone();
                if block["type"] == "fallback" {
                    let to = block["to"]["model"].as_str().unwrap_or("a fallback model");
                    if let Some(to) = block["to"]["model"].as_str() {
                        self.model = to.to_string();
                    }
                    out.push(StreamEvent::Notice {
                        message: format!("The request was declined and is continuing on {to}."),
                    });
                }
                self.ensure(i);
                self.blocks[i] = block;
            }
            "content_block_delta" => {
                let i = index(&data)?;
                self.ensure(i);
                let d = &data["delta"];
                let block = &mut self.blocks[i];
                match d["type"].as_str().unwrap_or("") {
                    "text_delta" => {
                        let t = d["text"].as_str().unwrap_or("");
                        append(block, "text", t);
                        out.push(StreamEvent::TextDelta {
                            text: t.to_string(),
                        });
                    }
                    "thinking_delta" => {
                        let t = d["thinking"].as_str().unwrap_or("");
                        append(block, "thinking", t);
                        out.push(StreamEvent::ThinkingDelta {
                            text: t.to_string(),
                        });
                    }
                    "signature_delta" => {
                        block["signature"] = d["signature"].clone();
                    }
                    "input_json_delta" => {
                        self.partial_json[i].push_str(d["partial_json"].as_str().unwrap_or(""));
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let i = index(&data)?;
                if i < self.blocks.len() && !self.partial_json[i].is_empty() {
                    // Input cut off (e.g. at max_tokens) can't be parsed; keep
                    // an empty object so the block can still be replayed.
                    let input = serde_json::from_str::<Value>(&self.partial_json[i])
                        .ok()
                        .filter(Value::is_object)
                        .unwrap_or_else(|| json!({}));
                    self.blocks[i]["input"] = input;
                }
            }
            "message_delta" => {
                let d = &data["delta"];
                if let Some(r) = d["stop_reason"].as_str() {
                    self.stop_reason = Some(r.to_string());
                }
                if let Some(c) = d["stop_details"]["category"].as_str() {
                    self.refusal_category = Some(c.to_string());
                }
                // output_tokens in message_delta is cumulative.
                if let Some(o) = data["usage"]["output_tokens"].as_u64() {
                    self.usage.output_tokens = o;
                }
            }
            "message_stop" => self.done = true,
            "error" => {
                let e = &data["error"];
                return Err(Error::Stream(format!(
                    "{}: {}",
                    e["type"].as_str().unwrap_or("error"),
                    e["message"].as_str().unwrap_or("unknown error")
                )));
            }
            _ => {} // ping and anything newer
        }
        Ok(out)
    }

    fn ensure(&mut self, i: usize) {
        while self.blocks.len() <= i {
            self.blocks.push(Value::Null);
            self.partial_json.push(String::new());
        }
    }

    fn add_usage(&mut self, u: &Value) {
        let n = |k: &str| u[k].as_u64().unwrap_or(0);
        self.usage.input_tokens +=
            n("input_tokens") + n("cache_creation_input_tokens") + n("cache_read_input_tokens");
        self.usage.cache_creation_input_tokens += n("cache_creation_input_tokens");
        self.usage.cache_read_input_tokens += n("cache_read_input_tokens");
        self.usage.output_tokens = n("output_tokens");
    }

    pub fn into_completion(self) -> Completion {
        let blocks: Vec<Value> = self.blocks.into_iter().filter(|b| !b.is_null()).collect();
        let mut parts = Vec::new();
        for b in &blocks {
            match b["type"].as_str() {
                Some("text") => {
                    let text = b["text"].as_str().unwrap_or("").to_string();
                    if !text.is_empty() {
                        parts.push(Part::Text { text });
                    }
                }
                Some("thinking") => {
                    let text = b["thinking"].as_str().unwrap_or("").to_string();
                    if !text.is_empty() {
                        parts.push(Part::Thinking { text });
                    }
                }
                Some("tool_use") => parts.push(Part::ToolCall {
                    id: b["id"].as_str().unwrap_or("").to_string(),
                    name: b["name"].as_str().unwrap_or("").to_string(),
                    input: match &b["input"] {
                        Value::Object(_) => b["input"].clone(),
                        _ => json!({}),
                    },
                }),
                _ => {}
            }
        }
        let error = match self.stop_reason.as_deref() {
            Some("refusal") => Some(match &self.refusal_category {
                Some(c) => format!("Claude declined this request (category: {c})."),
                None => "Claude declined this request.".to_string(),
            }),
            _ => None,
        };
        Completion {
            raw: Some(ProviderRaw {
                provider: PROVIDER_ID.into(),
                model: self.model.clone(),
                content: Value::Array(blocks),
            }),
            model: self.model,
            parts,
            stop_reason: self.stop_reason,
            usage: self.usage,
            error,
        }
    }
}

fn index(data: &Value) -> Result<usize> {
    data["index"]
        .as_u64()
        .map(|i| i as usize)
        .ok_or_else(|| Error::Stream("event without a block index".into()))
}

fn append(block: &mut Value, field: &str, text: &str) {
    let cur = block[field].as_str().unwrap_or("").to_string();
    block[field] = Value::String(cur + text);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(data: Value) -> SseEvent {
        SseEvent {
            event: data["type"].as_str().map(str::to_string),
            data: data.to_string(),
        }
    }

    #[test]
    fn accumulates_thinking_and_text() {
        let mut acc = Accumulator::new("claude-opus-5-5".into());
        let events = [
            json!({"type":"message_start","message":{"model":"claude-opus-5-5","usage":{"input_tokens":10,"cache_read_input_tokens":5,"output_tokens":1}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Let me "}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"think."}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig123"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Hello"}}),
            json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":" there"}}),
            json!({"type":"content_block_stop","index":1}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":42}}),
            json!({"type":"message_stop"}),
        ];
        let mut out = Vec::new();
        for e in events {
            out.extend(acc.handle(&ev(e)).unwrap());
        }
        assert!(acc.is_done());
        assert_eq!(out.len(), 4);
        assert_eq!(
            out[2],
            StreamEvent::TextDelta {
                text: "Hello".into()
            }
        );

        let c = acc.into_completion();
        assert_eq!(c.stop_reason.as_deref(), Some("end_turn"));
        assert_eq!(
            c.usage,
            Usage {
                input_tokens: 15,
                output_tokens: 42,
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 5,
            }
        );
        assert_eq!(
            c.parts,
            vec![
                Part::Thinking {
                    text: "Let me think.".into()
                },
                Part::Text {
                    text: "Hello there".into()
                }
            ]
        );
        let raw = c.raw.unwrap().content;
        assert_eq!(raw[0]["signature"], "sig123");
        assert_eq!(raw[1]["text"], "Hello there");
        assert!(c.error.is_none());
    }

    #[test]
    fn refusal_marks_error_and_fallback_emits_notice() {
        let mut acc = Accumulator::new("claude-opus-5-5".into());
        let n = acc
            .handle(&ev(json!({"type":"content_block_start","index":0,"content_block":{"type":"fallback","from":{"model":"claude-opus-5-5"},"to":{"model":"claude-opus-4-8"}}})))
            .unwrap();
        assert!(matches!(n[0], StreamEvent::Notice { .. }));
        acc.handle(&ev(json!({"type":"message_delta","delta":{"stop_reason":"refusal","stop_details":{"type":"refusal","category":"cyber"}}}))).unwrap();
        acc.handle(&ev(json!({"type":"message_stop"}))).unwrap();
        let c = acc.into_completion();
        assert_eq!(c.model, "claude-opus-4-8");
        assert!(c.error.unwrap().contains("cyber"));
    }

    #[test]
    fn stream_error_event_is_an_error() {
        let mut acc = Accumulator::new("m".into());
        let r = acc.handle(&ev(
            json!({"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}),
        ));
        assert!(matches!(r, Err(Error::Stream(m)) if m.contains("Overloaded")));
    }

    #[test]
    fn replay_drops_internal_blocks_before_fallback() {
        let blocks = vec![
            json!({"type":"thinking","thinking":"a","signature":"s"}),
            json!({"type":"text","text":"partial"}),
            json!({"type":"text","text":""}),
            json!({"type":"fallback","from":{"model":"x"},"to":{"model":"y"}}),
            json!({"type":"thinking","thinking":"b","signature":"t"}),
            json!({"type":"text","text":"rest"}),
        ];
        let kept: Vec<_> = sanitize_for_replay(&blocks)
            .into_iter()
            .map(|b| b["type"].clone())
            .collect();
        assert_eq!(kept, vec!["text", "fallback", "thinking", "text"]);
    }

    #[test]
    fn body_replays_raw_and_merges_roles() {
        let mut a = Message::user("");
        a.role = Role::Assistant;
        a.parts = vec![Part::Text { text: "hi".into() }];
        a.raw = Some(ProviderRaw {
            provider: PROVIDER_ID.into(),
            model: "claude-opus-5-5".into(),
            content: json!([{"type":"thinking","thinking":"t","signature":"s"},{"type":"text","text":"hi"}]),
        });
        let req = ChatRequest {
            model: "claude-opus-5-5".into(),
            system: Some("be brief".into()),
            messages: vec![
                Message::user("one"),
                a,
                Message::user("two"),
                Message::user("three"),
            ],
            tools: vec![],
            drop_mismatched_thinking: false,
        };
        let body = build_body(&req, true);
        assert_eq!(body["system"], "be brief");
        assert_eq!(body["fallbacks"], "default");
        assert_eq!(body["thinking"]["type"], "adaptive");
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[1]["content"][0]["signature"], "s");
        assert_eq!(msgs[2]["content"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn other_providers_replay_as_text() {
        let mut a = Message::user("");
        a.role = Role::Assistant;
        a.parts = vec![
            Part::Thinking { text: "x".into() },
            Part::Text {
                text: "answer".into(),
            },
        ];
        a.raw = Some(ProviderRaw {
            provider: "openai".into(),
            model: "m".into(),
            content: json!([]),
        });
        assert_eq!(
            message_content(&a),
            vec![json!({"type":"text","text":"answer"})]
        );
    }

    #[test]
    fn tool_use_streams_into_a_tool_call() {
        let mut acc = Accumulator::new("m".into());
        for d in [
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"list_threads","input":{}}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"thread_id\": "}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"\"abc\"}"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_2","name":"list_threads","input":{}}}),
            json!({"type":"content_block_stop","index":1}),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":5}}),
            json!({"type":"message_stop"}),
        ] {
            acc.handle(&ev(d)).unwrap();
        }
        let c = acc.into_completion();
        assert_eq!(c.stop_reason.as_deref(), Some("tool_use"));
        assert_eq!(
            c.parts,
            vec![
                Part::ToolCall {
                    id: "toolu_1".into(),
                    name: "list_threads".into(),
                    input: json!({"thread_id": "abc"}),
                },
                Part::ToolCall {
                    id: "toolu_2".into(),
                    name: "list_threads".into(),
                    input: json!({}),
                },
            ]
        );
        let raw = c.raw.unwrap().content;
        assert_eq!(raw[0]["input"]["thread_id"], "abc");
        assert_eq!(raw[1]["input"], json!({}));
    }

    #[test]
    fn tool_results_and_inbound_messages_in_the_body() {
        let results = Message::tool_results(vec![Part::ToolResult {
            tool_call_id: "toolu_1".into(),
            name: "send_to_thread".into(),
            content: "nope".into(),
            is_error: true,
        }]);
        let inbound = Message::from_thread(
            "hello from B",
            ThreadRef {
                id: "b-id".into(),
                title: "Thread B".into(),
                kind: InboundKind::Message,
                chain: "c".into(),
            },
        );
        let req = ChatRequest {
            model: "m".into(),
            system: None,
            messages: vec![results, inbound],
            tools: crate::tools::tool_specs(true),
            drop_mismatched_thinking: false,
        };
        let body = build_body(&req, false);
        let names: Vec<&str> = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"send_to_primary") && names.contains(&"spawn_subthread"));
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 1, "both fold into one user turn");
        let content = msgs[0]["content"].as_array().unwrap();
        assert_eq!(content[0]["type"], "tool_result");
        assert_eq!(content[0]["is_error"], true);
        let text = content[1]["text"].as_str().unwrap();
        assert!(
            text.contains("primary thread \"Thread B\" (thread_id b-id)"),
            "{text}"
        );
        assert!(text.ends_with("hello from B"));
    }
}
