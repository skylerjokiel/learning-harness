//! End-to-end: drive the Harness against a fake Messages API served locally.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use harness_core::harness::ChatEvent;
use harness_core::settings::ProviderSettings;
use harness_core::{Harness, Part, ProviderRegistry, Settings};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

fn sse(events: &[Value]) -> String {
    events
        .iter()
        .map(|e| format!("event: {}\ndata: {}\n\n", e["type"].as_str().unwrap(), e))
        .collect()
}

fn reply(text: &str) -> String {
    sse(&[
        json!({"type":"message_start","message":{"model":"claude-opus-5-5","usage":{"input_tokens":7,"output_tokens":1}}}),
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

#[tokio::test]
async fn two_turns_stream_persist_and_replay() {
    let (base_url, seen) = fake_api(vec![reply("Hello!"), reply("Again!")]).await;
    let dir = tempfile::tempdir().unwrap();
    let h = Arc::new(Harness::open(dir.path(), ProviderRegistry::with_defaults()).unwrap());

    let mut settings = Settings::default();
    settings.allowed_models.clear(); // allow every model
    settings.default_model = "claude-opus-5-5".into();
    settings.decision.auto_route_new_threads = false; // see decision_model.rs
    settings.providers.insert(
        "anthropic".into(),
        ProviderSettings {
            api_key: Some("test-key".into()),
            base_url: Some(base_url),
        },
    );
    h.update_settings(settings).await.unwrap();

    let thread = h.create_thread().await.unwrap();
    let events = turn(&h, &thread.id, "Hi there\nsecond line").await;
    assert!(matches!(events[0], ChatEvent::Started { .. }));
    assert!(events
        .iter()
        .any(|e| matches!(e, ChatEvent::TextDelta { text, .. } if text == "Hello!")));
    match events.last().unwrap() {
        ChatEvent::Finished { message, .. } => {
            assert!(message.error.is_none(), "{:?}", message.error);
            assert_eq!(message.text(), "Hello!");
        }
        _ => unreachable!(),
    }

    turn(&h, &thread.id, "And again").await;

    // Persisted, titled, and in order.
    let saved = h.get_thread(&thread.id).unwrap();
    assert_eq!(saved.title, "Hi there");
    assert_eq!(saved.messages.len(), 4);
    assert_eq!(
        saved.messages[3].parts[0],
        Part::Thinking { text: "hmm".into() }
    );
    assert!(!h.is_running(&thread.id));

    // Headers and body of the second request: the first reply is replayed
    // with its thinking signature intact.
    let seen = seen.lock().unwrap();
    let (head, body) = &seen[1];
    let head = head.to_ascii_lowercase();
    assert!(head.contains("x-api-key: test-key"));
    assert!(head.contains("anthropic-version: 2026-10-21"));
    assert!(head.contains("anthropic-beta: server-side-fallback-2026-07-01"));
    assert_eq!(body["model"], "claude-opus-5-5");
    assert_eq!(body["stream"], true);
    let msgs = body["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 3);
    assert_eq!(msgs[1]["role"], "assistant");
    assert_eq!(msgs[1]["content"][0]["signature"], "SIG");
    assert_eq!(msgs[2]["content"][0]["text"], "And again");
}

#[tokio::test]
async fn api_error_becomes_failed_message() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut tmp = [0u8; 8192];
        let _ = sock.read(&mut tmp).await;
        let body = r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#;
        let resp = format!("HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}", body.len(), body);
        sock.write_all(resp.as_bytes()).await.unwrap();
    });

    let dir = tempfile::tempdir().unwrap();
    let h = Arc::new(Harness::open(dir.path(), ProviderRegistry::with_defaults()).unwrap());
    let mut settings = Settings::default();
    settings.decision.auto_route_new_threads = false;
    settings.providers.insert(
        "anthropic".into(),
        ProviderSettings {
            api_key: Some("bad".into()),
            base_url: Some(format!("http://{addr}")),
        },
    );
    h.update_settings(settings).await.unwrap();
    let thread = h.create_thread().await.unwrap();
    let events = turn(&h, &thread.id, "hello").await;
    match events.last().unwrap() {
        ChatEvent::Finished { message, .. } => {
            let err = message.error.as_deref().unwrap();
            assert!(
                err.contains("401") && err.contains("invalid x-api-key"),
                "{err}"
            );
        }
        _ => unreachable!(),
    }
    // The failed reply is stored but not part of the history sent next time.
    let saved = h.get_thread(&thread.id).unwrap();
    assert_eq!(saved.messages.len(), 2);
    assert_eq!(saved.history().count(), 1);
}

#[tokio::test]
async fn missing_key_is_reported_before_sending() {
    let dir = tempfile::tempdir().unwrap();
    let h = Arc::new(Harness::open(dir.path(), ProviderRegistry::with_defaults()).unwrap());
    if std::env::var("ANTHROPIC_API_KEY").is_ok() {
        return; // environment provides a key; nothing to check
    }
    let thread = h.create_thread().await.unwrap();
    let r = h.send_message(&thread.id, "hi", Arc::new(|_| {})).await;
    assert!(r.is_err());
    assert!(h.get_thread(&thread.id).unwrap().messages.is_empty());
}

#[tokio::test]
async fn allowlist_blocks_other_models() {
    let dir = tempfile::tempdir().unwrap();
    let h = Arc::new(Harness::open(dir.path(), ProviderRegistry::with_defaults()).unwrap());
    let mut settings = Settings::default();
    settings.providers.insert(
        "anthropic".into(),
        ProviderSettings {
            api_key: Some("k".into()),
            base_url: Some("http://127.0.0.1:9".into()),
        },
    );
    h.update_settings(settings.clone()).await.unwrap();

    // New threads use Haiku; switching to Opus is refused.
    let thread = h.create_thread().await.unwrap();
    assert_eq!(thread.model, "claude-haiku-5-5");
    let r = h
        .set_thread_model(&thread.id, "anthropic", "claude-opus-5-5")
        .await;
    assert!(matches!(r, Err(harness_core::Error::ModelNotAllowed(_))));

    // A default outside the allowlist is rejected.
    settings.default_model = "claude-opus-5-5".into();
    assert!(h.update_settings(settings).await.is_err());

    // A thread saved with Opus earlier can't send while Opus is disallowed.
    let mut s = h.settings().await;
    s.allowed_models.clear();
    h.update_settings(s.clone()).await.unwrap();
    h.set_thread_model(&thread.id, "anthropic", "claude-opus-5-5")
        .await
        .unwrap();
    s.allowed_models = vec!["claude-haiku-5-5".into()];
    h.update_settings(s).await.unwrap();
    let r = h.send_message(&thread.id, "hi", Arc::new(|_| {})).await;
    assert!(matches!(r, Err(harness_core::Error::ModelNotAllowed(_))));
    assert!(h.get_thread(&thread.id).unwrap().messages.is_empty());
}
