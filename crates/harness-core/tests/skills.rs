//! End-to-end: skills run with a slash command, and the skill tools, against a
//! fake Messages API that answers each request with a scripted reply.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use harness_core::settings::ProviderSettings;
use harness_core::{Error, Harness, Part, ProviderRegistry, Settings};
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
async fn harness(base_url: String) -> (tempfile::TempDir, Arc<Harness>) {
    let dir = tempfile::tempdir().unwrap();
    let h = Arc::new(Harness::open(dir.path(), ProviderRegistry::with_defaults()).unwrap());
    let mut settings = Settings::default();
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

async fn settle(h: &Harness, id: &str) {
    for _ in 0..400 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        if !h.is_running(id) {
            return;
        }
    }
    panic!("turn did not finish");
}

fn first_text(msg: &Value) -> String {
    msg["content"][0]["text"].as_str().unwrap_or("").to_string()
}

#[tokio::test]
async fn create_skill_then_run_it() {
    // Turn 1: "/create-skill ..." -> the model saves a skill, then replies.
    // Turn 2: "/greet Ada" runs the new skill.
    let respond: Responder = Arc::new(|body| {
        let msgs = body["messages"].as_array().unwrap();
        let last = msgs.last().unwrap();
        if last["content"][0]["type"] == "tool_result" {
            return text_reply("Saved. Run it with /greet.");
        }
        let text = last["content"].to_string();
        if text.contains("<skill name=\\\"create-skill\\\">") {
            tool_reply(
                "toolu_1",
                "save_skill",
                json!({
                    "name": "greet",
                    "description": "Greets someone by name. Use when the user asks for a greeting.",
                    "instructions": "Say hello to the person by name, warmly.",
                    "files": {"EXAMPLES.md": "Hello, Ada!"},
                }),
            )
        } else {
            text_reply("Hello, Ada!")
        }
    });
    let (base_url, seen) = fake_api(respond).await;
    let (_dir, h) = harness(base_url).await;
    let thread = h.create_thread().await.unwrap();
    let emit = Arc::new(|_| {});

    // Unknown commands fail without touching the thread.
    let err = h
        .send_message(&thread.id, "/nope hi", emit.clone())
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::SkillNotFound(ref n) if n == "nope"),
        "{err}"
    );
    assert!(h.get_thread(&thread.id).unwrap().messages.is_empty());

    h.send_message(&thread.id, "/create-skill a greeting skill", emit.clone())
        .await
        .unwrap();
    settle(&h, &thread.id).await;

    let skills = h.list_skills().unwrap();
    let greet = skills.iter().find(|s| s.name == "greet").expect("saved");
    assert!(!greet.builtin);
    assert_eq!(greet.files, vec!["EXAMPLES.md"]);
    assert!(skills.iter().any(|s| s.name == "create-skill" && s.builtin));

    // The backslash form works too.
    h.send_message(&thread.id, "\\greet Ada", emit.clone())
        .await
        .unwrap();
    settle(&h, &thread.id).await;

    let saved = h.get_thread(&thread.id).unwrap();
    // The thread keeps what the user typed, plus the skill that ran.
    assert_eq!(saved.messages[0].text(), "/create-skill a greeting skill");
    assert_eq!(
        saved.messages[0].skill.as_ref().unwrap().name,
        "create-skill"
    );
    let last_user = &saved.messages[saved.messages.len() - 2];
    assert_eq!(last_user.text(), "\\greet Ada");
    assert_eq!(saved.messages.last().unwrap().text(), "Hello, Ada!");
    assert!(saved
        .messages
        .iter()
        .any(|m| m.parts.iter().any(|p| matches!(
            p,
            Part::ToolResult { name, is_error: false, .. } if name == "save_skill"
        ))));

    let seen = seen.lock().unwrap();
    // The tools never change within a thread, even after a skill is saved:
    // earlier reasoning is bound to them.
    assert!(seen.iter().all(|b| b["tools"] == seen[0]["tools"]));
    assert!(seen[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "load_skill"));
    // Instead the list of skills goes with a user message when it changes.
    let msgs = seen.last().unwrap()["messages"].as_array().unwrap().clone();
    let lists: Vec<String> = msgs
        .iter()
        .filter(|m| m["role"] == "user")
        .map(first_text)
        .filter(|t| t.starts_with("<available-skills>"))
        .collect();
    assert_eq!(lists.len(), 2, "{lists:?}");
    assert!(lists[0].contains("- create-skill: ") && !lists[0].contains("- greet:"));
    assert!(lists[1].contains("- greet: Greets someone by name. Use when the user asks for a greeting. (files: EXAMPLES.md)"));
    // Thinking is checked, and failing it is an error rather than a silent drop.
    assert_eq!(
        seen[0]["thinking"]["block_binding"]["prefix_mismatch_behavior"],
        "error"
    );

    // The model sees the skill's instructions and the user's input; earlier
    // skill messages are replayed the same way.
    let text_of = |m: &Value| {
        m["content"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|b| b["text"].as_str())
            .find(|t| !t.starts_with("<available-skills>"))
            .unwrap_or("")
            .to_string()
    };
    let first = text_of(&msgs[0]);
    assert!(first.contains("The user ran the skill /create-skill."));
    assert!(first.ends_with("The user's input:\n\na greeting skill"));
    let last = text_of(msgs.last().unwrap());
    assert!(
        last.contains("<skill name=\"greet\">\nSay hello to the person by name, warmly.\n</skill>")
    );
    assert!(last.ends_with("Ada"));
}

#[tokio::test]
async fn load_skill_tool_reads_skills_and_files() {
    let respond: Responder = Arc::new(|body| {
        let msgs = body["messages"].as_array().unwrap();
        let last = msgs.last().unwrap();
        match last["content"][0]["type"].as_str().unwrap() {
            "tool_result" if msgs.len() >= 5 => text_reply("Done."),
            "tool_result" => tool_reply(
                "toolu_2",
                "load_skill",
                json!({"name": "notes", "file": "STYLE.md"}),
            ),
            _ => tool_reply("toolu_1", "load_skill", json!({"name": "/notes"})),
        }
    });
    let (base_url, _seen) = fake_api(respond).await;
    let (_dir, h) = harness(base_url).await;
    h.save_skill(
        "notes",
        "Writes notes. Use when asked for notes.",
        "Be brief. Load STYLE.md for tone.",
    )
    .unwrap();
    std::fs::write(
        h.skills_dir().join("notes").join("STYLE.md"),
        "Plain words.",
    )
    .unwrap();
    let thread = h.create_thread().await.unwrap();
    h.send_message(&thread.id, "take some notes", Arc::new(|_| {}))
        .await
        .unwrap();
    settle(&h, &thread.id).await;
    let results: Vec<(String, bool)> = h
        .get_thread(&thread.id)
        .unwrap()
        .messages
        .iter()
        .flat_map(|m| m.parts.clone())
        .filter_map(|p| match p {
            Part::ToolResult {
                content, is_error, ..
            } => Some((content, is_error)),
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), 2, "{results:?}");
    assert!(!results[0].1);
    assert!(results[0].0.contains("Be brief."));
    assert!(results[0]
        .0
        .contains("Other files in this skill (load with file): STYLE.md"));
    assert_eq!(results[1], ("Plain words.".to_string(), false));
}

#[tokio::test]
async fn reasoning_bound_to_an_old_tool_list_is_dropped_and_the_thread_goes_on() {
    // The first request is refused the way the API refuses thinking whose
    // prefix changed; the retry must ask to drop it, and the thread keeps
    // asking for that afterwards.
    let calls = Arc::new(Mutex::new(0));
    let calls2 = calls.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let seen2 = seen.clone();
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 8192];
            let (head, body) = loop {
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
                    break (
                        s[..i].to_ascii_lowercase(),
                        serde_json::from_slice::<Value>(&buf[i + 4..i + 4 + len]).unwrap(),
                    );
                }
            };
            seen2.lock().unwrap().push((head, body));
            let n = {
                let mut c = calls2.lock().unwrap();
                *c += 1;
                *c
            };
            let resp = if n == 2 {
                let err = r#"{"type":"error","error":{"type":"invalid_request_error","message":"messages.1.content.0: Invalid `signature` in `thinking` block. The block is bound to a different conversation. Remove the block, or set `thinking.block_binding.prefix_mismatch_behavior` to \"drop_block\"."}}"#;
                format!("HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}", err.len(), err)
            } else {
                let out = text_reply("ok");
                format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}", out.len(), out)
            };
            sock.write_all(resp.as_bytes()).await.unwrap();
            sock.shutdown().await.ok();
        }
    });
    let (_dir, h) = harness(format!("http://{addr}")).await;
    let thread = h.create_thread().await.unwrap();
    for text in ["one", "two", "three"] {
        h.send_message(&thread.id, text, Arc::new(|_| {}))
            .await
            .unwrap();
        settle(&h, &thread.id).await;
    }
    let saved = h.get_thread(&thread.id).unwrap();
    assert!(saved.drop_mismatched_thinking);
    assert!(saved.messages.iter().all(|m| m.error.is_none()));
    assert_eq!(saved.messages.len(), 6);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 4); // one, two (refused), two again, three
    let behavior = |i: usize| {
        seen[i].1["thinking"]["block_binding"]["prefix_mismatch_behavior"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(behavior(0), "error");
    assert_eq!(behavior(1), "error");
    assert_eq!(behavior(2), "drop_block");
    assert_eq!(behavior(3), "drop_block");
    assert!(seen[2].0.contains("thinking-binding-controls-2026-08-01"));
}
