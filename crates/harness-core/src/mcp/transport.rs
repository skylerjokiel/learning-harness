//! The two ways to reach an MCP server: a child process speaking JSON-RPC
//! over stdin/stdout ("stdio"), or an HTTP endpoint ("Streamable HTTP").
//!
//! A transport only moves JSON-RPC messages. Which protocol version is
//! spoken, and what the messages mean, is [`super::client`]'s job.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use futures::StreamExt;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};

use crate::provider::sse::SseParser;

/// Lines of a stdio server's stderr kept for error messages.
const STDERR_LINES: usize = 20;

/// Why a message could not be exchanged.
#[derive(Debug, Clone)]
pub(crate) enum TransportError {
    /// The HTTP server answered with an error status. `body` is the JSON
    /// body, if it had one (a JSON-RPC error, for modern servers).
    Http {
        status: u16,
        body: Option<Value>,
        text: String,
    },
    /// The process exited, the connection failed, or the reply was garbled.
    Failed(String),
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Http { status, text, .. } => {
                let text = text.trim();
                if text.is_empty() {
                    write!(f, "HTTP {status}")
                } else {
                    write!(f, "HTTP {status}: {}", crate::thread::excerpt(text, 300))
                }
            }
            Self::Failed(m) => f.write_str(m),
        }
    }
}

pub(crate) enum Transport {
    Stdio(StdioTransport),
    Http(HttpTransport),
}

impl Transport {
    /// Send a request and wait for its response (the whole JSON-RPC response
    /// object, `result` or `error`). `headers` are only used over HTTP.
    pub async fn request(
        &self,
        message: Value,
        headers: Vec<(String, String)>,
    ) -> Result<Value, TransportError> {
        match self {
            Self::Stdio(t) => t.request(message).await,
            Self::Http(t) => t.request(message, headers).await,
        }
    }

    pub async fn notify(&self, message: Value, headers: Vec<(String, String)>) {
        match self {
            Self::Stdio(t) => t.send(message),
            Self::Http(t) => t.notify(message, headers).await,
        }
    }

    /// The last lines the server wrote to stderr (stdio only).
    pub fn stderr_tail(&self) -> Option<String> {
        match self {
            Self::Stdio(t) => {
                let lines = t.stderr.lock().unwrap();
                (!lines.is_empty()).then(|| lines.iter().cloned().collect::<Vec<_>>().join("\n"))
            }
            Self::Http(_) => None,
        }
    }

    pub fn is_http(&self) -> bool {
        matches!(self, Self::Http(_))
    }

    /// Whether the server is gone for good (stdio process exited).
    pub fn is_closed(&self) -> bool {
        match self {
            Self::Stdio(t) => t.exited.lock().unwrap().is_some(),
            Self::Http(_) => false,
        }
    }

    /// Legacy HTTP servers hand out a session id at `initialize`.
    pub fn set_legacy_protocol(&self, version: &str) {
        if let Self::Http(t) = self {
            *t.legacy_version.lock().unwrap() = Some(version.to_string());
        }
    }

    /// Say goodbye: end a legacy HTTP session. Stdio children are killed when
    /// the transport is dropped.
    pub async fn close(&self) {
        if let Self::Http(t) = self {
            t.close().await;
        }
    }
}

// ----- stdio -------------------------------------------------------------------

type Pending = Arc<Mutex<HashMap<String, oneshot::Sender<Value>>>>;

pub(crate) struct StdioTransport {
    /// Lines to write to the child's stdin.
    out: mpsc::UnboundedSender<String>,
    pending: Pending,
    stderr: Arc<Mutex<VecDeque<String>>>,
    /// Set once stdout closed: why.
    exited: Arc<Mutex<Option<String>>>,
    _child: Arc<tokio::sync::Mutex<Child>>,
}

impl StdioTransport {
    pub fn spawn(
        command: &str,
        args: &[String],
        env: &BTreeMap<String, String>,
        cwd: Option<&str>,
    ) -> Result<Self, TransportError> {
        let mut cmd = Command::new(resolve_command(command));
        cmd.args(args)
            .envs(env)
            .env("PATH", search_path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(dir) = cwd.filter(|d| !d.trim().is_empty()) {
            cmd.current_dir(dir);
        }
        let mut child = cmd.spawn().map_err(|e| {
            TransportError::Failed(format!(
                "could not start `{command}`: {e}. Use the full path to the program if it isn't found."
            ))
        })?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr_pipe = child.stderr.take().expect("piped stderr");

        let (out, mut out_rx) = mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            while let Some(line) = out_rx.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err()
                    || stdin.write_all(b"\n").await.is_err()
                    || stdin.flush().await.is_err()
                {
                    break;
                }
            }
        });

        let stderr = Arc::new(Mutex::new(VecDeque::new()));
        let err_buf = stderr.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr_pipe).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let mut buf = err_buf.lock().unwrap();
                if buf.len() == STDERR_LINES {
                    buf.pop_front();
                }
                buf.push_back(line);
            }
        });

        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let exited = Arc::new(Mutex::new(None));
        let (pend, done, reply) = (pending.clone(), exited.clone(), out.clone());
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                // Stray output is skipped; servers should log to stderr.
                if let Ok(msg) = serde_json::from_str::<Value>(line.trim()) {
                    handle_incoming(&pend, &reply, msg);
                }
            }
            *done.lock().unwrap() = Some("the server process exited".to_string());
            // Dropping the senders fails every request still waiting.
            pend.lock().unwrap().clear();
        });

        Ok(Self {
            out,
            pending,
            stderr,
            exited,
            _child: Arc::new(tokio::sync::Mutex::new(child)),
        })
    }

    fn send(&self, message: Value) {
        let _ = self.out.send(message.to_string());
    }

    async fn request(&self, message: Value) -> Result<Value, TransportError> {
        if let Some(why) = self.exited.lock().unwrap().clone() {
            return Err(TransportError::Failed(why));
        }
        let key = message["id"].to_string();
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(key.clone(), tx);
        self.send(message);
        let res = rx.await;
        self.pending.lock().unwrap().remove(&key);
        res.map_err(|_| {
            TransportError::Failed(
                self.exited
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_else(|| "the server closed the connection".into()),
            )
        })
    }
}

/// A message from a stdio server: a response to us, a notification (ignored)
/// or, from older servers, a request of its own.
fn handle_incoming(pending: &Pending, out: &mpsc::UnboundedSender<String>, msg: Value) {
    let is_response = msg.get("result").is_some() || msg.get("error").is_some();
    if is_response {
        if let Some(tx) = pending.lock().unwrap().remove(&msg["id"].to_string()) {
            let _ = tx.send(msg);
        }
        return;
    }
    if let (Some(id), Some(method)) = (msg.get("id"), msg["method"].as_str()) {
        // Requests from legacy servers. `ping` gets an empty result; the rest
        // (sampling, roots, elicitation) aren't supported.
        let reply = if method == "ping" {
            json!({"jsonrpc": "2.0", "id": id, "result": {}})
        } else {
            json!({"jsonrpc": "2.0", "id": id,
                   "error": {"code": -32601, "message": format!("{method} is not supported by this client")}})
        };
        let _ = out.send(reply.to_string());
    }
}

/// Apps started from the macOS Finder get a bare PATH, so `npx`, `uvx` and
/// friends aren't found. Add the usual install locations.
fn search_dirs() -> Vec<std::path::PathBuf> {
    let mut dirs: Vec<std::path::PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    if cfg!(unix) {
        let mut extra: Vec<std::path::PathBuf> =
            ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"]
                .iter()
                .map(Into::into)
                .collect();
        if let Some(home) = std::env::var_os("HOME") {
            let home = std::path::PathBuf::from(home);
            for d in [".local/bin", ".cargo/bin", ".volta/bin", ".bun/bin"] {
                extra.push(home.join(d));
            }
        }
        for d in extra {
            if !dirs.contains(&d) {
                dirs.push(d);
            }
        }
    }
    dirs
}

fn search_path() -> std::ffi::OsString {
    std::env::join_paths(search_dirs()).unwrap_or_default()
}

/// Whether a program can be started: an existing path, or a bare name found
/// on [`search_dirs`].
pub(crate) fn program_exists(command: &str) -> bool {
    resolve_command(command).is_file()
        || (cfg!(windows) && std::path::Path::new(command).components().count() == 1)
}

/// `command` as given, or found on [`search_dirs`] when it is a bare name.
fn resolve_command(command: &str) -> std::path::PathBuf {
    let path = std::path::Path::new(command);
    if path.components().count() > 1 || cfg!(windows) {
        return path.to_path_buf();
    }
    search_dirs()
        .into_iter()
        .map(|d| d.join(command))
        .find(|c| c.is_file())
        .unwrap_or_else(|| path.to_path_buf())
}

// ----- Streamable HTTP -----------------------------------------------------------

pub(crate) struct HttpTransport {
    client: reqwest::Client,
    url: String,
    headers: BTreeMap<String, String>,
    /// Legacy (2025-11-25 and earlier) servers only: the session they gave us
    /// and the version agreed at `initialize`.
    session: Mutex<Option<String>>,
    legacy_version: Mutex<Option<String>>,
}

impl HttpTransport {
    pub fn new(url: &str, headers: &BTreeMap<String, String>) -> Self {
        Self {
            client: reqwest::Client::new(),
            url: url.trim().to_string(),
            headers: headers.clone(),
            session: Mutex::new(None),
            legacy_version: Mutex::new(None),
        }
    }

    fn post(&self, message: &Value, headers: Vec<(String, String)>) -> reqwest::RequestBuilder {
        let mut req = self
            .client
            .post(&self.url)
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json");
        for (k, v) in &self.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        for (k, v) in headers {
            req = req.header(k, v);
        }
        if let Some(v) = self.legacy_version.lock().unwrap().clone() {
            req = req.header("mcp-protocol-version", v);
        }
        if let Some(s) = self.session.lock().unwrap().clone() {
            req = req.header("mcp-session-id", s);
        }
        req.body(message.to_string())
    }

    async fn notify(&self, message: Value, headers: Vec<(String, String)>) {
        let _ = self.post(&message, headers).send().await;
    }

    async fn request(
        &self,
        message: Value,
        headers: Vec<(String, String)>,
    ) -> Result<Value, TransportError> {
        let id = message["id"].clone();
        let resp = self.post(&message, headers).send().await.map_err(|e| {
            TransportError::Failed(format!("could not reach {}: {}", self.url, chain(&e)))
        })?;
        let status = resp.status();
        if let Some(s) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
        {
            *self.session.lock().unwrap() = Some(s.to_string());
        }
        let is_sse = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|c| c.starts_with("text/event-stream"));
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            let body = serde_json::from_str(&text)
                .ok()
                .or_else(|| sse_messages(&text).into_iter().next());
            return Err(TransportError::Http {
                status: status.as_u16(),
                body,
                text,
            });
        }
        if is_sse {
            // Read events until the response to our request arrives; skip
            // progress and log notifications.
            let mut parser = SseParser::new();
            let mut stream = resp.bytes_stream();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|e| TransportError::Failed(e.to_string()))?;
                for ev in parser.push(&chunk) {
                    if let Some(found) = matching(&ev.data, &id) {
                        return Ok(found);
                    }
                }
            }
            if let Some(found) = parser.finish().and_then(|ev| matching(&ev.data, &id)) {
                return Ok(found);
            }
            return Err(TransportError::Failed(
                "the server closed the stream without answering".into(),
            ));
        }
        let text = resp
            .text()
            .await
            .map_err(|e| TransportError::Failed(e.to_string()))?;
        matching(&text, &id).ok_or_else(|| {
            TransportError::Failed(format!(
                "unexpected reply: {}",
                crate::thread::excerpt(&text, 200)
            ))
        })
    }

    async fn close(&self) {
        let session = self.session.lock().unwrap().take();
        if let Some(s) = session {
            let _ = self
                .client
                .delete(&self.url)
                .header("mcp-session-id", s)
                .send()
                .await;
        }
    }
}

/// An error and its causes, which reqwest keeps out of its own message.
fn chain(e: &dyn std::error::Error) -> String {
    let mut out = e.to_string();
    let mut src = e.source();
    while let Some(s) = src {
        let msg = s.to_string();
        if !out.contains(&msg) {
            out.push_str(": ");
            out.push_str(&msg);
        }
        src = s.source();
    }
    out
}

/// The response with `id` in a JSON body: one object, or a batch (array).
fn matching(text: &str, id: &Value) -> Option<Value> {
    let v: Value = serde_json::from_str(text).ok()?;
    let candidates = match v {
        Value::Array(items) => items,
        other => vec![other],
    };
    candidates
        .into_iter()
        .find(|m| &m["id"] == id && (m.get("result").is_some() || m.get("error").is_some()))
}

/// JSON messages in an SSE body read in full.
fn sse_messages(text: &str) -> Vec<Value> {
    let mut parser = SseParser::new();
    let mut events = parser.push(text.as_bytes());
    events.extend(parser.finish());
    events
        .into_iter()
        .filter_map(|e| serde_json::from_str(&e.data).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_matching_response() {
        let id = json!(3);
        assert!(matching(r#"{"jsonrpc":"2.0","id":3,"result":{}}"#, &id).is_some());
        assert!(matching(r#"{"jsonrpc":"2.0","id":4,"result":{}}"#, &id).is_none());
        assert!(matching(
            r#"[{"jsonrpc":"2.0","method":"notifications/progress"},{"jsonrpc":"2.0","id":3,"error":{"code":1,"message":"x"}}]"#,
            &id
        )
        .is_some());
        assert!(matching("not json", &id).is_none());
    }

    #[test]
    fn path_has_common_install_dirs() {
        let dirs = search_dirs();
        assert!(dirs.iter().any(|d| d.ends_with("usr/local/bin")));
        assert!(dirs.iter().any(|d| d.ends_with("opt/homebrew/bin")));
    }
}
