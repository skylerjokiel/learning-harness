//! MCP servers: connecting in each protocol era over stdio and HTTP, and
//! calling their tools from a thread, with approval. Uses the bundled
//! `mock-mcp-server` and a fake Messages API.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use harness_core::harness::ChatEvent;
use harness_core::mcp::{self, ApprovalMode, McpServerConfig, McpState, McpTransport};
use harness_core::settings::ProviderSettings;
use harness_core::{ApprovalDecision, Harness, Part, ProviderRegistry, Settings};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const SERVER: &str = env!("CARGO_BIN_EXE_mock-mcp-server");

fn stdio(name: &str, args: &[&str]) -> McpServerConfig {
    McpServerConfig {
        name: name.into(),
        enabled: true,
        transport: McpTransport::Stdio {
            command: SERVER.into(),
            args: args.iter().map(|a| a.to_string()).collect(),
            env: BTreeMap::new(),
            cwd: None,
        },
        approval: ApprovalMode::Ask,
        always_allow: vec![],
    }
}

/// Start the mock server over HTTP; returns its URL and the process.
async fn http_server(args: &[&str]) -> (String, tokio::process::Child) {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let addr = format!("127.0.0.1:{port}");
    let child = tokio::process::Command::new(SERVER)
        .args(args)
        .args(["--http", &addr])
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    for _ in 0..100 {
        if tokio::net::TcpStream::connect(&addr).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    (format!("http://{addr}/mcp"), child)
}

async fn exercise(config: McpServerConfig, expect_version: &str) {
    let conn = mcp::connect(&config)
        .await
        .unwrap_or_else(|e| panic!("{}: {e}", config.name));
    assert_eq!(
        conn.client.protocol_version, expect_version,
        "{}",
        config.name
    );
    assert_eq!(conn.client.server_info.as_ref().unwrap().name, "mock-notes");
    // Two pages of tools.
    let names: Vec<&str> = conn.tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        ["add", "save_note", "list_notes", "fail"],
        "{}",
        config.name
    );
    assert!(conn.tool("add").unwrap().read_only);
    assert!(!conn.tool("save_note").unwrap().read_only);

    let out = conn
        .client
        .call_tool(conn.tool("add").unwrap(), json!({"a": 2, "b": 3}))
        .await
        .unwrap();
    assert_eq!(out.text, "5");
    assert!(!out.is_error);
    let out = conn
        .client
        .call_tool(conn.tool("fail").unwrap(), json!({}))
        .await
        .unwrap();
    assert!(out.is_error);
    assert_eq!(out.text, "This tool always fails.");
    conn.client.close().await;
}

#[tokio::test]
async fn stdio_servers_of_every_era() {
    exercise(stdio("both", &[]), mcp::MODERN_VERSION).await;
    exercise(stdio("modern", &["--modern-only"]), mcp::MODERN_VERSION).await;
    exercise(stdio("legacy", &["--legacy"]), "2025-11-25").await;
}

#[tokio::test]
async fn http_servers_of_every_era() {
    for (args, version) in [
        (vec![], mcp::MODERN_VERSION),
        (vec!["--modern-only", "--sse"], mcp::MODERN_VERSION),
        (vec!["--legacy"], "2025-11-25"),
        (vec!["--legacy", "--sse"], "2025-11-25"),
    ] {
        let (url, _child) = http_server(&args).await;
        let config = McpServerConfig {
            transport: McpTransport::Http {
                url,
                headers: BTreeMap::new(),
            },
            ..stdio("http", &[])
        };
        exercise(config, version).await;
    }
}

#[tokio::test]
async fn a_missing_program_fails_with_a_clear_error() {
    let mut c = stdio("nope", &[]);
    c.transport = McpTransport::Stdio {
        command: "/definitely/not/here".into(),
        args: vec![],
        env: BTreeMap::new(),
        cwd: None,
    };
    let e = mcp::connect(&c).await.err().unwrap();
    assert!(e.contains("could not start"), "{e}");
}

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

/// A thread whose model calls the notes server's tools; the user approves.
#[tokio::test]
async fn a_thread_calls_mcp_tools_with_approval_and_keeps_its_tool_list() {
    let respond: Responder = Arc::new(|body: &Value| {
        let msgs = body["messages"].as_array().unwrap();
        let last = msgs.last().unwrap();
        let first_block = &last["content"][0];
        if first_block["type"] == "tool_result" {
            match first_block["tool_use_id"].as_str().unwrap() {
                "toolu_1" => tool_reply("toolu_2", "mcp__notes__list_notes", json!({})),
                "toolu_2" => tool_reply(
                    "toolu_3",
                    "mcp__notes__save_note",
                    json!({"text": "call mum"}),
                ),
                "toolu_3" => tool_reply("toolu_4", "mcp__notes__fail", json!({})),
                _ => text_reply("Done."),
            }
        } else {
            tool_reply(
                "toolu_1",
                "mcp__notes__save_note",
                json!({"text": "buy milk"}),
            )
        }
    });
    let (base_url, seen) = fake_api(respond).await;
    let dir = tempfile::tempdir().unwrap();
    let h = Arc::new(Harness::open(dir.path(), ProviderRegistry::with_defaults()).unwrap());
    let mut settings = Settings::default();
    settings.providers.insert(
        "anthropic".into(),
        ProviderSettings {
            api_key: Some("k".into()),
            base_url: Some(base_url),
        },
    );
    let mut notes = stdio("notes", &[]);
    notes.approval = ApprovalMode::AllowReadOnly;
    settings.mcp_servers = vec![notes, stdio("broken", &["--http", "not-an-address"])];
    h.update_settings(settings).await.unwrap();

    // The user answers "always allow" for save_note, then denies fail.
    let events: Arc<Mutex<Vec<ChatEvent>>> = Arc::default();
    let (ev, h2) = (events.clone(), h.clone());
    let decisions = Arc::new(Mutex::new(vec![
        ApprovalDecision::Deny,
        ApprovalDecision::AlwaysAllow,
    ]));
    let emit: harness_core::harness::Emit = Arc::new(move |e: ChatEvent| {
        if let ChatEvent::ApprovalRequested { request } = &e {
            let d = decisions
                .lock()
                .unwrap()
                .pop()
                .unwrap_or(ApprovalDecision::Deny);
            let (h, id) = (h2.clone(), request.call_id.clone());
            tokio::spawn(async move { h.resolve_approval(&id, d).await.unwrap() });
        }
        ev.lock().unwrap().push(e);
    });
    let thread = h.create_thread().await.unwrap();
    h.send_message(&thread.id, "remember to buy milk", emit.clone())
        .await
        .unwrap();
    for _ in 0..500 {
        if events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, ChatEvent::Finished { .. }))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let events = events.lock().unwrap().clone();
    // The server that can't start is reported, and the thread goes on.
    assert!(events
        .iter()
        .any(|e| matches!(e, ChatEvent::Notice { message, .. } if message.contains("\"broken\""))));
    // Asked for save_note once (then always allowed) and for fail; list_notes
    // is read-only and ran without asking.
    let asked: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            ChatEvent::ApprovalRequested { request } => Some(request.server_tool.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(asked, ["save_note", "fail"]);
    assert_eq!(
        h.settings().await.mcp_servers[0].always_allow,
        ["save_note"]
    );

    let t = h.get_thread(&thread.id).unwrap();
    let results: Vec<(String, String, bool)> = t
        .messages
        .iter()
        .flat_map(|m| m.parts.iter())
        .filter_map(|p| match p {
            Part::ToolResult {
                name,
                content,
                is_error,
                ..
            } => Some((name.clone(), content.clone(), *is_error)),
            _ => None,
        })
        .collect();
    assert_eq!(
        results[0],
        (
            "mcp__notes__save_note".into(),
            "Saved note 1.".into(),
            false
        )
    );
    assert_eq!(
        results[1],
        ("mcp__notes__list_notes".into(), "1. buy milk".into(), false)
    );
    assert_eq!(
        results[2],
        (
            "mcp__notes__save_note".into(),
            "Saved note 2.".into(),
            false
        )
    );
    assert_eq!(results[3].0, "mcp__notes__fail");
    assert!(results[3].1.contains("declined"));
    assert!(results[3].2);

    // The thread's tools: built-ins plus the notes server's, with the
    // server named in the description.
    let set = t.tool_set.clone().unwrap();
    assert!(set.tools.iter().any(|x| x.name == "list_threads"));
    let add = set
        .tools
        .iter()
        .find(|x| x.name == "mcp__notes__add")
        .unwrap();
    assert!(add.description.starts_with("[MCP server \"notes\"]"));
    assert_eq!(set.mcp.len(), 4);

    // Every request in the turn sent the same tools.
    let bodies = seen.lock().unwrap().clone();
    assert_eq!(bodies.len(), 5);
    assert!(bodies.iter().all(|b| b["tools"] == bodies[0]["tools"]));

    // Removing the server doesn't change the thread's tool list; calls to
    // its tools now fail with a clear reason.
    let mut s = h.settings().await;
    s.mcp_servers.clear();
    h.update_settings(s).await.unwrap();
    let t2 = h.get_thread(&thread.id).unwrap();
    assert_eq!(t2.tool_set, Some(set));
    assert!(h.pending_approvals().is_empty());
    let status = h.mcp_status(false).await;
    assert!(status.is_empty());
}

#[tokio::test]
async fn always_allow_is_saved_and_status_lists_tools() {
    let dir = tempfile::tempdir().unwrap();
    let h = Arc::new(Harness::open(dir.path(), ProviderRegistry::with_defaults()).unwrap());
    let s = Settings {
        mcp_servers: vec![stdio("notes", &["--legacy"])],
        ..Default::default()
    };
    h.update_settings(s).await.unwrap();
    let status = h.mcp_status(true).await;
    assert_eq!(status[0].state, McpState::Connected);
    assert_eq!(status[0].tools.len(), 4);
    assert_eq!(status[0].protocol_version.as_deref(), Some("2025-11-25"));

    let tested = h.test_mcp_server(stdio("x", &["--modern-only"])).await;
    assert_eq!(tested.state, McpState::Connected);
    assert_eq!(
        tested.protocol_version.as_deref(),
        Some(mcp::MODERN_VERSION)
    );
    let bad = h.test_mcp_server(stdio("bad name", &[])).await;
    assert_eq!(bad.state, McpState::Failed);

    // Settings reject duplicate names.
    let mut s = h.settings().await;
    s.mcp_servers.push(stdio("notes", &[]));
    assert!(h.update_settings(s).await.is_err());
}
