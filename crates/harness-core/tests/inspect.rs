//! End-to-end: the inspection tools and compare_models, against a fake
//! Messages API that answers each request with a scripted reply.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use harness_core::harness::ChatEvent;
use harness_core::settings::ProviderSettings;
use harness_core::{Harness, Part, ProviderRegistry, Settings};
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

fn first_user_text(body: &Value) -> String {
    body["messages"][0]["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|b| b["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn last_block(body: &Value) -> Value {
    let msgs = body["messages"].as_array().unwrap();
    let content = msgs.last().unwrap()["content"].as_array().unwrap();
    content.last().unwrap().clone()
}

fn tool_result_text(h: &Harness, id: &str, tool: &str) -> String {
    h.get_thread(id)
        .unwrap()
        .messages
        .iter()
        .flat_map(|m| m.parts.clone())
        .find_map(|p| match p {
            Part::ToolResult { name, content, .. } if name == tool => Some(content),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no {tool} result"))
}

#[tokio::test]
async fn compare_models_runs_each_model_and_returns_the_replies() {
    let primary_calls = Arc::new(Mutex::new(0));
    let pc = primary_calls.clone();
    let respond: Responder = Arc::new(move |body| {
        if first_user_text(body).contains("Explain recursion") {
            // A comparison run.
            return text_reply("Recursion is a function calling itself.");
        }
        *pc.lock().unwrap() += 1;
        let last = last_block(body);
        if last["type"] == "tool_result" {
            text_reply("Both answers agree.")
        } else {
            tool_reply(
                "toolu_c1",
                "compare_models",
                json!({"prompt": "Explain recursion in one line.", "models": ["haiku", "claude-haiku-5-5"], "title": "Recursion"}),
            )
        }
    });
    let (url, seen) = fake_api(respond).await;
    let (_dir, h) = harness(url, 5).await;
    let primary = h.create_thread().await.unwrap();
    let emit: harness_core::harness::Emit = Arc::new(|_: ChatEvent| {});
    h.send_message(&primary.id, "compare haiku with itself", emit)
        .await
        .unwrap();
    settle(&h).await;

    // The primary offered the inspection tools, and compare_models.
    let first = seen.lock().unwrap()[0].clone();
    let names: Vec<&str> = first["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    for t in [
        "inspect_threads",
        "inspect_thread",
        "inspect_call",
        "compare_models",
    ] {
        assert!(names.contains(&t), "{t} missing from {names:?}");
    }

    let out: Value =
        serde_json::from_str(&tool_result_text(&h, &primary.id, "compare_models")).unwrap();
    let results = out["results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    for r in results {
        assert_eq!(r["model"], "claude-haiku-5-5");
        assert_eq!(r["reply"], "Recursion is a function calling itself.");
        assert_eq!(r["model_calls"], 1);
        assert!(r["cost_usd"].as_f64().unwrap() > 0.0);
        assert!(r.get("error").is_none(), "{r}");
    }

    // Two sub-threads, marked as a comparison, with the model in the title.
    let subs: Vec<_> = h
        .list_threads()
        .unwrap()
        .into_iter()
        .filter(|t| t.parent_id.as_deref() == Some(primary.id.as_str()))
        .collect();
    assert_eq!(subs.len(), 2);
    for s in &subs {
        assert!(s.title.starts_with("Haiku 5.5 · Recursion"), "{}", s.title);
        let t = h.get_thread(&s.id).unwrap();
        assert!(t.comparison.is_some());
        // Sub-threads can inspect but not compare.
        let tools: Vec<_> = t
            .tool_set
            .unwrap()
            .tools
            .into_iter()
            .map(|t| t.name)
            .collect();
        assert!(tools.contains(&"inspect_call".to_string()));
        assert!(!tools.contains(&"compare_models".to_string()));
    }

    // The replies came back as the tool result only: the primary was not
    // woken again by its sub-threads (one call before the tool, one after).
    assert_eq!(*primary_calls.lock().unwrap(), 2);
    assert_eq!(
        h.get_thread(&primary.id)
            .unwrap()
            .messages
            .iter()
            .filter(|m| m.from_thread.is_some())
            .count(),
        0
    );
}

#[tokio::test]
async fn compare_models_refuses_models_that_are_not_allowed() {
    let respond: Responder = Arc::new(move |body| {
        if last_block(body)["type"] == "tool_result" {
            text_reply("ok")
        } else {
            tool_reply(
                "toolu_c1",
                "compare_models",
                json!({"prompt": "hi", "models": ["haiku", "opus"]}),
            )
        }
    });
    let (url, _seen) = fake_api(respond).await;
    let (_dir, h) = harness(url, 5).await;
    let primary = h.create_thread().await.unwrap();
    let emit: harness_core::harness::Emit = Arc::new(|_: ChatEvent| {});
    h.send_message(&primary.id, "compare", emit).await.unwrap();
    settle(&h).await;
    let t = h.get_thread(&primary.id).unwrap();
    let (content, is_error) = t
        .messages
        .iter()
        .flat_map(|m| m.parts.clone())
        .find_map(|p| match p {
            Part::ToolResult {
                content, is_error, ..
            } => Some((content, is_error)),
            _ => None,
        })
        .unwrap();
    assert!(is_error);
    assert!(content.contains("claude-opus-5-5"), "{content}");
    assert_eq!(h.list_threads().unwrap().len(), 1, "no sub-threads started");
}

#[tokio::test]
async fn inspect_tools_report_calls_tokens_and_reasoning() {
    let respond: Responder = Arc::new(move |body| {
        let last = last_block(body);
        if last["type"] != "tool_result" {
            return tool_reply("toolu_s1", "set_status", json!({"status": "busy"}));
        }
        if last["tool_use_id"] == "toolu_s1" {
            return tool_reply("toolu_i1", "inspect_thread", json!({}));
        }
        if last["tool_use_id"] == "toolu_i1" {
            return tool_reply("toolu_i2", "inspect_call", json!({"call": 1}));
        }
        if last["tool_use_id"] == "toolu_i2" {
            return tool_reply("toolu_i3", "inspect_threads", json!({}));
        }
        text_reply("done")
    });
    let (url, _seen) = fake_api(respond).await;
    let (_dir, h) = harness(url, 5).await;
    let t = h.create_thread().await.unwrap();
    let emit: harness_core::harness::Emit = Arc::new(|_: ChatEvent| {});
    h.send_message(&t.id, "what did you do?", emit)
        .await
        .unwrap();
    settle(&h).await;

    // inspect_thread saw the first call (set_status), which was saved
    // before it ran.
    let thread: Value =
        serde_json::from_str(&tool_result_text(&h, &t.id, "inspect_thread")).unwrap();
    assert_eq!(thread["this_thread"], true);
    assert_eq!(thread["stats"]["model_calls"], 1);
    assert_eq!(thread["stats"]["tools_used"]["set_status"], 1);
    assert_eq!(thread["calls"][0]["tools_run"][0]["name"], "set_status");
    assert_eq!(thread["calls"][0]["input_tokens"], 5);

    // inspect_call shows the reasoning, the tool input and its result.
    let call: Value = serde_json::from_str(&tool_result_text(&h, &t.id, "inspect_call")).unwrap();
    assert_eq!(call["reasoning"], "I should ask.");
    assert_eq!(call["tool_calls"][0]["input"]["status"], "busy");
    assert_eq!(call["tool_calls"][0]["result"], "Status updated.");
    assert!(call["turn_started_by"]
        .as_str()
        .unwrap()
        .contains("what did you do?"));
    assert!(call["tools_offered"]
        .as_array()
        .unwrap()
        .iter()
        .any(|n| n == "inspect_call"));

    let all: Value = serde_json::from_str(&tool_result_text(&h, &t.id, "inspect_threads")).unwrap();
    assert_eq!(all["totals"]["threads"], 1);
    assert_eq!(all["threads"][0]["stats"]["model_calls"], 3);
}
