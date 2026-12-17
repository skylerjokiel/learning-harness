//! OpenAI's GPT models, through the Responses API (`POST /v1/responses`).
//!
//! Like the Claude provider this talks raw HTTP and reads the SSE stream
//! itself. The pieces:
//!
//! * [`build_body`] turns a [`ChatRequest`] into the request body. Requests
//!   are stateless (`store: false`): the whole history is sent every time,
//!   the same as for Claude, so threads can switch providers freely.
//! * [`Accumulator`] consumes stream events, emits deltas for the UI, and
//!   keeps the reply's output items so they can be replayed unchanged.
//!
//! How the Responses API differs from Claude's Messages API, for the curious:
//! the history is a flat list of *items* rather than user/assistant turns; a
//! tool call is its own `function_call` item and its result a
//! `function_call_output` item; reasoning comes back as an encrypted
//! `reasoning` item (plus a readable summary) that must be sent back as is.

use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{json, Map, Value};

use super::sse::{SseEvent, SseParser};
use super::{
    api_error, ChatRequest, Completion, EventStream, ModelInfo, Pricing, Provider, ProviderInfo,
    StreamEvent,
};
use crate::settings::ProviderSettings;
use crate::thread::{Message, Part, ProviderRaw, Role, Usage};
use crate::{Error, Result};

pub const PROVIDER_ID: &str = "openai";
pub const DEFAULT_BASE_URL: &str = "https://api.openai.com";
pub const API_KEY_ENV: &str = "OPENAI_API_KEY";
pub const BASE_URL_ENV: &str = "OPENAI_BASE_URL";
pub const DEFAULT_MODEL: &str = "gpt-6.3-astra";
/// Cheapest model, the one to allow for testing.
pub const TEST_MODEL: &str = "gpt-6-luna";
pub const MAX_OUTPUT_TOKENS: u32 = 64_000;
pub const CONTEXT_WINDOW: u64 = 1_050_000;
pub const MODEL_MAX_OUTPUT: u64 = 128_000;
/// Reasoning settings sent with every request: the default effort, with
/// readable summaries so the UI can show reasoning as it streams.
pub const REASONING_EFFORT: &str = "medium";

struct Model {
    id: &'static str,
    name: &'static str,
    /// List prices, US dollars per million input / output / cached input tokens.
    price: (f64, f64, f64),
}

const MODELS: &[Model] = &[
    Model {
        id: "gpt-6.3-astra",
        name: "GPT-6.3 Astra",
        price: (8.0, 40.0, 0.40),
    },
    Model {
        id: "gpt-6.2-sol",
        name: "GPT-6.2 Sol",
        price: (2.0, 10.0, 0.10),
    },
    Model {
        id: "gpt-6-luna",
        name: "GPT-6 Luna",
        price: (0.10, 0.50, 0.01),
    },
];

pub struct OpenAiProvider {
    http: reqwest::Client,
}

impl OpenAiProvider {
    pub fn new() -> Self {
        Self {
            http: reqwest::Client::new(),
        }
    }

    fn api_key(settings: &ProviderSettings) -> Option<String> {
        super::api_key(settings, &[API_KEY_ENV])
    }

    /// `{base}/v1/responses`. OPENAI_BASE_URL is often set with the `/v1`
    /// already on it, so that is accepted too.
    fn url(settings: &ProviderSettings) -> String {
        let base = super::base_url(settings, BASE_URL_ENV, DEFAULT_BASE_URL);
        let base = base.strip_suffix("/v1").unwrap_or(&base);
        format!("{base}/v1/responses")
    }
}

impl Default for OpenAiProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Provider for OpenAiProvider {
    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            id: PROVIDER_ID.into(),
            display_name: "GPT (OpenAI)".into(),
            default_model: DEFAULT_MODEL.into(),
            models: MODELS
                .iter()
                .map(|m| ModelInfo {
                    id: m.id.into(),
                    display_name: m.name.into(),
                    context_window: Some(CONTEXT_WINDOW),
                    max_output_tokens: Some(MODEL_MAX_OUTPUT),
                    pricing: Some(Pricing {
                        input: m.price.0,
                        output: m.price.1,
                        // Cache writes cost 1.25x the input price.
                        cache_write: m.price.0 * 1.25,
                        cache_read: m.price.2,
                    }),
                })
                .collect(),
            api_key_env: Some(API_KEY_ENV.into()),
            default_base_url: DEFAULT_BASE_URL.into(),
        }
    }

    fn check_configured(&self, settings: &ProviderSettings) -> Option<String> {
        match Self::api_key(settings) {
            Some(_) => None,
            None => Some(super::missing_key(API_KEY_ENV)),
        }
    }

    async fn stream(
        &self,
        settings: &ProviderSettings,
        request: ChatRequest,
    ) -> Result<EventStream> {
        let key = Self::api_key(settings).ok_or_else(|| Error::NotConfigured {
            provider: PROVIDER_ID.into(),
            reason: super::missing_key(API_KEY_ENV),
        })?;
        let body = build_body(&request);
        let resp = self
            .http
            .post(Self::url(settings))
            .bearer_auth(key)
            .header("content-type", "application/json")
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
        Some(json!({
            "method": "POST",
            "url": Self::url(settings),
            "headers": {
                "authorization": "Bearer (hidden)",
                "content-type": "application/json",
            },
            "body": build_body(request),
        }))
    }
}

/// Build the Responses API request body.
pub fn build_body(request: &ChatRequest) -> Value {
    let mut input: Vec<Value> = Vec::new();
    for msg in &request.messages {
        input.extend(message_items(msg));
    }

    let mut body = Map::new();
    body.insert("model".into(), json!(request.model));
    body.insert("stream".into(), json!(true));
    // Don't keep the conversation on OpenAI's side: the harness sends the
    // whole history each time, and reasoning comes back encrypted so it can
    // be sent back without being stored.
    body.insert("store".into(), json!(false));
    body.insert("include".into(), json!(["reasoning.encrypted_content"]));
    body.insert("max_output_tokens".into(), json!(MAX_OUTPUT_TOKENS));
    body.insert(
        "reasoning".into(),
        json!({ "effort": REASONING_EFFORT, "summary": "auto" }),
    );
    if let Some(system) = request.system.as_ref().filter(|s| !s.trim().is_empty()) {
        body.insert("instructions".into(), json!(system));
    }
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.input_schema,
                    // Strict mode needs every property required and no extra
                    // keys, which MCP tools' schemas rarely meet.
                    "strict": false,
                })
            })
            .collect();
        body.insert("tools".into(), Value::Array(tools));
    }
    body.insert("input".into(), Value::Array(input));
    Value::Object(body)
}

/// Input items for one stored message. OpenAI's own replies are replayed from
/// their raw output items (encrypted reasoning included); anything else is
/// rebuilt from its parts.
fn message_items(msg: &Message) -> Vec<Value> {
    if let Some(raw) = &msg.raw {
        if raw.provider == PROVIDER_ID {
            if let Some(items) = raw.content.as_array() {
                return items.clone();
            }
        }
    }
    let mut out = Vec::new();
    match msg.role {
        Role::User => {
            for p in &msg.parts {
                if let Part::ToolResult {
                    tool_call_id,
                    content,
                    is_error,
                    ..
                } = p
                {
                    let output = if *is_error {
                        format!("Error: {content}")
                    } else {
                        content.clone()
                    };
                    out.push(json!({
                        "type": "function_call_output",
                        "call_id": tool_call_id,
                        "output": output,
                    }));
                }
            }
            let content: Vec<Value> = msg
                .parts
                .iter()
                .filter_map(|p| match p {
                    Part::Text { text } if !text.is_empty() => Some(json!({
                        "type": "input_text",
                        "text": super::user_text(msg, text),
                    })),
                    _ => None,
                })
                .collect();
            if !content.is_empty() {
                out.push(json!({ "role": "user", "content": content }));
            }
        }
        Role::Assistant => {
            for p in &msg.parts {
                match p {
                    Part::Text { text } if !text.is_empty() => out.push(json!({
                        "role": "assistant",
                        "content": [{ "type": "output_text", "text": text }],
                    })),
                    Part::ToolCall { id, name, input } => out.push(json!({
                        "type": "function_call",
                        "call_id": id,
                        "name": name,
                        "arguments": input.to_string(),
                    })),
                    _ => {}
                }
            }
        }
    }
    out
}

/// Rebuilds the reply from stream events.
#[derive(Debug)]
pub struct Accumulator {
    model: String,
    /// Finished output items, by `output_index`.
    items: Vec<Value>,
    /// Whether a reasoning summary part has started, to separate parts.
    summary_started: bool,
    status: Option<String>,
    incomplete_reason: Option<String>,
    usage: Usage,
    done: bool,
}

impl Accumulator {
    pub fn new(model: String) -> Self {
        Self {
            model,
            items: Vec::new(),
            summary_started: false,
            status: None,
            incomplete_reason: None,
            usage: Usage::default(),
            done: false,
        }
    }

    pub fn is_done(&self) -> bool {
        self.done
    }

    pub fn handle(&mut self, ev: &SseEvent) -> Result<Vec<StreamEvent>> {
        if ev.data.is_empty() || ev.data == "[DONE]" {
            return Ok(vec![]);
        }
        let data: Value = serde_json::from_str(&ev.data)?;
        let ty = data["type"].as_str().or(ev.event.as_deref()).unwrap_or("");
        let mut out = Vec::new();
        match ty {
            "response.created" | "response.in_progress" => {
                if let Some(model) = data["response"]["model"].as_str() {
                    self.model = model.to_string();
                }
            }
            "response.output_text.delta" => {
                let t = data["delta"].as_str().unwrap_or("");
                out.push(StreamEvent::TextDelta { text: t.into() });
            }
            "response.reasoning_summary_part.added" => {
                if self.summary_started {
                    out.push(StreamEvent::ThinkingDelta {
                        text: "\n\n".into(),
                    });
                }
                self.summary_started = true;
            }
            "response.reasoning_summary_text.delta" => {
                self.summary_started = true;
                let t = data["delta"].as_str().unwrap_or("");
                out.push(StreamEvent::ThinkingDelta { text: t.into() });
            }
            "response.output_item.done" => {
                let i = data["output_index"]
                    .as_u64()
                    .map(|i| i as usize)
                    .unwrap_or(self.items.len());
                while self.items.len() <= i {
                    self.items.push(Value::Null);
                }
                self.items[i] = data["item"].clone();
            }
            "response.completed" | "response.incomplete" => {
                let r = &data["response"];
                if let Some(model) = r["model"].as_str() {
                    self.model = model.to_string();
                }
                // The final response holds every output item; prefer it to
                // what was pieced together from the stream.
                if let Some(output) = r["output"].as_array().filter(|o| !o.is_empty()) {
                    self.items = output.clone();
                }
                self.status = r["status"].as_str().map(str::to_string);
                self.incomplete_reason = r["incomplete_details"]["reason"]
                    .as_str()
                    .map(str::to_string);
                let u = &r["usage"];
                self.usage = Usage {
                    input_tokens: u["input_tokens"].as_u64().unwrap_or(0),
                    output_tokens: u["output_tokens"].as_u64().unwrap_or(0),
                    cache_creation_input_tokens: 0,
                    cache_read_input_tokens: u["input_tokens_details"]["cached_tokens"]
                        .as_u64()
                        .unwrap_or(0),
                };
                self.done = true;
            }
            "response.failed" => {
                let e = &data["response"]["error"];
                return Err(Error::Stream(format!(
                    "{}: {}",
                    e["code"].as_str().unwrap_or("failed"),
                    e["message"].as_str().unwrap_or("the response failed")
                )));
            }
            "error" => {
                let e = if data["error"].is_object() {
                    &data["error"]
                } else {
                    &data
                };
                return Err(Error::Stream(format!(
                    "{}: {}",
                    e["code"].as_str().unwrap_or("error"),
                    e["message"].as_str().unwrap_or("unknown error")
                )));
            }
            _ => {} // the many other progress events
        }
        Ok(out)
    }

    pub fn into_completion(self) -> Completion {
        let items: Vec<Value> = self.items.into_iter().filter(|i| !i.is_null()).collect();
        let mut parts = Vec::new();
        let mut refusal = None;
        let mut calls = false;
        for item in &items {
            match item["type"].as_str() {
                Some("reasoning") => {
                    let text = item["summary"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|s| s["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n\n");
                    if !text.is_empty() {
                        parts.push(Part::Thinking { text });
                    }
                }
                Some("message") => {
                    for c in item["content"].as_array().into_iter().flatten() {
                        match c["type"].as_str() {
                            Some("output_text") => {
                                let text = c["text"].as_str().unwrap_or("").to_string();
                                if !text.is_empty() {
                                    parts.push(Part::Text { text });
                                }
                            }
                            Some("refusal") => {
                                refusal = Some(c["refusal"].as_str().unwrap_or("").to_string())
                            }
                            _ => {}
                        }
                    }
                }
                Some("function_call") => {
                    calls = true;
                    let args = item["arguments"].as_str().unwrap_or("{}");
                    parts.push(Part::ToolCall {
                        id: item["call_id"].as_str().unwrap_or("").to_string(),
                        name: item["name"].as_str().unwrap_or("").to_string(),
                        input: serde_json::from_str::<Value>(args)
                            .ok()
                            .filter(Value::is_object)
                            .unwrap_or_else(|| json!({})),
                    });
                }
                _ => {}
            }
        }
        let stop_reason = if calls {
            Some("tool_use".to_string())
        } else if self.status.as_deref() == Some("incomplete") {
            Some(
                self.incomplete_reason
                    .unwrap_or_else(|| "incomplete".into()),
            )
        } else {
            self.status.clone()
        };
        let error = refusal.map(|r| {
            if r.is_empty() {
                "The model declined this request.".to_string()
            } else {
                format!("The model declined this request: {r}")
            }
        });
        Completion {
            raw: Some(ProviderRaw {
                provider: PROVIDER_ID.into(),
                model: self.model.clone(),
                content: Value::Array(items),
            }),
            model: self.model,
            parts,
            stop_reason,
            usage: self.usage,
            error,
        }
    }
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

    fn run(events: Vec<Value>) -> (Vec<StreamEvent>, Completion) {
        let mut acc = Accumulator::new("gpt-6-luna".into());
        let mut out = Vec::new();
        for e in events {
            out.extend(acc.handle(&ev(e)).unwrap());
        }
        assert!(acc.is_done());
        (out, acc.into_completion())
    }

    #[test]
    fn streams_reasoning_and_text() {
        let reasoning = json!({"type":"reasoning","id":"rs_1","encrypted_content":"ENC","summary":[{"type":"summary_text","text":"Plan."},{"type":"summary_text","text":"More."}]});
        let message = json!({"type":"message","id":"msg_1","role":"assistant","status":"completed","content":[{"type":"output_text","text":"Hello there","annotations":[]}]});
        let (out, c) = run(vec![
            json!({"type":"response.created","response":{"model":"gpt-6-luna-2026-11-01","status":"in_progress"}}),
            json!({"type":"response.reasoning_summary_part.added","output_index":0,"summary_index":0}),
            json!({"type":"response.reasoning_summary_text.delta","output_index":0,"delta":"Plan."}),
            json!({"type":"response.reasoning_summary_part.added","output_index":0,"summary_index":1}),
            json!({"type":"response.reasoning_summary_text.delta","output_index":0,"delta":"More."}),
            json!({"type":"response.output_item.done","output_index":0,"item":reasoning}),
            json!({"type":"response.output_text.delta","output_index":1,"delta":"Hello"}),
            json!({"type":"response.output_text.delta","output_index":1,"delta":" there"}),
            json!({"type":"response.output_item.done","output_index":1,"item":message}),
            json!({"type":"response.completed","response":{"model":"gpt-6-luna-2026-11-01","status":"completed","output":[reasoning, message],"usage":{"input_tokens":20,"input_tokens_details":{"cached_tokens":8},"output_tokens":30,"output_tokens_details":{"reasoning_tokens":12}}}}),
        ]);
        let thinking: String = out
            .iter()
            .filter_map(|e| match e {
                StreamEvent::ThinkingDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(thinking, "Plan.\n\nMore.");
        assert_eq!(c.model, "gpt-6-luna-2026-11-01");
        assert_eq!(
            c.parts,
            vec![
                Part::Thinking {
                    text: "Plan.\n\nMore.".into()
                },
                Part::Text {
                    text: "Hello there".into()
                }
            ]
        );
        assert_eq!(c.stop_reason.as_deref(), Some("completed"));
        assert_eq!(c.usage.input_tokens, 20);
        assert_eq!(c.usage.cache_read_input_tokens, 8);
        assert_eq!(c.usage.output_tokens, 30);
        assert_eq!(c.raw.unwrap().content[0]["encrypted_content"], "ENC");
    }

    #[test]
    fn function_calls_become_tool_calls() {
        let call = json!({"type":"function_call","id":"fc_1","call_id":"call_1","name":"list_threads","arguments":"{\"limit\":3}","status":"completed"});
        let (_, c) = run(vec![
            json!({"type":"response.output_item.done","output_index":0,"item":call}),
            json!({"type":"response.completed","response":{"status":"completed","output":[],"usage":{"input_tokens":1,"output_tokens":1}}}),
        ]);
        assert_eq!(c.stop_reason.as_deref(), Some("tool_use"));
        assert_eq!(
            c.parts,
            vec![Part::ToolCall {
                id: "call_1".into(),
                name: "list_threads".into(),
                input: json!({"limit": 3}),
            }]
        );
    }

    #[test]
    fn incomplete_and_failed() {
        let (_, c) = run(vec![
            json!({"type":"response.incomplete","response":{"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[]}}),
        ]);
        assert_eq!(c.stop_reason.as_deref(), Some("max_output_tokens"));

        let mut acc = Accumulator::new("m".into());
        let r = acc.handle(&ev(json!({"type":"response.failed","response":{"status":"failed","error":{"code":"server_error","message":"Boom"}}})));
        assert!(matches!(r, Err(Error::Stream(m)) if m.contains("Boom")));
    }

    #[test]
    fn body_replays_own_items_and_translates_others() {
        let mut own = Message::user("");
        own.role = Role::Assistant;
        own.raw = Some(ProviderRaw {
            provider: PROVIDER_ID.into(),
            model: "gpt-6-luna".into(),
            content: json!([{"type":"reasoning","id":"rs_1","encrypted_content":"ENC","summary":[]},{"type":"function_call","call_id":"call_1","name":"t","arguments":"{}"}]),
        });
        let results = Message::tool_results(vec![Part::ToolResult {
            tool_call_id: "call_1".into(),
            name: "t".into(),
            content: "nope".into(),
            is_error: true,
        }]);
        // A Claude reply with a tool call, from before the thread switched.
        let mut claude = Message::user("");
        claude.role = Role::Assistant;
        claude.parts = vec![
            Part::Thinking { text: "x".into() },
            Part::Text {
                text: "Looking".into(),
            },
            Part::ToolCall {
                id: "toolu_1".into(),
                name: "t".into(),
                input: json!({"a": 1}),
            },
        ];
        claude.raw = Some(ProviderRaw {
            provider: "anthropic".into(),
            model: "claude-haiku-5-5".into(),
            content: json!([]),
        });
        let req = ChatRequest {
            model: "gpt-6-luna".into(),
            system: Some("be brief".into()),
            messages: vec![Message::user("hi"), claude, own, results],
            tools: vec![super::super::ToolSpec {
                name: "t".into(),
                description: "a tool".into(),
                input_schema: json!({"type":"object","properties":{}}),
            }],
            drop_mismatched_thinking: false,
        };
        let body = build_body(&req);
        assert_eq!(body["instructions"], "be brief");
        assert_eq!(body["store"], false);
        assert_eq!(body["reasoning"]["summary"], "auto");
        assert_eq!(body["tools"][0]["type"], "function");
        assert_eq!(body["tools"][0]["parameters"]["type"], "object");
        let input = body["input"].as_array().unwrap();
        let types: Vec<&str> = input
            .iter()
            .map(|i| i["type"].as_str().or(i["role"].as_str()).unwrap())
            .collect();
        assert_eq!(
            types,
            vec![
                "user",
                "assistant",
                "function_call",
                "reasoning",
                "function_call",
                "function_call_output"
            ]
        );
        assert_eq!(input[0]["content"][0]["type"], "input_text");
        assert_eq!(input[2]["arguments"], "{\"a\":1}");
        assert_eq!(input[3]["encrypted_content"], "ENC");
        assert_eq!(input[5]["output"], "Error: nope");
    }

    #[test]
    fn url_accepts_v1_suffix() {
        let s = ProviderSettings {
            api_key: None,
            base_url: Some("http://localhost:9/v1/".into()),
        };
        assert_eq!(OpenAiProvider::url(&s), "http://localhost:9/v1/responses");
    }
}
