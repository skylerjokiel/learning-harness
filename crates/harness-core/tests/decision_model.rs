//! End-to-end: the decision model routing Auto threads and answering the
//! `decide` tool, against a fake Messages API.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use harness_core::harness::ChatEvent;
use harness_core::settings::ProviderSettings;
use harness_core::{DecisionBackend, Effort, Harness, Part, ProviderRegistry, Settings, Tier};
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

fn is_decisions_api(body: &Value) -> bool {
    body.get("questions").is_some()
}

/// A Decisions API answer picking `choice` for the one question asked.
fn decisions_answer(body: &Value, choice: &str) -> String {
    let name = body["questions"]
        .as_object()
        .unwrap()
        .keys()
        .next()
        .unwrap()
        .clone();
    let keys: Vec<String> = body["questions"][&name]["criteria"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    let probs: serde_json::Map<String, Value> = keys
        .iter()
        .map(|k| {
            (
                k.clone(),
                json!(if k == choice {
                    0.9
                } else {
                    0.1 / (keys.len() - 1) as f64
                }),
            )
        })
        .collect();
    json!({
        "id": "dec_1",
        "model": "typesafe/jev-1.14-20261014",
        "provider": "TypeSafe",
        "answers": {name: {"type": "choice", "choice": choice, "probabilities": probs, "confidence": 0.8}},
        "usage": {"input_tokens": 120, "output_tokens": 1}
    })
    .to_string()
}

/// Point the decision model at the Decisions API on `base_url`.
async fn use_decisions_api(h: &Harness, base_url: &str) {
    let mut s = h.settings().await;
    s.decision.backend = DecisionBackend::DecisionsApi;
    s.decision.decisions_api = ProviderSettings {
        api_key: Some("or-key".into()),
        base_url: Some(base_url.into()),
    };
    h.update_settings(s).await.unwrap();
}

fn is_decision(body: &Value) -> bool {
    body["output_config"]["format"]["type"] == "json_schema"
}

async fn harness(base_url: String, allow_all: bool) -> (tempfile::TempDir, Arc<Harness>) {
    let dir = tempfile::tempdir().unwrap();
    let h = Arc::new(Harness::open(dir.path(), ProviderRegistry::with_defaults()).unwrap());
    let mut settings = Settings::default();
    if allow_all {
        settings.allowed_models.clear();
    }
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
async fn auto_thread_routes_each_turn() {
    let (url, seen) = fake_api(Arc::new(|b: &Value| {
        if is_decision(b) {
            text_reply(r#"{"tier":"smart","reason":"Tricky design question."}"#)
        } else {
            text_reply("Here is the design.")
        }
    }))
    .await;
    let (_dir, h) = harness(url, true).await;
    let thread = h.create_thread().await.unwrap();
    assert!(thread.auto_route, "new threads start in Auto");

    let events = turn(&h, &thread.id, "How should I shard this database?").await;
    assert!(matches!(events[0], ChatEvent::Routing { .. }));
    let started = events
        .iter()
        .find_map(|e| match e {
            ChatEvent::Started { model, route, .. } => Some((model.clone(), route.clone())),
            _ => None,
        })
        .unwrap();
    assert_eq!(started.0, "claude-opus-5-5");
    assert_eq!(started.1.unwrap().tier, Tier::Smart);

    let saved = h.get_thread(&thread.id).unwrap();
    let reply = &saved.messages[1];
    let route = reply.route.as_ref().unwrap();
    assert_eq!(route.tier, Tier::Smart);
    assert_eq!(route.model, "claude-opus-5-5");
    assert_eq!(route.effort, Effort::High);
    assert_eq!(route.reason, "Tricky design question.");
    assert_eq!(route.decided_by.as_deref(), Some("claude-haiku-5-5"));
    assert!(route.wanted_model.is_none());

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    // The decision call: the decision model, low effort, a schema, no tools,
    // and the user's message in the prompt.
    let d = &seen[0];
    assert_eq!(d["model"], "claude-haiku-5-5");
    assert_eq!(d["output_config"]["effort"], "low");
    assert!(d.get("tools").is_none());
    let prompt = d["messages"][0]["content"][0]["text"].as_str().unwrap();
    assert!(prompt.contains("How should I shard this database?"));
    // The reply: the smart tier's model and effort, with the decide tool.
    let r = &seen[1];
    assert_eq!(r["model"], "claude-opus-5-5");
    assert_eq!(r["output_config"]["effort"], "high");
    assert!(r["output_config"].get("format").is_none());
    let tools: Vec<&str> = r["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(tools.contains(&"decide"));
}

#[tokio::test]
async fn routing_stays_inside_the_allowlist() {
    let (url, seen) = fake_api(Arc::new(|b: &Value| {
        if is_decision(b) {
            text_reply(r#"{"tier":"smart","reason":"hard"}"#)
        } else {
            text_reply("ok")
        }
    }))
    .await;
    let (_dir, h) = harness(url, false).await; // Haiku only
    let thread = h.create_thread().await.unwrap();
    turn(&h, &thread.id, "prove it").await;
    let saved = h.get_thread(&thread.id).unwrap();
    let route = saved.messages[1].route.clone().unwrap();
    assert_eq!(route.model, "claude-haiku-5-5");
    assert_eq!(route.effort, Effort::High);
    assert_eq!(route.wanted_model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(seen.lock().unwrap()[1]["model"], "claude-haiku-5-5");
}

#[tokio::test]
async fn failed_decision_falls_back_to_balanced() {
    let (url, _seen) = fake_api(Arc::new(|b: &Value| {
        if is_decision(b) {
            text_reply("I think this one is easy")
        } else {
            text_reply("fine")
        }
    }))
    .await;
    let (_dir, h) = harness(url, true).await;
    let thread = h.create_thread().await.unwrap();
    let events = turn(&h, &thread.id, "hi").await;
    match events.last().unwrap() {
        ChatEvent::Finished { message, .. } => assert!(message.error.is_none()),
        _ => unreachable!(),
    }
    let route = h.get_thread(&thread.id).unwrap().messages[1]
        .route
        .clone()
        .unwrap();
    assert_eq!(route.tier, Tier::Balanced);
    assert_eq!(route.model, "claude-sonnet-5-5");
    assert!(route.decided_by.is_none());
    assert!(route.reason.contains("failed"));
}

#[tokio::test]
async fn manual_model_turns_auto_off() {
    let (url, seen) = fake_api(Arc::new(|_: &Value| text_reply("plain"))).await;
    let (_dir, h) = harness(url, true).await;
    let thread = h.create_thread().await.unwrap();
    let thread = h
        .set_thread_model(&thread.id, "anthropic", "claude-sonnet-5-5")
        .await
        .unwrap();
    assert!(!thread.auto_route);
    turn(&h, &thread.id, "hi").await;
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0]["model"], "claude-sonnet-5-5");
        assert!(seen[0].get("output_config").is_none());
    }
    assert!(h.get_thread(&thread.id).unwrap().messages[1]
        .route
        .is_none());

    let t = h.set_thread_auto_route(&thread.id, true).await.unwrap();
    assert!(t.auto_route);
}

#[tokio::test]
async fn decide_tool_quick_and_careful() {
    let calls = Arc::new(Mutex::new(0usize));
    let (url, seen) = fake_api(Arc::new(move |b: &Value| {
        if is_decision(b) {
            return text_reply(
                r#"{"choice":"retry","confidence":"high","reason":"The error is transient."}"#,
            );
        }
        let mut n = calls.lock().unwrap();
        *n += 1;
        match *n {
            1 => tool_reply(
                "t1",
                "decide",
                json!({"question":"Retry or give up?","options":["retry","give up"],"context":"HTTP 503 once","depth":"quick"}),
            ),
            2 => tool_reply(
                "t2",
                "decide",
                json!({"question":"Is this design sound?","depth":"careful"}),
            ),
            _ => text_reply("Retrying."),
        }
    }))
    .await;
    let (_dir, h) = harness(url, false).await; // Haiku only
    let thread = h.create_thread().await.unwrap();
    let thread = h
        .set_thread_model(&thread.id, "anthropic", "claude-haiku-5-5")
        .await
        .unwrap();
    turn(&h, &thread.id, "the upload failed").await;

    let saved = h.get_thread(&thread.id).unwrap();
    let results: Vec<Value> = saved
        .messages
        .iter()
        .flat_map(|m| &m.parts)
        .filter_map(|p| match p {
            Part::ToolResult {
                content, is_error, ..
            } => {
                assert!(!is_error, "{content}");
                Some(serde_json::from_str(content).unwrap())
            }
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["choice"], "retry");
    assert_eq!(results[0]["depth"], "quick");
    assert_eq!(results[0]["model"], "claude-haiku-5-5");
    assert!(results[0].get("note").is_none());
    // Careful wants Opus, which isn't allowed: Haiku answers and says so.
    assert_eq!(results[1]["depth"], "careful");
    assert!(results[1]["note"]
        .as_str()
        .unwrap()
        .contains("claude-opus-5-5"));

    let seen = seen.lock().unwrap();
    let decisions: Vec<&Value> = seen.iter().filter(|b| is_decision(b)).collect();
    assert_eq!(decisions.len(), 2);
    let quick = decisions[0];
    assert_eq!(
        quick["output_config"]["format"]["schema"]["properties"]["choice"]["enum"],
        json!(["retry", "give up"])
    );
    assert_eq!(quick["output_config"]["effort"], "low");
    assert!(quick["messages"][0]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("HTTP 503 once"));
    assert_eq!(decisions[1]["output_config"]["effort"], "high");
}

#[tokio::test]
async fn decisions_api_routes_with_probabilities() {
    let (url, seen) = fake_api(Arc::new(|b: &Value| {
        if is_decisions_api(b) {
            decisions_answer(b, "fast")
        } else {
            text_reply("hello!")
        }
    }))
    .await;
    let (_dir, h) = harness(url.clone(), true).await;
    use_decisions_api(&h, &url).await;
    let thread = h.create_thread().await.unwrap();
    turn(&h, &thread.id, "hi").await;

    let route = h.get_thread(&thread.id).unwrap().messages[1]
        .route
        .clone()
        .unwrap();
    assert_eq!(route.tier, Tier::Fast);
    assert_eq!(route.model, "claude-haiku-5-5");
    assert_eq!(route.confidence, Some(0.8));
    assert_eq!(
        route.decided_by.as_deref(),
        Some("typesafe/jev-1.14-20261014")
    );
    assert!(route.reason.contains("90%"), "{}", route.reason);

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    let q = &seen[0];
    assert_eq!(q["model"], "typesafe/jev-1.14");
    assert!(q["state"].as_str().unwrap().contains("hi"));
    let question = &q["questions"]["decision"];
    assert_eq!(question["type"], "choice");
    let keys: Vec<&String> = question["criteria"].as_object().unwrap().keys().collect();
    assert_eq!(keys, ["balanced", "fast", "smart"]);
    assert_eq!(seen[1]["model"], "claude-haiku-5-5");
}

#[tokio::test]
async fn decisions_api_failure_falls_back_to_the_chat_model() {
    let (url, _seen) = fake_api(Arc::new(|b: &Value| {
        if is_decisions_api(b) {
            json!({"model": "m", "answers": {"decision": {"type": "refusal"}}, "usage": {"input_tokens": 1, "output_tokens": 0}}).to_string()
        } else if is_decision(b) {
            text_reply(r#"{"tier":"smart","reason":"Hard question."}"#)
        } else {
            text_reply("ok")
        }
    }))
    .await;
    let (_dir, h) = harness(url.clone(), true).await;
    use_decisions_api(&h, &url).await;
    let thread = h.create_thread().await.unwrap();
    turn(&h, &thread.id, "prove the theorem").await;
    let route = h.get_thread(&thread.id).unwrap().messages[1]
        .route
        .clone()
        .unwrap();
    assert_eq!(route.tier, Tier::Smart);
    assert_eq!(route.decided_by.as_deref(), Some("claude-haiku-5-5"));
    assert!(
        route.reason.starts_with("typesafe/jev-1.14 failed"),
        "{}",
        route.reason
    );
    assert!(route.reason.ends_with("Hard question."));
}

#[tokio::test]
async fn decide_tool_uses_the_decisions_api_for_quick_choices() {
    let calls = Arc::new(Mutex::new(0usize));
    let (url, seen) = fake_api(Arc::new(move |b: &Value| {
        if is_decisions_api(b) {
            return decisions_answer(b, "give up");
        }
        let mut n = calls.lock().unwrap();
        *n += 1;
        match *n {
            1 => tool_reply(
                "t1",
                "decide",
                json!({"question":"Retry or give up?","options":["retry","give up"],"context":"Failed 5 times","depth":"quick"}),
            ),
            _ => text_reply("Giving up."),
        }
    }))
    .await;
    let (_dir, h) = harness(url.clone(), false).await;
    use_decisions_api(&h, &url).await;
    let thread = h.create_thread().await.unwrap();
    let thread = h
        .set_thread_model(&thread.id, "anthropic", "claude-haiku-5-5")
        .await
        .unwrap();
    turn(&h, &thread.id, "the upload failed again").await;

    let saved = h.get_thread(&thread.id).unwrap();
    let result: Value = saved
        .messages
        .iter()
        .flat_map(|m| &m.parts)
        .find_map(|p| match p {
            Part::ToolResult { content, .. } => Some(serde_json::from_str(content).unwrap()),
            _ => None,
        })
        .unwrap();
    assert_eq!(result["choice"], "give up");
    assert_eq!(result["confidence"], 0.8);
    assert_eq!(result["probabilities"]["give up"], 0.9);
    assert_eq!(result["model"], "typesafe/jev-1.14-20261014");

    let seen = seen.lock().unwrap();
    let q = seen.iter().find(|b| is_decisions_api(b)).unwrap();
    assert!(q["state"].as_str().unwrap().contains("Failed 5 times"));
    assert!(
        seen.iter().all(|b| !is_decision(b)),
        "no chat-model decision call"
    );
}
