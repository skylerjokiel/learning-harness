//! Google's Gemini models, through the Gemini API's `streamGenerateContent`
//! (`POST /v1beta/models/{model}:streamGenerateContent?alt=sse`).
//!
//! Like the other providers this talks raw HTTP and reads the SSE stream
//! itself. The pieces:
//!
//! * [`build_body`] turns a [`ChatRequest`] into the request body;
//! * [`Accumulator`] consumes the streamed chunks, emits deltas for the UI,
//!   and rebuilds the reply's parts so they can be replayed unchanged.
//!
//! How Gemini differs from Claude's Messages API, for the curious: turns are
//! `user` and `model` *contents* made of *parts*; reasoning comes back as
//! parts marked `thought: true`, and a `thoughtSignature` (an encrypted
//! record of the reasoning) rides on whichever part it arrived with. Those
//! signatures must be sent back on the same parts, or a tool-calling turn is
//! refused. Each streamed chunk is a complete JSON response holding only the
//! new parts; there are no named events and no explicit "stop" event.

use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{json, Map, Value};
use uuid::Uuid;

use super::sse::{SseEvent, SseParser};
use super::{
    api_error, ChatRequest, Completion, EventStream, ModelInfo, Pricing, Provider, ProviderInfo,
    StreamEvent,
};
use crate::settings::ProviderSettings;
use crate::thread::{Message, Part, ProviderRaw, Role, Usage};
use crate::{Error, Result};

pub const PROVIDER_ID: &str = "google";
pub const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com";
pub const API_KEY_ENV: &str = "GEMINI_API_KEY";
/// Also read, as Google's own SDKs do.
pub const ALT_API_KEY_ENV: &str = "GOOGLE_API_KEY";
pub const BASE_URL_ENV: &str = "GEMINI_BASE_URL";
pub const DEFAULT_MODEL: &str = "gemini-4-argon";
/// Cheapest model, the one to allow for testing.
pub const TEST_MODEL: &str = "gemini-3.5-flash-lite";
pub const MAX_OUTPUT_TOKENS: u32 = 65_536;
pub const CONTEXT_WINDOW: u64 = 1_048_576;
/// Ids the harness makes up for function calls that came without one.
/// They are never sent back to Gemini.
const LOCAL_ID_PREFIX: &str = "harness-call-";
/// Google's documented placeholder for a function call that has no real
/// signature (one that another provider made, for example).
pub const SKIP_SIGNATURE: &str = "skip_thought_signature_validator";

struct Model {
    id: &'static str,
    name: &'static str,
    /// List prices, US dollars per million input / output / cached input tokens.
    price: (f64, f64, f64),
}

const MODELS: &[Model] = &[
    Model {
        id: "gemini-4-argon",
        name: "Gemini 4 Argon",
        price: (4.0, 20.0, 0.20),
    },
    Model {
        id: "gemini-3.8-flash",
        name: "Gemini 3.8 Flash",
        price: (0.75, 3.75, 0.075),
    },
    Model {
        id: "gemini-3.5-flash-lite",
        name: "Gemini 3.5 Flash-Lite",
        price: (0.30, 2.50, 0.03),
    },
];

pub struct GeminiProvider {
    http: reqwest::Client,
}

impl GeminiProvider {
    pub fn new() -> Self {
        Self {
            http: reqwest::Client::new(),
        }
    }

    fn api_key(settings: &ProviderSettings) -> Option<String> {
        super::api_key(settings, &[API_KEY_ENV, ALT_API_KEY_ENV])
    }

    fn url(settings: &ProviderSettings, model: &str) -> String {
        format!(
            "{}/v1beta/models/{model}:streamGenerateContent?alt=sse",
            super::base_url(settings, BASE_URL_ENV, DEFAULT_BASE_URL)
        )
    }
}

impl Default for GeminiProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Provider for GeminiProvider {
    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            id: PROVIDER_ID.into(),
            display_name: "Gemini (Google)".into(),
            default_model: DEFAULT_MODEL.into(),
            models: MODELS
                .iter()
                .map(|m| ModelInfo {
                    id: m.id.into(),
                    display_name: m.name.into(),
                    context_window: Some(CONTEXT_WINDOW),
                    max_output_tokens: Some(MAX_OUTPUT_TOKENS as u64),
                    pricing: Some(Pricing {
                        input: m.price.0,
                        output: m.price.1,
                        // Gemini bills cache storage by the hour rather than
                        // writes; count a write as plain input.
                        cache_write: m.price.0,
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
            .post(Self::url(settings, &request.model))
            .header("x-goog-api-key", key)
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
            // Gemini has no "done" event: the reply ends when the connection
            // does, after a chunk with a finishReason.
            while let Some(chunk) = bytes.next().await {
                let chunk = chunk?;
                for ev in parser.push(&chunk) {
                    for out in acc.handle(&ev)? {
                        yield out;
                    }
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
            "url": Self::url(settings, &request.model),
            "headers": {
                "x-goog-api-key": "(hidden)",
                "content-type": "application/json",
            },
            "body": build_body(request),
        }))
    }
}

/// Build the `generateContent` request body.
pub fn build_body(request: &ChatRequest) -> Value {
    let mut contents: Vec<Value> = Vec::new();
    for msg in &request.messages {
        let role = match msg.role {
            Role::User => "user",
            Role::Assistant => "model",
        };
        let parts = message_parts(msg);
        if parts.is_empty() {
            continue;
        }
        // Fold runs of the same role into one turn, as for Claude.
        if let Some(last) = contents.last_mut() {
            if last["role"] == role {
                last["parts"].as_array_mut().unwrap().extend(parts);
                continue;
            }
        }
        contents.push(json!({ "role": role, "parts": parts }));
    }

    let mut body = Map::new();
    if let Some(system) = request.system.as_ref().filter(|s| !s.trim().is_empty()) {
        body.insert(
            "systemInstruction".into(),
            json!({ "parts": [{ "text": system }] }),
        );
    }
    if !request.tools.is_empty() {
        let decls: Vec<Value> = request
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    // Takes full JSON Schema, unlike `parameters` (an OpenAPI
                    // subset that many MCP tools' schemas don't fit).
                    "parametersJsonSchema": t.input_schema,
                })
            })
            .collect();
        body.insert("tools".into(), json!([{ "functionDeclarations": decls }]));
    }
    body.insert(
        "generationConfig".into(),
        json!({
            "maxOutputTokens": MAX_OUTPUT_TOKENS,
            // The model picks how much to think; ask for readable summaries
            // of it so the UI can show reasoning as it streams.
            "thinkingConfig": { "includeThoughts": true },
        }),
    );
    body.insert("contents".into(), Value::Array(contents));
    Value::Object(body)
}

/// Parts for one stored message. Gemini's own replies are replayed from
/// their raw parts (thought signatures included); anything else is rebuilt.
fn message_parts(msg: &Message) -> Vec<Value> {
    if let Some(raw) = &msg.raw {
        if raw.provider == PROVIDER_ID {
            if let Some(parts) = raw.content.as_array() {
                return parts
                    .iter()
                    .filter(|p| {
                        // An empty text part is only worth sending for the
                        // signature it carries.
                        !(p["text"].as_str() == Some("") && p.get("thoughtSignature").is_none())
                    })
                    .cloned()
                    .collect();
            }
        }
    }
    let mut out = Vec::new();
    // Function results come first in a user turn, in the order of the calls.
    for p in &msg.parts {
        if let Part::ToolResult {
            tool_call_id,
            name,
            content,
            is_error,
        } = p
        {
            let response = if *is_error {
                json!({ "error": content })
            } else {
                json!({ "result": content })
            };
            let mut fr = json!({ "name": name, "response": response });
            if !tool_call_id.starts_with(LOCAL_ID_PREFIX) {
                fr["id"] = json!(tool_call_id);
            }
            out.push(json!({ "functionResponse": fr }));
        }
    }
    let mut signed = false;
    for p in &msg.parts {
        match p {
            Part::Text { text } if !text.is_empty() => {
                out.push(json!({ "text": super::user_text(msg, text) }))
            }
            Part::ToolCall { id, name, input } => {
                let mut fc = json!({ "name": name, "args": input });
                if !id.starts_with(LOCAL_ID_PREFIX) {
                    fc["id"] = json!(id);
                }
                let mut part = json!({ "functionCall": fc });
                // Another provider's call has no signature; the first call of
                // a step needs one, so send Google's placeholder.
                if !signed {
                    part["thoughtSignature"] = json!(SKIP_SIGNATURE);
                    signed = true;
                }
                out.push(part);
            }
            _ => {}
        }
    }
    out
}

/// Rebuilds the reply from streamed chunks.
#[derive(Debug)]
pub struct Accumulator {
    model: String,
    parts: Vec<Value>,
    finish_reason: Option<String>,
    block_reason: Option<String>,
    usage: Usage,
}

impl Accumulator {
    pub fn new(model: String) -> Self {
        Self {
            model,
            parts: Vec::new(),
            finish_reason: None,
            block_reason: None,
            usage: Usage::default(),
        }
    }

    /// Whether a chunk said why the reply ended.
    pub fn is_done(&self) -> bool {
        self.finish_reason.is_some() || self.block_reason.is_some()
    }

    pub fn handle(&mut self, ev: &SseEvent) -> Result<Vec<StreamEvent>> {
        if ev.data.is_empty() {
            return Ok(vec![]);
        }
        let data: Value = serde_json::from_str(&ev.data)?;
        if data["error"].is_object() {
            let e = &data["error"];
            return Err(Error::Stream(format!(
                "{}: {}",
                e["status"].as_str().unwrap_or("error"),
                e["message"].as_str().unwrap_or("unknown error")
            )));
        }
        if let Some(v) = data["modelVersion"].as_str() {
            self.model = v.to_string();
        }
        if let Some(r) = data["promptFeedback"]["blockReason"].as_str() {
            self.block_reason = Some(r.to_string());
        }
        let u = &data["usageMetadata"];
        if u.is_object() {
            let n = |k: &str| u[k].as_u64().unwrap_or(0);
            // Each chunk reports the totals so far, so keep the latest.
            self.usage = Usage {
                input_tokens: n("promptTokenCount"),
                output_tokens: n("candidatesTokenCount") + n("thoughtsTokenCount"),
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: n("cachedContentTokenCount"),
            };
        }
        let mut out = Vec::new();
        let cand = &data["candidates"][0];
        for part in cand["content"]["parts"].as_array().into_iter().flatten() {
            if let Some(text) = part["text"].as_str() {
                if !text.is_empty() {
                    out.push(if part["thought"] == true {
                        StreamEvent::ThinkingDelta { text: text.into() }
                    } else {
                        StreamEvent::TextDelta { text: text.into() }
                    });
                }
            }
            self.add_part(part.clone());
        }
        if let Some(r) = cand["finishReason"].as_str() {
            self.finish_reason = Some(r.to_string());
        }
        Ok(out)
    }

    /// Keep a streamed part. Consecutive pieces of text (or of thought) are
    /// joined into one part, as long as neither carries a signature: a
    /// signature has to go back on the part it came with.
    fn add_part(&mut self, mut part: Value) {
        if part["functionCall"].is_object() && part["functionCall"]["id"].is_null() {
            part["functionCall"]["localId"] = json!(format!("{LOCAL_ID_PREFIX}{}", Uuid::new_v4()));
        }
        let joinable = |p: &Value| p["text"].is_string() && p.get("thoughtSignature").is_none();
        if let Some(last) = self.parts.last_mut() {
            if joinable(last) && joinable(&part) && last["thought"] == part["thought"] {
                let joined = format!(
                    "{}{}",
                    last["text"].as_str().unwrap_or(""),
                    part["text"].as_str().unwrap_or("")
                );
                last["text"] = json!(joined);
                return;
            }
        }
        self.parts.push(part);
    }

    pub fn into_completion(mut self) -> Completion {
        let mut parts = Vec::new();
        let mut calls = false;
        for p in &mut self.parts {
            if let Some(text) = p["text"].as_str().filter(|t| !t.is_empty()) {
                parts.push(if p["thought"] == true {
                    Part::Thinking { text: text.into() }
                } else {
                    Part::Text { text: text.into() }
                });
            } else if p["functionCall"].is_object() {
                calls = true;
                let fc = p["functionCall"].as_object_mut().unwrap();
                // A made-up id stays out of what is replayed to Gemini.
                let local = fc.remove("localId");
                let id = fc
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| local.and_then(|v| v.as_str().map(str::to_string)))
                    .unwrap_or_default();
                parts.push(Part::ToolCall {
                    id,
                    name: fc
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    input: fc
                        .get("args")
                        .filter(|a| a.is_object())
                        .cloned()
                        .unwrap_or_else(|| json!({})),
                });
            }
        }
        let error = if let Some(r) = &self.block_reason {
            Some(format!("Gemini blocked this request ({r})."))
        } else {
            match self.finish_reason.as_deref() {
                Some("STOP") | Some("MAX_TOKENS") | None => None,
                Some(r) => Some(format!("Gemini stopped early ({r}).")),
            }
        };
        let stop_reason = if calls {
            Some("tool_use".to_string())
        } else {
            self.finish_reason.map(|r| r.to_ascii_lowercase())
        };
        Completion {
            raw: Some(ProviderRaw {
                provider: PROVIDER_ID.into(),
                model: self.model.clone(),
                content: Value::Array(self.parts),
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
            event: None,
            data: data.to_string(),
        }
    }

    fn run(chunks: Vec<Value>) -> (Vec<StreamEvent>, Completion) {
        let mut acc = Accumulator::new("gemini-3.5-flash-lite".into());
        let mut out = Vec::new();
        for c in chunks {
            out.extend(acc.handle(&ev(c)).unwrap());
        }
        assert!(acc.is_done());
        (out, acc.into_completion())
    }

    #[test]
    fn streams_thoughts_and_text_and_keeps_signatures() {
        let (out, c) = run(vec![
            json!({"candidates":[{"content":{"role":"model","parts":[{"text":"Let me ","thought":true}]}}],"modelVersion":"gemini-3.5-flash-lite"}),
            json!({"candidates":[{"content":{"role":"model","parts":[{"text":"think.","thought":true}]}}]}),
            json!({"candidates":[{"content":{"role":"model","parts":[{"text":"Hello"}]}}]}),
            json!({"candidates":[{"content":{"role":"model","parts":[{"text":" there"}]}}]}),
            json!({"candidates":[{"content":{"role":"model","parts":[{"text":"","thoughtSignature":"SIG"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":12,"candidatesTokenCount":4,"thoughtsTokenCount":9,"cachedContentTokenCount":2}}),
        ]);
        assert_eq!(out.len(), 4);
        assert!(matches!(&out[0], StreamEvent::ThinkingDelta { text } if text == "Let me "));
        assert!(matches!(&out[2], StreamEvent::TextDelta { text } if text == "Hello"));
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
        assert_eq!(c.stop_reason.as_deref(), Some("stop"));
        assert_eq!(
            c.usage,
            Usage {
                input_tokens: 12,
                output_tokens: 13,
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 2,
            }
        );
        let raw = c.raw.unwrap().content;
        assert_eq!(raw.as_array().unwrap().len(), 3);
        assert_eq!(raw[2]["thoughtSignature"], "SIG");
        assert!(c.error.is_none());
    }

    #[test]
    fn function_calls_get_ids_that_stay_local() {
        let (_, c) = run(vec![
            json!({"candidates":[{"content":{"role":"model","parts":[
            {"functionCall":{"name":"list_threads","args":{"limit":2}},"thoughtSignature":"SIG"},
            {"functionCall":{"name":"read_log","args":{},"id":"fc-9"}}
        ]},"finishReason":"STOP"}]}),
        ]);
        assert_eq!(c.stop_reason.as_deref(), Some("tool_use"));
        let ids: Vec<String> = c
            .parts
            .iter()
            .filter_map(|p| match p {
                Part::ToolCall { id, .. } => Some(id.clone()),
                _ => None,
            })
            .collect();
        assert!(ids[0].starts_with(LOCAL_ID_PREFIX));
        assert_eq!(ids[1], "fc-9");
        let raw = c.raw.unwrap().content;
        assert!(raw[0]["functionCall"].get("localId").is_none());
        assert!(raw[0]["functionCall"].get("id").is_none());
        assert_eq!(raw[0]["thoughtSignature"], "SIG");

        // The results go back without the made-up id.
        let results = Message::tool_results(vec![
            Part::ToolResult {
                tool_call_id: ids[0].clone(),
                name: "list_threads".into(),
                content: "[]".into(),
                is_error: false,
            },
            Part::ToolResult {
                tool_call_id: "fc-9".into(),
                name: "read_log".into(),
                content: "denied".into(),
                is_error: true,
            },
        ]);
        let parts = message_parts(&results);
        assert_eq!(
            parts[0],
            json!({"functionResponse":{"name":"list_threads","response":{"result":"[]"}}})
        );
        assert_eq!(parts[1]["functionResponse"]["id"], "fc-9");
        assert_eq!(parts[1]["functionResponse"]["response"]["error"], "denied");
    }

    #[test]
    fn blocked_and_errors() {
        let (_, c) = run(vec![
            json!({"promptFeedback":{"blockReason":"SAFETY"},"usageMetadata":{"promptTokenCount":3}}),
        ]);
        assert!(c.error.unwrap().contains("SAFETY"));

        let mut acc = Accumulator::new("m".into());
        let r = acc.handle(&ev(
            json!({"error":{"code":429,"message":"Quota","status":"RESOURCE_EXHAUSTED"}}),
        ));
        assert!(matches!(r, Err(Error::Stream(m)) if m.contains("Quota")));
    }

    #[test]
    fn body_shape_and_other_providers_calls() {
        let mut claude = Message::user("");
        claude.role = Role::Assistant;
        claude.parts = vec![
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
        let mut own = Message::user("");
        own.role = Role::Assistant;
        own.raw = Some(ProviderRaw {
            provider: PROVIDER_ID.into(),
            model: "gemini-3.5-flash-lite".into(),
            content: json!([{"text":"ok"},{"text":"","thoughtSignature":"S"},{"text":""}]),
        });
        let req = ChatRequest {
            model: "gemini-3.5-flash-lite".into(),
            system: Some("be brief".into()),
            messages: vec![
                Message::user("hi"),
                claude,
                Message::tool_results(vec![Part::ToolResult {
                    tool_call_id: "toolu_1".into(),
                    name: "t".into(),
                    content: "done".into(),
                    is_error: false,
                }]),
                Message::user("and?"),
                own,
            ],
            tools: vec![super::super::ToolSpec {
                name: "t".into(),
                description: "a tool".into(),
                input_schema: json!({"type":"object","properties":{}}),
            }],
            drop_mismatched_thinking: false,
        };
        let body = build_body(&req);
        assert_eq!(body["systemInstruction"]["parts"][0]["text"], "be brief");
        assert_eq!(
            body["tools"][0]["functionDeclarations"][0]["parametersJsonSchema"]["type"],
            "object"
        );
        assert_eq!(
            body["generationConfig"]["thinkingConfig"]["includeThoughts"],
            true
        );
        let contents = body["contents"].as_array().unwrap();
        let roles: Vec<&str> = contents
            .iter()
            .map(|c| c["role"].as_str().unwrap())
            .collect();
        assert_eq!(roles, vec!["user", "model", "user", "model"]);
        let call = &contents[1]["parts"][1];
        assert_eq!(call["functionCall"]["id"], "toolu_1");
        assert_eq!(call["thoughtSignature"], SKIP_SIGNATURE);
        // Tool results and the next text fold into one user turn.
        assert_eq!(contents[2]["parts"].as_array().unwrap().len(), 2);
        assert_eq!(contents[2]["parts"][0]["functionResponse"]["id"], "toolu_1");
        // Own raw parts replayed, minus the empty unsigned one.
        assert_eq!(
            contents[3]["parts"],
            json!([{"text":"ok"},{"text":"","thoughtSignature":"S"}])
        );
    }
}
