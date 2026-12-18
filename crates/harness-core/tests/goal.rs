//! End-to-end: `/goal` plans with a sub-thread, keeps going after an
//! evaluator says "not met", and stops when it says "met"; plus the stuck
//! guard and the goal commands. Against a fake Messages API.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use harness_core::goal::{GoalAction, GoalNoteKind, GoalStatus, StepStatus, Verdict};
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

fn is_evaluator(body: &Value) -> bool {
    who(body).starts_with("You judge whether")
}

fn first_text(body: &Value) -> String {
    body["messages"][0]["content"][0]["text"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

fn verdict(v: &str, reason: &str) -> String {
    text_reply(&json!({"verdict": v, "reason": reason}).to_string())
}

fn noop() -> harness_core::harness::Emit {
    Arc::new(|_| {})
}

#[tokio::test]
async fn a_goal_plans_with_a_subthread_and_runs_until_met() {
    let respond: Responder = Arc::new(move |body| {
        if is_evaluator(body) {
            let prompt = last_text(body);
            assert!(prompt.contains("<condition>\nfind the answer\n</condition>"));
            return if prompt.contains("Proof: 42") {
                verdict("met", "The answer 42 is shown.")
            } else {
                verdict("not_met", "No proof of the answer yet.")
            };
        }
        if first_text(body).starts_with("[Task from your primary thread") {
            return text_reply("Plan: one step, look it up.");
        }
        let last = last_block(body);
        if last["type"] == "tool_result" {
            return match last["tool_use_id"].as_str().unwrap() {
                "toolu_p1" => text_reply("Waiting for the planner."),
                "toolu_p2" => text_reply("All steps done."),
                _ => text_reply("Proof: 42"),
            };
        }
        let text = last_text(body);
        if text.starts_with("The user ran the skill /goal") {
            assert!(text.contains("# Reach a goal"));
            assert!(tool_names(body).contains(&"update_goal_plan".to_string()));
            tool_reply(
                "toolu_p1",
                "spawn_subthread",
                json!({"title": "Planner", "task": "Plan how to find the answer."}),
            )
        } else if text.starts_with("[Your sub-thread") {
            tool_reply(
                "toolu_p2",
                "update_goal_plan",
                json!({"steps": [
                    {"title": "Plan", "status": "done", "note": "planner replied"},
                    {"title": "Look it up", "status": "done"},
                ]}),
            )
        } else if text.starts_with("Goal check after turn 1") {
            assert!(text.contains("No proof of the answer yet."));
            tool_reply("toolu_p3", "set_status", json!({"status": "proving"}))
        } else {
            panic!("unexpected primary request: {text}")
        }
    });
    let (url, seen) = fake_api(respond).await;
    // No wake-ups for ordinary chains: the goal's chains have their own.
    let (_dir, h) = harness(url, 0).await;
    let p = h.create_thread().await.unwrap().id;
    h.set_system_prompt(&p, Some("primary".into()))
        .await
        .unwrap();

    let events: Arc<Mutex<Vec<ChatEvent>>> = Arc::default();
    let ev2 = events.clone();
    h.send_message(
        &p,
        "/goal find the answer",
        Arc::new(move |e| ev2.lock().unwrap().push(e)),
    )
    .await
    .unwrap();
    settle(&h).await;

    let thread = h.get_thread(&p).unwrap();
    assert_eq!(thread.title, "Find the answer");
    let goal = thread.goal.clone().expect("goal is set");
    assert_eq!(goal.status, GoalStatus::Met, "{goal:#?}");
    assert_eq!(goal.condition, "find the answer");
    let verdicts: Vec<Verdict> = goal.checks.iter().map(|c| c.verdict).collect();
    assert_eq!(verdicts.last(), Some(&Verdict::Met));
    assert!(verdicts[..verdicts.len() - 1]
        .iter()
        .all(|v| *v == Verdict::NotMet));
    assert_eq!(goal.checks.last().unwrap().model, "claude-haiku-5-5");
    assert_eq!(goal.plan.len(), 2);
    assert!(goal.plan.iter().all(|s| s.status == StepStatus::Done));

    // The harness added a goal check that started the last turn.
    let note = thread
        .messages
        .iter()
        .find_map(|m| m.goal_note.clone())
        .unwrap();
    assert_eq!(note.kind, GoalNoteKind::Continue);
    assert_eq!(thread.messages.last().unwrap().text(), "Proof: 42");

    // A sub-thread did the planning.
    let threads = h.list_threads().unwrap();
    let sub = threads.iter().find(|t| t.parent_id.is_some()).unwrap();
    assert_eq!(sub.title, "Planner");
    let summary = threads.iter().find(|t| t.id == p).unwrap();
    assert_eq!(summary.goal_status, Some(GoalStatus::Met));

    // The evaluator was never asked while the planner was still working,
    // and got no tools.
    let bodies = seen.lock().unwrap().clone();
    for b in bodies.iter().filter(|b| is_evaluator(b)) {
        assert!(b.get("tools").is_none() || b["tools"].as_array().unwrap().is_empty());
    }
    assert!(events.lock().unwrap().iter().any(
        |e| matches!(e, ChatEvent::GoalUpdated { goal: Some(g), .. } if g.status == GoalStatus::Met)
    ));
}

#[tokio::test]
async fn a_goal_that_makes_no_progress_pauses_and_commands_work() {
    let respond: Responder = Arc::new(move |body| {
        if is_evaluator(body) {
            verdict("not met", "Nothing done yet.")
        } else {
            text_reply("I am thinking about it.")
        }
    });
    let (url, _seen) = fake_api(respond).await;
    let (_dir, h) = harness(url, 5).await;
    let p = h.create_thread().await.unwrap().id;

    h.send_message(&p, "/goal write a poem", noop())
        .await
        .unwrap();
    settle(&h).await;
    let goal = h.get_thread(&p).unwrap().goal.unwrap();
    assert_eq!(goal.status, GoalStatus::Paused);
    assert_eq!(goal.turns, 2);
    assert!(goal.status_reason.unwrap().contains("no tool calls"));

    // /goal (status) and /goal pause start no turn.
    let before = h.get_thread(&p).unwrap().messages.len();
    h.send_message(&p, "/goal", noop()).await.unwrap();
    assert!(h.send_message(&p, "/goal pause", noop()).await.is_err());
    assert_eq!(h.get_thread(&p).unwrap().messages.len(), before);

    // Resume starts the stuck count afresh: two more idle turns, then it
    // pauses again.
    h.goal_action(&p, GoalAction::Resume, noop()).await.unwrap();
    settle(&h).await;
    let t = h.get_thread(&p).unwrap();
    assert_eq!(
        t.messages[before].goal_note.as_ref().unwrap().kind,
        GoalNoteKind::Resume
    );
    let goal = t.goal.unwrap();
    assert_eq!(goal.turns, 4);
    assert_eq!(goal.status, GoalStatus::Paused);

    // Clear removes it.
    h.send_message(&p, "/goal clear", noop()).await.unwrap();
    assert!(h.get_thread(&p).unwrap().goal.is_none());
    assert!(h.send_message(&p, "/goal", noop()).await.is_err());
}

#[tokio::test]
async fn a_goal_stops_at_its_turn_budget_with_a_summary_turn() {
    let respond: Responder = Arc::new(move |body| {
        if is_evaluator(body) {
            return verdict("not_met", "Still more to do.");
        }
        let last = last_block(body);
        if last["type"] == "tool_result" {
            text_reply("Did a bit.")
        } else if last_text(body).starts_with("Goal check: the goal used its budget") {
            text_reply("Summary: partly done.")
        } else {
            tool_reply("toolu_x", "set_status", json!({"status": "working"}))
        }
    });
    let (url, _seen) = fake_api(respond).await;
    let (_dir, h) = harness(url, 5).await;
    let mut s = h.settings().await;
    s.goal.max_turns = 2;
    h.update_settings(s).await.unwrap();
    let p = h.create_thread().await.unwrap().id;
    h.send_message(&p, "/goal count to a million", noop())
        .await
        .unwrap();
    settle(&h).await;
    let t = h.get_thread(&p).unwrap();
    let goal = t.goal.unwrap();
    assert_eq!(goal.status, GoalStatus::BudgetLimited);
    assert_eq!(goal.turns, 2);
    assert_eq!(t.messages.last().unwrap().text(), "Summary: partly done.");
}

#[tokio::test]
async fn the_plan_tool_needs_a_goal() {
    let respond: Responder = Arc::new(move |body| {
        let last = last_block(body);
        if last["type"] == "tool_result" {
            text_reply("ok")
        } else {
            tool_reply(
                "toolu_g",
                "update_goal_plan",
                json!({"steps": [{"title": "x", "status": "pending"}]}),
            )
        }
    });
    let (url, _seen) = fake_api(respond).await;
    let (_dir, h) = harness(url, 5).await;
    let p = h.create_thread().await.unwrap().id;
    h.send_message(&p, "plan something", noop()).await.unwrap();
    settle(&h).await;
    let t = h.get_thread(&p).unwrap();
    let err = t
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
    assert!(err.1 && err.0.contains("No goal is set"), "{err:?}");
    assert!(t.goal.is_none());
}
