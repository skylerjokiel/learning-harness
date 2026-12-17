//! End-to-end for the OpenAI and Gemini providers: drive the Harness through a
//! tool call and a reply against fake APIs served locally.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use harness_core::harness::ChatEvent;
use harness_core::settings::ProviderSettings;
use harness_core::{Harness, Part, ProviderRegistry, Settings};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

fn data_lines(events: &[Value]) -> String {
    events.iter().map(|e| format!("data: {e}\n\n")).collect()
}

fn named_events(events: &[Value]) -> String {
    events
        .iter()
        .map(|e| format!("event: {}\ndata: {}\n\n", e["type"].as_str().unwrap(), e))
        .collect()
}

/// Serves each request with the next canned SSE body; records request bodies.
async fn fake_api(bodies: Vec<String>) -> (String, Arc<Mutex<Vec<(String, Value)>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    tokio::spawn(async move {
        for body in bodies {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            // Read headers + body (Content-Length).
            let (head, req_body) = loop {
                let n = sock.read(&mut tmp).await.unwrap();
                buf.extend_from_slice(&tmp[..n]);
                let s = String::from_utf8_lossy(&buf).to_string();
                if let Some(i) = s.find("\r\n\r\n") {
                    let head = s[..i].to_string();
                    let len: usize = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse().unwrap())
                        })
                        .unwrap_or(0);
                    while buf.len() < i + 4 + len {
                        let n = sock.read(&mut tmp).await.unwrap();
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    break (
                        head,
                        String::from_utf8_lossy(&buf[i + 4..i + 4 + len]).to_string(),
                    );
                }
            };
            seen2
                .lock()
                .unwrap()
                .push((head, serde_json::from_str(&req_body).unwrap()));
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            sock.shutdown().await.ok();
        }
    });
    (format!("http://{addr}"), seen)
}

async fn turn(h: &Arc<Harness>, thread: &str, text: &str) -> Vec<ChatEvent> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    h.send_message(
        thread,
        text,
        Arc::new(move |e| {
            let _ = tx.send(e);
        }),
    )
    .await
    .unwrap();
    let mut events = Vec::new();
    loop {
        let e = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .unwrap()
            .unwrap();
        let done = matches!(e, ChatEvent::Finished { .. });
        events.push(e);
        if done {
            return events;
        }
    }
}

async fn harness(provider: &str, model: &str, base_url: String) -> Arc<Harness> {
    let dir = tempfile::tempdir().unwrap().keep();
    let h = Arc::new(Harness::open(&dir, ProviderRegistry::with_defaults()).unwrap());
    let mut settings = Settings {
        allowed_models: vec![model.into(), "claude-haiku-5-5".into()],
        default_provider: provider.into(),
        default_model: model.into(),
        ..Settings::default()
    };
    settings.providers.insert(
        provider.into(),
        ProviderSettings {
            api_key: Some("test-key".into()),
            base_url: Some(base_url),
        },
    );
    h.update_settings(settings).await.unwrap();
    h
}

fn openai_status_call() -> String {
    let reasoning = json!({"type":"reasoning","id":"rs_1","encrypted_content":"ENC","summary":[{"type":"summary_text","text":"Set it."}]});
    let call = json!({"type":"function_call","id":"fc_1","call_id":"call_1","name":"set_status","arguments":"{\"status\":\"Inspecting\"}","status":"completed"});
    named_events(&[
        json!({"type":"response.created","response":{"model":"gpt-6-luna","status":"in_progress"}}),
        json!({"type":"response.reasoning_summary_part.added","output_index":0,"summary_index":0}),
        json!({"type":"response.reasoning_summary_text.delta","output_index":0,"delta":"Set it."}),
        json!({"type":"response.output_item.done","output_index":0,"item":reasoning}),
        json!({"type":"response.output_item.done","output_index":1,"item":call}),
        json!({"type":"response.completed","response":{"model":"gpt-6-luna","status":"completed","output":[reasoning, call],"usage":{"input_tokens":50,"input_tokens_details":{"cached_tokens":10},"output_tokens":20}}}),
    ])
}

fn openai_reply(text: &str) -> String {
    let msg = json!({"type":"message","id":"msg_1","role":"assistant","status":"completed","content":[{"type":"output_text","text":text,"annotations":[]}]});
    named_events(&[
        json!({"type":"response.created","response":{"model":"gpt-6-luna","status":"in_progress"}}),
        json!({"type":"response.output_text.delta","output_index":0,"delta":text}),
        json!({"type":"response.output_item.done","output_index":0,"item":msg}),
        json!({"type":"response.completed","response":{"model":"gpt-6-luna","status":"completed","output":[msg],"usage":{"input_tokens":80,"output_tokens":5}}}),
    ])
}

#[tokio::test]
async fn openai_tool_call_and_reply() {
    let (base_url, seen) = fake_api(vec![openai_status_call(), openai_reply("Done.")]).await;
    let h = harness("openai", "gpt-6-luna", base_url).await;
    let thread = h.create_thread().await.unwrap();
    assert_eq!(thread.provider, "openai");
    let events = turn(&h, &thread.id, "Set your status").await;
    assert!(events
        .iter()
        .any(|e| matches!(e, ChatEvent::ThinkingDelta { text, .. } if text == "Set it.")));

    let saved = h.get_thread(&thread.id).unwrap();
    assert_eq!(saved.messages.len(), 4, "user, call, results, reply");
    let (first, last) = (&saved.messages[1], &saved.messages[3]);
    assert!(last.error.is_none(), "{:?}", last.error);
    assert_eq!(last.text(), "Done.");
    assert_eq!(first.usage.as_ref().unwrap().cache_read_input_tokens, 10);
    assert!(
        matches!(&saved.messages[2].parts[0], Part::ToolResult { tool_call_id, is_error: false, .. } if tool_call_id == "call_1")
    );
    let t1 = first.trace.as_ref().unwrap();
    assert_eq!(t1.request.max_tokens, Some(64_000));
    assert_eq!(t1.request.thinking.as_ref().unwrap()["summary"], "auto");
    assert_eq!(t1.tool_runs[0].name, "set_status");

    let seen = seen.lock().unwrap().clone();
    let (head, body) = &seen[1];
    let head = head.to_ascii_lowercase();
    assert!(head.starts_with("post /v1/responses "), "{head}");
    assert!(head.contains("authorization: bearer test-key"));
    let input = body["input"].as_array().unwrap();
    assert_eq!(input[1]["encrypted_content"], "ENC", "reasoning replayed");
    assert_eq!(input[2]["call_id"], "call_1");
    assert_eq!(input[3]["type"], "function_call_output");
    assert_eq!(input[3]["call_id"], "call_1");

    // The inspector rebuilds exactly what was sent.
    for (i, m) in [(0, first), (1, last)] {
        let rebuilt = h.inspect_request(&thread.id, &m.id).await.unwrap();
        assert_eq!(rebuilt["request"]["body"], seen[i].1, "request {i}");
        assert_eq!(
            rebuilt["request"]["headers"]["authorization"],
            "Bearer (hidden)"
        );
    }
}

fn gemini_status_call() -> String {
    data_lines(&[
        json!({"candidates":[{"content":{"role":"model","parts":[{"text":"Set it.","thought":true}]}}],"modelVersion":"gemini-3.5-flash-lite"}),
        json!({"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"name":"set_status","args":{"status":"Inspecting"}},"thoughtSignature":"SIG"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":40,"candidatesTokenCount":6,"thoughtsTokenCount":4},"modelVersion":"gemini-3.5-flash-lite"}),
    ])
}

fn gemini_reply(text: &str) -> String {
    data_lines(&[
        json!({"candidates":[{"content":{"role":"model","parts":[{"text":text}]}}]}),
        json!({"candidates":[{"content":{"role":"model","parts":[{"text":"","thoughtSignature":"SIG2"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":60,"candidatesTokenCount":2}}),
    ])
}

#[tokio::test]
async fn gemini_tool_call_and_reply() {
    let (base_url, seen) = fake_api(vec![gemini_status_call(), gemini_reply("Done.")]).await;
    let h = harness("google", "gemini-3.5-flash-lite", base_url).await;
    let thread = h.create_thread().await.unwrap();
    turn(&h, &thread.id, "Set your status").await;

    let saved = h.get_thread(&thread.id).unwrap();
    assert_eq!(saved.messages.len(), 4, "user, call, results, reply");
    let (first, last) = (&saved.messages[1], &saved.messages[3]);
    assert!(last.error.is_none(), "{:?}", last.error);
    assert_eq!(last.text(), "Done.");
    assert_eq!(
        first.parts[0],
        Part::Thinking {
            text: "Set it.".into()
        }
    );
    assert_eq!(first.usage.as_ref().unwrap().output_tokens, 10);
    let t1 = first.trace.as_ref().unwrap();
    assert_eq!(t1.request.max_tokens, Some(65_536));
    assert_eq!(
        t1.request.thinking.as_ref().unwrap()["includeThoughts"],
        true
    );
    assert_eq!(t1.tool_runs[0].name, "set_status");
    assert!(!t1.tool_runs[0].is_error);

    let seen = seen.lock().unwrap().clone();
    let (head, body) = &seen[1];
    let head = head.to_ascii_lowercase();
    assert!(
        head.starts_with(
            "post /v1beta/models/gemini-3.5-flash-lite:streamgeneratecontent?alt=sse "
        ),
        "{head}"
    );
    assert!(head.contains("x-goog-api-key: test-key"));
    let contents = body["contents"].as_array().unwrap();
    assert_eq!(contents.len(), 3);
    let call = &contents[1]["parts"][1];
    assert_eq!(
        call["thoughtSignature"], "SIG",
        "signature replayed on its part"
    );
    assert!(call["functionCall"].get("id").is_none());
    assert_eq!(
        contents[2]["parts"][0]["functionResponse"]["name"],
        "set_status"
    );

    for (i, m) in [(0, first), (1, last)] {
        let rebuilt = h.inspect_request(&thread.id, &m.id).await.unwrap();
        assert_eq!(rebuilt["request"]["body"], seen[i].1, "request {i}");
    }
}

fn claude_reply(text: &str) -> String {
    named_events(&[
        json!({"type":"message_start","message":{"model":"claude-haiku-5-5","usage":{"input_tokens":7,"output_tokens":1}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hmm"}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"SIG"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":text}}),
        json!({"type":"content_block_stop","index":1}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}),
        json!({"type":"message_stop"}),
    ])
}

#[tokio::test]
async fn a_thread_can_switch_from_claude_to_gemini() {
    let (claude_url, _) = fake_api(vec![claude_reply("From Claude.")]).await;
    let (gemini_url, seen) = fake_api(vec![gemini_reply("From Gemini.")]).await;
    let h = harness("google", "gemini-3.5-flash-lite", gemini_url).await;
    let mut settings = h.settings().await;
    settings.providers.insert(
        "anthropic".into(),
        ProviderSettings {
            api_key: Some("k".into()),
            base_url: Some(claude_url),
        },
    );
    h.update_settings(settings).await.unwrap();

    let thread = h.create_thread().await.unwrap();
    h.set_thread_model(&thread.id, "anthropic", "claude-haiku-5-5")
        .await
        .unwrap();
    turn(&h, &thread.id, "One").await;
    h.set_thread_model(&thread.id, "google", "gemini-3.5-flash-lite")
        .await
        .unwrap();
    turn(&h, &thread.id, "Two").await;

    let saved = h.get_thread(&thread.id).unwrap();
    assert_eq!(saved.messages[3].text(), "From Gemini.");
    assert_eq!(saved.messages[3].provider.as_deref(), Some("google"));
    // Claude's reply reaches Gemini as plain text: no thinking, no signature.
    let body = &seen.lock().unwrap()[0].1;
    let contents = body["contents"].as_array().unwrap();
    assert_eq!(contents.len(), 3);
    assert_eq!(
        contents[0]["parts"].as_array().unwrap().last().unwrap()["text"],
        "One"
    );
    assert_eq!(
        contents[1],
        json!({"role":"model","parts":[{"text":"From Claude."}]})
    );
    assert_eq!(contents[2], json!({"role":"user","parts":[{"text":"Two"}]}));
}

#[tokio::test]
async fn new_providers_report_missing_keys() {
    let dir = tempfile::tempdir().unwrap();
    let h = Harness::open(dir.path(), ProviderRegistry::with_defaults()).unwrap();
    let ids: Vec<String> = h.providers().into_iter().map(|p| p.id).collect();
    assert_eq!(ids, vec!["anthropic", "google", "openai"]);
    if std::env::var("OPENAI_API_KEY").is_err() {
        let why = h.provider_status("openai").await.unwrap().unwrap();
        assert!(why.contains("OPENAI_API_KEY"), "{why}");
    }
    if std::env::var("GEMINI_API_KEY").is_err() && std::env::var("GOOGLE_API_KEY").is_err() {
        let why = h.provider_status("google").await.unwrap().unwrap();
        assert!(why.contains("GEMINI_API_KEY"), "{why}");
    }
}
