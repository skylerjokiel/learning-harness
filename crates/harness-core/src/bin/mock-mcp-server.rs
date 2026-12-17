//! A small MCP server for tests and demos: a notes store and a calculator.
//!
//! ```text
//! mock-mcp-server [--legacy | --modern-only] [--http 127.0.0.1:8765] [--sse]
//! ```
//!
//! By default it speaks both protocol eras over stdio, like a well-behaved
//! server: the stateless 2026-07-28 revision (`server/discover`, `_meta` on
//! every request) and the older `initialize` handshake. `--legacy` makes it
//! an older server that only knows the handshake; `--modern-only` one that
//! only knows the new revision. `--http` serves Streamable HTTP on that
//! address instead of stdio; `--sse` answers tool calls as an SSE stream.
//!
//! Tools: `add` and `list_notes` (read-only), `save_note`, `fail` (always
//! returns an error result).

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

const MODERN: &str = "2026-07-28";

#[derive(Clone, Copy, PartialEq)]
enum Era {
    Both,
    Legacy,
    Modern,
}

struct Server {
    era: Era,
    notes: Mutex<Vec<String>>,
    /// Legacy only: whether `initialize` happened (stdio) .
    initialized: Mutex<bool>,
}

fn tools() -> Value {
    json!([
        {
            "name": "add",
            "title": "Add numbers",
            "description": "Add two numbers.",
            "inputSchema": {"type": "object", "properties": {"a": {"type": "number"}, "b": {"type": "number"}}, "required": ["a", "b"]},
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "save_note",
            "description": "Save a short note for later.",
            "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]},
            "annotations": {"readOnlyHint": false, "destructiveHint": false}
        },
        {
            "name": "list_notes",
            "description": "List the saved notes, oldest first.",
            "inputSchema": {"type": "object", "properties": {}},
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "fail",
            "description": "Always fails. For testing error handling.",
            "inputSchema": {"type": "object", "properties": {}}
        }
    ])
}

impl Server {
    /// Handle one JSON-RPC message; `None` for notifications.
    fn handle(&self, msg: &Value) -> Option<Value> {
        let id = msg.get("id")?.clone();
        let method = msg["method"].as_str().unwrap_or_default();
        let params = &msg["params"];
        let modern_req = params["_meta"]["io.modelcontextprotocol/protocolVersion"].is_string();
        let err = |code: i64, message: &str| {
            Some(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}))
        };
        let ok = |result: Value| Some(json!({"jsonrpc": "2.0", "id": id, "result": result}));

        match method {
            "initialize" if self.era != Era::Modern => {
                *self.initialized.lock().unwrap() = true;
                return ok(json!({
                    "protocolVersion": "2025-11-25",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "mock-notes", "version": "1.0.0"},
                    "instructions": "Notes and arithmetic."
                }));
            }
            "initialize" => {
                return err(
                    -32601,
                    "initialize is not supported; this server speaks 2026-07-28",
                )
            }
            _ => {}
        }
        if modern_req {
            if self.era == Era::Legacy {
                return err(-32601, &format!("Method not found: {method}"));
            }
            let v = params["_meta"]["io.modelcontextprotocol/protocolVersion"]
                .as_str()
                .unwrap_or("");
            if v != MODERN {
                return Some(json!({"jsonrpc": "2.0", "id": id, "error": {
                    "code": -32022, "message": "Unsupported protocol version",
                    "data": {"supported": [MODERN], "requested": v}}}));
            }
        } else if self.era == Era::Modern || !*self.initialized.lock().unwrap() {
            return err(-32600, "Server not initialized");
        }

        let complete = |mut v: Value| {
            if modern_req {
                v["resultType"] = json!("complete");
            }
            v
        };
        match method {
            "server/discover" => ok(json!({
                "resultType": "complete",
                "supportedVersions": if self.era == Era::Both { json!([MODERN, "2025-11-25"]) } else { json!([MODERN]) },
                "capabilities": {"tools": {}},
                "_meta": {"io.modelcontextprotocol/serverInfo": {"name": "mock-notes", "version": "1.0.0"}},
                "instructions": "Notes and arithmetic.",
                "ttlMs": 60000,
                "cacheScope": "private"
            })),
            "tools/list" => {
                // Two pages, to exercise pagination.
                let all = tools();
                let all = all.as_array().unwrap();
                let mut v = if params["cursor"] == "page2" {
                    json!({"tools": all[2..]})
                } else {
                    json!({"tools": all[..2], "nextCursor": "page2"})
                };
                if modern_req {
                    v["ttlMs"] = json!(60000);
                    v["cacheScope"] = json!("private");
                }
                ok(complete(v))
            }
            "tools/call" => {
                let args = &params["arguments"];
                let text = |t: String| json!({"content": [{"type": "text", "text": t}]});
                let result = match params["name"].as_str().unwrap_or_default() {
                    "add" => {
                        let (a, b) = (args["a"].as_f64(), args["b"].as_f64());
                        match (a, b) {
                            (Some(a), Some(b)) => text(format!("{}", a + b)),
                            _ => {
                                json!({"content": [{"type": "text", "text": "a and b must be numbers"}], "isError": true})
                            }
                        }
                    }
                    "save_note" => {
                        let t = args["text"].as_str().unwrap_or_default().to_string();
                        let mut notes = self.notes.lock().unwrap();
                        notes.push(t);
                        text(format!("Saved note {}.", notes.len()))
                    }
                    "list_notes" => {
                        let notes = self.notes.lock().unwrap();
                        if notes.is_empty() {
                            text("No notes yet.".into())
                        } else {
                            text(
                                notes
                                    .iter()
                                    .enumerate()
                                    .map(|(i, n)| format!("{}. {n}", i + 1))
                                    .collect::<Vec<_>>()
                                    .join("\n"),
                            )
                        }
                    }
                    "fail" => {
                        json!({"content": [{"type": "text", "text": "This tool always fails."}], "isError": true})
                    }
                    other => return err(-32602, &format!("Unknown tool: {other}")),
                };
                ok(complete(result))
            }
            "ping" => ok(json!({})),
            _ => err(-32601, &format!("Method not found: {method}")),
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let era = if args.iter().any(|a| a == "--legacy") {
        Era::Legacy
    } else if args.iter().any(|a| a == "--modern-only") {
        Era::Modern
    } else {
        Era::Both
    };
    let server = Arc::new(Server {
        era,
        notes: Mutex::new(Vec::new()),
        initialized: Mutex::new(false),
    });
    let http = args
        .iter()
        .position(|a| a == "--http")
        .and_then(|i| args.get(i + 1).cloned());
    match http {
        Some(addr) => serve_http(server, &addr, args.iter().any(|a| a == "--sse")).await,
        None => serve_stdio(server).await,
    }
}

async fn serve_stdio(server: Arc<Server>) {
    eprintln!("mock-mcp-server: ready on stdio");
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut out = tokio::io::stdout();
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(reply) = server.handle(&msg) {
            let _ = out.write_all(format!("{reply}\n").as_bytes()).await;
            let _ = out.flush().await;
        }
    }
}

async fn serve_http(server: Arc<Server>, addr: &str, sse: bool) {
    let listener = tokio::net::TcpListener::bind(addr).await.expect("bind");
    eprintln!(
        "mock-mcp-server: listening on http://{}/mcp",
        listener.local_addr().unwrap()
    );
    // Legacy sessions: the id handed out at initialize.
    let session = "mock-session-1";
    loop {
        let Ok((mut sock, _)) = listener.accept().await else {
            continue;
        };
        let server = server.clone();
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let (head, body) = loop {
                let Ok(n) = sock.read(&mut tmp).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                buf.extend_from_slice(&tmp[..n]);
                let s = String::from_utf8_lossy(&buf).to_string();
                if let Some(i) = s.find("\r\n\r\n") {
                    let head = s[..i].to_string();
                    let len: usize = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse().unwrap_or(0))
                        })
                        .unwrap_or(0);
                    while buf.len() < i + 4 + len {
                        let Ok(n) = sock.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    break (head, String::from_utf8_lossy(&buf[i + 4..]).to_string());
                }
            };
            let header = |name: &str| {
                head.lines().find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case(name)
                        .then(|| v.trim().to_string())
                })
            };
            let respond = |status: &str, ctype: &str, extra: &str, body: String| {
                format!(
                    "HTTP/1.1 {status}\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\n{extra}connection: close\r\n\r\n{body}",
                    body.len()
                )
            };
            let reply = if head.starts_with("DELETE") {
                respond("200 OK", "text/plain", "", String::new())
            } else if !head.starts_with("POST") {
                respond("405 Method Not Allowed", "text/plain", "", String::new())
            } else {
                let msg: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                let modern =
                    msg["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"].is_string();
                if modern && server.era != Era::Legacy {
                    // Modern servers check the mirrored headers.
                    let method_ok = header("mcp-method").as_deref() == msg["method"].as_str();
                    let version_ok = header("mcp-protocol-version").is_some();
                    let name_ok = msg["method"] != "tools/call"
                        || header("mcp-name").as_deref() == msg["params"]["name"].as_str();
                    if !(method_ok && version_ok && name_ok) {
                        let e = json!({"jsonrpc": "2.0", "id": msg["id"], "error": {"code": -32020, "message": "Header mismatch"}});
                        let r = respond("400 Bad Request", "application/json", "", e.to_string());
                        let _ = sock.write_all(r.as_bytes()).await;
                        return;
                    }
                } else if !modern && msg["method"] != "initialize" && msg.get("id").is_some() {
                    // Legacy: every request after initialize carries the session.
                    if header("mcp-session-id").as_deref() != Some(session) {
                        let e = json!({"jsonrpc": "2.0", "id": Value::Null, "error": {"code": -32000, "message": "Bad Request: No valid session ID provided"}});
                        let r = respond("400 Bad Request", "application/json", "", e.to_string());
                        let _ = sock.write_all(r.as_bytes()).await;
                        return;
                    }
                }
                match server.handle(&msg) {
                    None => respond("202 Accepted", "text/plain", "", String::new()),
                    Some(r) => {
                        let extra = if msg["method"] == "initialize" {
                            format!("mcp-session-id: {session}\r\n")
                        } else {
                            String::new()
                        };
                        let is_err = r.get("error").is_some();
                        if modern && is_err && server.era != Era::Legacy {
                            respond("400 Bad Request", "application/json", &extra, r.to_string())
                        } else if sse && msg["method"] == "tools/call" {
                            let progress = json!({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"progress": 1}});
                            respond(
                                "200 OK",
                                "text/event-stream",
                                &extra,
                                format!(": keep-alive\n\nevent: message\ndata: {progress}\n\nevent: message\ndata: {r}\n\n"),
                            )
                        } else {
                            respond("200 OK", "application/json", &extra, r.to_string())
                        }
                    }
                }
            };
            let _ = sock.write_all(reply.as_bytes()).await;
            let _ = sock.shutdown().await;
        });
    }
}
