//! End-to-end: primary threads, sub-threads and the family log, against a
//! fake Messages API that answers each request with a scripted reply.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use harness_core::harness::ChatEvent;
use harness_core::log::LogKind;
use harness_core::settings::ProviderSettings;
use harness_core::{Harness, InboundKind, Part, ProviderRegistry, Settings};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn sse(events: &[Value]) -> String {
    events
        .iter()
        .map(|e| format!("event: {}\ndata: {}\n\n", e["type"].as_str().unwrap(), e))
        .collect()
}

fn text_reply(text: &str) -> String {
    sse(&[
        json!({"type":"message_start","message":{"model":"claude-haiku-5-5","usage":{"input_tokens":5,"output_tokens":1}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}}),
        json!({"type":"message_stop"}),
    ])
}

fn tool_reply(id: &str, name: &str, input: Value) -> String {
    sse(&[
        json!({"type":"message_start","message":{"model":"claude-haiku-5-5","usage":{"input_tokens":5,"output_tokens":1}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"I should ask."}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"SIG"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":id,"name":name,"input":{}}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":input.to_string()}}),
        json!({"type":"content_block_stop","index":1}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":9}}),
        json!({"type":"message_stop"}),
    ])
}

type Responder = Arc<dyn Fn(&Value) -> String + Send + Sync>;

/// Serves every request, concurrently, with `respond(body)`. Records bodies.
async fn fake_api(respond: Responder) -> (String, Arc<Mutex<Vec<Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (respond, seen) = (respond.clone(), seen2.clone());
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 8192];
                let body = loop {
                    let n = sock.read(&mut tmp).await.unwrap();
                    buf.extend_from_slice(&tmp[..n]);
                    let s = String::from_utf8_lossy(&buf).to_string();
                    if let Some(i) = s.find("\r\n\r\n") {
                        let len: usize = s[..i]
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
                        break serde_json::from_slice::<Value>(&buf[i + 4..i + 4 + len]).unwrap();
                    }
                };
                let out = respond(&body);
                seen.lock().unwrap().push(body);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    out.len(),
                    out
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
                sock.shutdown().await.ok();
            });
        }
    });
    (format!("http://{addr}"), seen)
}

async fn harness(base_url: String, max_wakeups: u32) -> (tempfile::TempDir, Arc<Harness>) {
    let dir = tempfile::tempdir().unwrap();
    let h = Arc::new(Harness::open(dir.path(), ProviderRegistry::with_defaults()).unwrap());
    let mut settings = Settings {
        max_wakeups_per_chain: max_wakeups,
        ..Default::default()
    };
    settings.providers.insert(
        "anthropic".into(),
        ProviderSettings {
            api_key: Some("test-key".into()),
            base_url: Some(base_url),
        },
    );
    h.update_settings(settings).await.unwrap();
    (dir, h)
}

/// Wait until no thread is running.
async fn settle(h: &Harness) {
    let mut quiet = 0;
    for _ in 0..400 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let busy = h
            .list_threads()
            .unwrap()
            .iter()
            .any(|t| h.is_running(&t.id));
        quiet = if busy { 0 } else { quiet + 1 };
        if quiet >= 5 {
            return;
        }
    }
    panic!("threads did not settle");
}

/// The system prompt names the thread a request is for.
fn who(body: &Value) -> String {
    body["system"].as_str().unwrap_or("").to_string()
}

/// The last content block of the last message in a request.
fn last_block(body: &Value) -> Value {
    let msgs = body["messages"].as_array().unwrap();
    let content = msgs.last().unwrap()["content"].as_array().unwrap();
    content.last().unwrap().clone()
}

fn last_text(body: &Value) -> String {
    last_block(body)["text"].as_str().unwrap_or("").to_string()
}

fn tool_names(body: &Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect()
}

fn results(h: &Harness, id: &str) -> Vec<(String, String, bool)> {
    h.get_thread(id)
        .unwrap()
        .messages
        .iter()
        .flat_map(|m| m.parts.clone())
        .filter_map(|p| match p {
            Part::ToolResult {
                name,
                content,
                is_error,
                ..
            } => Some((name, content, is_error)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_primary_spawns_a_subthread_that_reports_back() {
    let respond: Responder = Arc::new(move |body| {
        let last = last_block(body);
        let is_result = last["type"] == "tool_result";
        if who(body) == "primary" {
            let text = last_text(body);
            if is_result {
                text_reply("Started a researcher.")
            } else if text.starts_with("[Your sub-thread") {
                text_reply("The researcher found: 42.")
            } else {
                tool_reply(
                    "toolu_p1",
                    "spawn_subthread",
                    json!({"title": "Researcher", "task": "Find the answer."}),
                )
            }
        } else {
            panic!("unexpected request for {}", who(body))
        }
    });
    // The sub-thread copies the primary's system prompt ("primary"), so route
    // its requests by what the conversation looks like instead.
    let respond: Responder = {
        let inner = respond.clone();
        Arc::new(move |body| {
            let first = body["messages"][0]["content"][0]["text"]
                .as_str()
                .unwrap_or("")
                .to_string();
            if first.starts_with("[Task from your primary thread") {
                let tools = tool_names(body);
                assert!(tools.contains(&"ask_primary".to_string()));
                assert!(!tools.contains(&"spawn_subthread".to_string()));
                assert!(!tools.contains(&"list_threads".to_string()));
                match last_block(body)["type"].as_str().unwrap() {
                    "text" => {
                        tool_reply("toolu_s1", "post_to_log", json!({"text": "working on it"}))
                    }
                    _ => text_reply("The answer is 42."),
                }
            } else {
                inner(body)
            }
        })
    };
    let (url, seen) = fake_api(respond).await;
    let (_dir, h) = harness(url, 5).await;
    let p = h.create_thread().await.unwrap().id;
    h.set_system_prompt(&p, Some("primary".into()))
        .await
        .unwrap();

    let events: Arc<Mutex<Vec<ChatEvent>>> = Arc::default();
    let ev2 = events.clone();
    h.send_message(
        &p,
        "Research this",
        Arc::new(move |e| ev2.lock().unwrap().push(e)),
    )
    .await
    .unwrap();
    settle(&h).await;

    let threads = h.list_threads().unwrap();
    let sub = threads.iter().find(|t| t.parent_id.is_some()).unwrap();
    assert_eq!(sub.parent_id.as_deref(), Some(p.as_str()));
    assert_eq!(sub.title, "Researcher");
    assert_eq!(sub.role, "Sub-thread 1");
    let primary_summary = threads.iter().find(|t| t.id == p).unwrap();
    assert_eq!(primary_summary.role, "Orchestrator");
    assert_eq!(sub.last_reply.as_deref(), Some("The answer is 42."));

    // The primary got the sub-thread's reply and answered it.
    let primary = h.get_thread(&p).unwrap();
    let inbound = primary
        .messages
        .iter()
        .find_map(|m| m.from_thread.clone())
        .unwrap();
    assert_eq!(inbound.kind, InboundKind::SubthreadResult);
    assert_eq!(inbound.title, "Researcher");
    assert_eq!(
        primary.messages.last().unwrap().text(),
        "The researcher found: 42."
    );

    // The family log: spawned, the sub-thread's post, its result.
    let log = h.get_log(&p).unwrap();
    let kinds: Vec<LogKind> = log.iter().map(|e| e.kind).collect();
    assert_eq!(
        kinds,
        vec![LogKind::Spawned, LogKind::Post, LogKind::Result]
    );
    assert_eq!(log[0].thread_role, "Orchestrator");
    assert_eq!(log[1].thread_role, "Sub-thread 1");
    assert_eq!(log[1].text, "working on it");
    assert_eq!(log[2].text, "The answer is 42.");
    assert!(events
        .lock()
        .unwrap()
        .iter()
        .any(|e| matches!(e, ChatEvent::LogAppended { .. })));

    // The primary's request offered the primary tool set.
    let first = seen.lock().unwrap()[0].clone();
    assert!(tool_names(&first).contains(&"spawn_subthread".to_string()));

    // Deleting the primary deletes the sub-thread and the log.
    h.delete_thread(&p).await.unwrap();
    assert!(h.list_threads().unwrap().is_empty());
    assert!(h.get_log(&p).unwrap().is_empty());
}

#[tokio::test]
async fn subthreads_cannot_reach_outside_their_family() {
    let ids: Arc<Mutex<String>> = Arc::default();
    let ids2 = ids.clone();
    let respond: Responder = Arc::new(move |body| {
        let other = ids2.lock().unwrap().clone();
        let first = body["messages"][0]["content"][0]["text"]
            .as_str()
            .unwrap_or("");
        let is_sub = first.starts_with("[Task from");
        let last = last_block(body);
        match (is_sub, last["type"].as_str().unwrap()) {
            (false, "text") if last_text(body).starts_with("[Your sub-thread") => {
                text_reply("Noted the question.")
            }
            (false, "text") => tool_reply(
                "toolu_p",
                "spawn_subthread",
                json!({"title": "Sub", "task": "Go."}),
            ),
            (false, _) => text_reply("Spawned."),
            // The sub-thread tries a primary-only tool, then asks its primary.
            (true, "text") => tool_reply(
                "toolu_s1",
                "send_to_primary",
                json!({"thread_id": other, "message": "hi"}),
            ),
            (true, _) if last["tool_use_id"] == "toolu_s1" => tool_reply(
                "toolu_s2",
                "ask_primary",
                json!({"message": "Please ask Other for X."}),
            ),
            (true, _) => text_reply("Asked."),
        }
    });
    let (url, _seen) = fake_api(respond).await;
    let (_dir, h) = harness(url, 5).await;
    let p = h.create_thread().await.unwrap().id;
    let other = h.create_thread().await.unwrap().id;
    *ids.lock().unwrap() = other.clone();

    h.send_message(&p, "Start", Arc::new(|_| {})).await.unwrap();
    settle(&h).await;

    let sub = h
        .list_threads()
        .unwrap()
        .into_iter()
        .find(|t| t.parent_id.is_some())
        .unwrap();
    let r = results(&h, &sub.id);
    assert_eq!(r[0].0, "send_to_primary");
    assert!(r[0].2, "primary-only tool must fail in a sub-thread");
    assert!(r[0].1.contains("not available"), "{}", r[0].1);
    assert_eq!(r[1].0, "ask_primary");
    assert!(!r[1].2, "{}", r[1].1);
    // Nothing reached the other primary.
    assert!(h.get_thread(&other).unwrap().messages.is_empty());
    // The primary got the question (and later the sub-thread's result).
    let kinds: Vec<InboundKind> = h
        .get_thread(&p)
        .unwrap()
        .messages
        .iter()
        .filter_map(|m| m.from_thread.as_ref().map(|f| f.kind))
        .collect();
    assert_eq!(kinds, vec![InboundKind::Ask, InboundKind::SubthreadResult]);
}

#[tokio::test]
async fn ping_pong_between_primaries_stops_at_the_wakeup_cap() {
    let ids: Arc<Mutex<(String, String)>> = Arc::default();
    let ids2 = ids.clone();
    // Both primaries always answer by messaging the other.
    let respond: Responder = Arc::new(move |body| {
        let (a, b) = ids2.lock().unwrap().clone();
        let other = if who(body) == "A" { b } else { a };
        if last_block(body)["type"] == "tool_result" {
            text_reply("sent")
        } else {
            tool_reply(
                "toolu_x",
                "send_to_primary",
                json!({"thread_id": other, "message": "ping"}),
            )
        }
    });
    let (url, seen) = fake_api(respond).await;
    let (_dir, h) = harness(url, 5).await;
    let a = h.create_thread().await.unwrap().id;
    let b = h.create_thread().await.unwrap().id;
    h.set_system_prompt(&a, Some("A".into())).await.unwrap();
    h.set_system_prompt(&b, Some("B".into())).await.unwrap();
    *ids.lock().unwrap() = (a.clone(), b.clone());

    h.send_message(&a, "start", Arc::new(|_| {})).await.unwrap();
    settle(&h).await;

    // 1 turn from the user + 5 wake-ups, 2 requests each; the 6th message is
    // delivered but starts nothing.
    assert_eq!(seen.lock().unwrap().len(), 12);
    let inbound = [&a, &b]
        .iter()
        .flat_map(|id| h.get_thread(id).unwrap().messages)
        .filter(|m| m.from_thread.is_some())
        .count();
    assert_eq!(inbound, 6);
    let last = [&a, &b]
        .iter()
        .flat_map(|id| results(&h, id))
        .find(|(_, c, _)| c.contains("limit of 5"));
    assert!(last.is_some(), "one sender is told the cap was hit");
}

#[tokio::test]
async fn with_no_wakeups_a_subthread_waits() {
    let respond: Responder = Arc::new(move |body| {
        if last_block(body)["type"] == "tool_result" {
            text_reply("Done.")
        } else {
            tool_reply(
                "toolu_p",
                "spawn_subthread",
                json!({"title": "Sub", "task": "Go."}),
            )
        }
    });
    let (url, seen) = fake_api(respond).await;
    let (_dir, h) = harness(url, 0).await;
    let p = h.create_thread().await.unwrap().id;
    h.send_message(&p, "Start", Arc::new(|_| {})).await.unwrap();
    settle(&h).await;
    assert_eq!(seen.lock().unwrap().len(), 2, "only the primary was called");
    let sub = h
        .list_threads()
        .unwrap()
        .into_iter()
        .find(|t| t.parent_id.is_some())
        .unwrap();
    assert_eq!(sub.message_count, 1);
    assert!(results(&h, &p)[0].1.contains("was not woken"));
}
