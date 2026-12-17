//! An MCP client: the protocol on top of a [`Transport`].
//!
//! MCP changed shape in revision 2026-07-28 ("modern"): there is no longer an
//! `initialize` handshake or session. Every request carries the protocol
//! version and client details in `params._meta`, and servers answer
//! `server/discover`. Most servers in the wild still speak the older,
//! handshake-based revisions ("legacy", up to 2025-11-25), so this client is
//! dual-era, as the spec recommends: it probes with `server/discover` and
//! falls back to `initialize` when the server doesn't understand it.
//!
//! Only tools are used: `tools/list` and `tools/call`. Resources, prompts,
//! sampling and elicitation are not supported (yet).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::transport::{Transport, TransportError};

/// The protocol revision this client speaks natively.
pub const MODERN_VERSION: &str = "2026-07-28";
/// The newest handshake-based revision, offered to older servers.
pub const LEGACY_VERSION: &str = "2025-11-25";

const CLIENT_NAME: &str = "simple-ai-harness";

/// JSON-RPC error codes the modern spec reserves; seeing one means the
/// server is modern even though the request failed.
const HEADER_MISMATCH: i64 = -32020;
const MISSING_CAPABILITY: i64 = -32021;
const UNSUPPORTED_VERSION: i64 = -32022;

/// Most `tools/list` pages read, so a broken cursor can't loop forever.
const MAX_PAGES: usize = 50;

/// Longest tool result passed on to the model, in characters.
const MAX_RESULT_CHARS: usize = 100_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerInfo {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// A tool a server offers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpTool {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub description: String,
    pub input_schema: Value,
    /// The server says the tool changes nothing (`readOnlyHint`). A hint
    /// from the server, not a guarantee.
    #[serde(default)]
    pub read_only: bool,
    /// Arguments mirrored into `Mcp-Param-*` headers over HTTP: property
    /// path -> header name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub header_params: Vec<(Vec<String>, String)>,
}

/// What a tool call returned, flattened to text for the model.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolOutput {
    pub text: String,
    pub is_error: bool,
}

#[derive(Debug)]
pub(crate) enum CallError {
    Rpc {
        code: i64,
        message: String,
        data: Value,
    },
    Transport(TransportError),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rpc { code, message, .. } => write!(f, "{message} (error {code})"),
            Self::Transport(e) => write!(f, "{e}"),
        }
    }
}

pub struct McpClient {
    transport: Transport,
    modern: bool,
    /// The protocol version in use.
    pub protocol_version: String,
    pub server_info: Option<ServerInfo>,
    /// Guidance the server gives models, if any.
    pub instructions: Option<String>,
    next_id: AtomicU64,
}

impl McpClient {
    /// Find out which era the server is from and get ready to talk to it.
    pub(crate) async fn connect(
        transport: Transport,
        probe_timeout: Duration,
    ) -> Result<Self, String> {
        let mut c = Self {
            transport,
            modern: true,
            protocol_version: MODERN_VERSION.into(),
            server_info: None,
            instructions: None,
            next_id: AtomicU64::new(1),
        };
        let probe = tokio::time::timeout(
            probe_timeout,
            c.call("server/discover", json!({}), None, vec![]),
        )
        .await;
        let legacy = match probe {
            Ok(Ok(result)) => {
                let versions: Vec<&str> = result["supportedVersions"]
                    .as_array()
                    .map(|v| v.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                if versions.is_empty() || versions.contains(&MODERN_VERSION) {
                    c.server_info =
                        server_info(&result["_meta"]["io.modelcontextprotocol/serverInfo"]);
                    c.instructions = result["instructions"].as_str().map(str::to_string);
                    false
                } else if versions.iter().any(|v| *v < MODERN_VERSION) {
                    true
                } else {
                    return Err(format!(
                        "the server only speaks MCP {}, this app speaks {MODERN_VERSION} and older",
                        versions.join(", ")
                    ));
                }
            }
            Ok(Err(CallError::Rpc {
                code: UNSUPPORTED_VERSION,
                data,
                ..
            })) => {
                let supported: Vec<String> = data["supported"]
                    .as_array()
                    .map(|v| {
                        v.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                if supported.iter().any(|v| v.as_str() < MODERN_VERSION) {
                    true
                } else {
                    return Err(format!(
                        "the server only speaks MCP {}, this app speaks {MODERN_VERSION} and older",
                        supported.join(", ")
                    ));
                }
            }
            Ok(Err(
                e @ CallError::Rpc {
                    code: HEADER_MISMATCH | MISSING_CAPABILITY,
                    ..
                },
            )) => {
                return Err(format!("the server refused the connection: {e}"));
            }
            // Any other JSON-RPC error (unknown method, "not initialized")
            // means a server from before server/discover existed.
            Ok(Err(CallError::Rpc { .. })) => true,
            Ok(Err(CallError::Transport(TransportError::Http {
                status: 400 | 404 | 405,
                ..
            }))) => true,
            Ok(Err(CallError::Transport(TransportError::Http {
                status: 401 | 403,
                text,
                ..
            }))) => {
                return Err(format!(
                    "the server needs you to sign in ({}). Sign-in (OAuth) isn't supported yet; if the \
                     server takes a token, add it as an Authorization header.",
                    crate::thread::excerpt(&text, 120)
                ));
            }
            Ok(Err(CallError::Transport(e))) => return Err(c.with_stderr(e.to_string())),
            // Silence: an older stdio server waiting for `initialize`.
            Err(_) if !c.transport.is_http() => true,
            Err(_) => return Err("the server did not answer".into()),
        };
        if legacy {
            c.initialize().await?;
        }
        Ok(c)
    }

    /// The handshake older servers need before anything else.
    async fn initialize(&mut self) -> Result<(), String> {
        self.modern = false;
        let result = self
            .call(
                "initialize",
                json!({
                    "protocolVersion": LEGACY_VERSION,
                    "capabilities": {},
                    "clientInfo": client_info(),
                }),
                None,
                vec![],
            )
            .await
            .map_err(|e| {
                self.with_stderr(format!("the server did not accept the connection: {e}"))
            })?;
        self.protocol_version = result["protocolVersion"]
            .as_str()
            .unwrap_or(LEGACY_VERSION)
            .to_string();
        self.server_info = server_info(&result["serverInfo"]);
        self.instructions = result["instructions"].as_str().map(str::to_string);
        self.transport.set_legacy_protocol(&self.protocol_version);
        self.transport
            .notify(
                json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
                vec![],
            )
            .await;
        Ok(())
    }

    /// Whether the server is gone for good and needs reconnecting.
    pub fn is_closed(&self) -> bool {
        self.transport.is_closed()
    }

    /// The last lines a stdio server wrote to stderr.
    pub fn stderr_tail(&self) -> Option<String> {
        self.transport.stderr_tail()
    }

    fn with_stderr(&self, message: String) -> String {
        match self.transport.stderr_tail() {
            Some(tail) => format!("{message}\n\nThe server's last output:\n{tail}"),
            None => message,
        }
    }

    /// One JSON-RPC request. `name` is mirrored into `Mcp-Name` over HTTP.
    async fn call(
        &self,
        method: &str,
        params: Value,
        name: Option<&str>,
        extra_headers: Vec<(String, String)>,
    ) -> Result<Value, CallError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut params = match params {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        let mut headers = Vec::new();
        if self.modern {
            params.insert(
                "_meta".into(),
                json!({
                    "io.modelcontextprotocol/protocolVersion": MODERN_VERSION,
                    "io.modelcontextprotocol/clientInfo": client_info(),
                    "io.modelcontextprotocol/clientCapabilities": {},
                }),
            );
            if self.transport.is_http() {
                headers.push(("MCP-Protocol-Version".into(), MODERN_VERSION.into()));
                headers.push(("Mcp-Method".into(), method.into()));
                if let Some(n) = name {
                    headers.push(("Mcp-Name".into(), header_value(n)));
                }
                headers.extend(extra_headers);
            }
        }
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let response = match self.transport.request(message, headers).await {
            Ok(r) => r,
            // A modern server reports protocol errors with an HTTP 4xx and a
            // JSON-RPC error body.
            Err(TransportError::Http {
                body: Some(body), ..
            }) if body["error"].is_object() => body,
            Err(e) => return Err(CallError::Transport(e)),
        };
        if let Some(err) = response.get("error").filter(|e| e.is_object()) {
            return Err(CallError::Rpc {
                code: err["code"].as_i64().unwrap_or(0),
                message: err["message"]
                    .as_str()
                    .unwrap_or("unknown error")
                    .to_string(),
                data: err.get("data").cloned().unwrap_or(Value::Null),
            });
        }
        let result = response.get("result").cloned().unwrap_or(Value::Null);
        if result["resultType"] == "input_required" {
            return Err(CallError::Rpc {
                code: 0,
                message: "the server asked for more input (such as a confirmation or a model \
                          completion), which this app does not support yet"
                    .into(),
                data: Value::Null,
            });
        }
        Ok(result)
    }

    /// Every tool the server offers, in its order.
    pub async fn list_tools(&self) -> Result<Vec<McpTool>, String> {
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let params = match &cursor {
                Some(c) => json!({"cursor": c}),
                None => json!({}),
            };
            let result = self
                .call("tools/list", params, None, vec![])
                .await
                .map_err(|e| self.with_stderr(format!("could not list tools: {e}")))?;
            for t in result["tools"].as_array().into_iter().flatten() {
                if let Some(tool) = parse_tool(t) {
                    tools.push(tool);
                }
            }
            cursor = result["nextCursor"].as_str().map(str::to_string);
            if cursor.is_none() {
                break;
            }
        }
        Ok(tools)
    }

    /// Run a tool. A tool that ran and failed is an `Ok` with `is_error`;
    /// `Err` means the call itself didn't go through.
    pub async fn call_tool(&self, tool: &McpTool, arguments: Value) -> Result<ToolOutput, String> {
        let arguments = match arguments {
            Value::Object(_) => arguments,
            _ => json!({}),
        };
        let extra = tool
            .header_params
            .iter()
            .filter_map(|(path, header)| {
                let mut v = &arguments;
                for key in path {
                    v = v.get(key)?;
                }
                let s = match v {
                    Value::String(s) => s.clone(),
                    Value::Bool(b) => b.to_string(),
                    Value::Number(n) => n.to_string(),
                    _ => return None,
                };
                Some((format!("Mcp-Param-{header}"), header_value(&s)))
            })
            .collect();
        let result = self
            .call(
                "tools/call",
                json!({"name": tool.name, "arguments": arguments}),
                Some(&tool.name),
                extra,
            )
            .await
            .map_err(|e| self.with_stderr(e.to_string()))?;
        Ok(tool_output(&result))
    }

    pub async fn close(&self) {
        self.transport.close().await;
    }
}

fn client_info() -> Value {
    json!({"name": CLIENT_NAME, "version": env!("CARGO_PKG_VERSION")})
}

fn server_info(v: &Value) -> Option<ServerInfo> {
    Some(ServerInfo {
        name: v["name"].as_str()?.to_string(),
        version: v["version"].as_str().map(str::to_string),
    })
}

fn parse_tool(t: &Value) -> Option<McpTool> {
    let name = t["name"].as_str()?.to_string();
    let mut input_schema = t
        .get("inputSchema")
        .cloned()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    // The model APIs want an object schema.
    if input_schema.get("type").is_none() {
        input_schema["type"] = json!("object");
    }
    let header_params = match header_params(&input_schema) {
        Ok(h) => h,
        Err(_) => return None, // the spec says to drop such a tool
    };
    let annotations = &t["annotations"];
    Some(McpTool {
        title: t["title"]
            .as_str()
            .or_else(|| annotations["title"].as_str())
            .map(str::to_string),
        description: t["description"].as_str().unwrap_or_default().to_string(),
        read_only: annotations["readOnlyHint"].as_bool().unwrap_or(false),
        input_schema,
        header_params,
        name,
    })
}

/// Properties marked `x-mcp-header`, reached through `properties` only.
fn header_params(schema: &Value) -> Result<Vec<(Vec<String>, String)>, String> {
    fn walk(
        schema: &Value,
        path: &mut Vec<String>,
        out: &mut Vec<(Vec<String>, String)>,
    ) -> Result<(), String> {
        let Some(props) = schema["properties"].as_object() else {
            return Ok(());
        };
        for (key, prop) in props {
            path.push(key.clone());
            if let Some(h) = prop.get("x-mcp-header") {
                let h = h.as_str().unwrap_or_default();
                let token = !h.is_empty()
                    && h.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
                let primitive = matches!(
                    prop["type"].as_str(),
                    Some("string" | "integer" | "boolean")
                );
                if !token || !primitive {
                    return Err(format!("invalid x-mcp-header on {key}"));
                }
                if out.iter().any(|(_, o)| o.eq_ignore_ascii_case(h)) {
                    return Err(format!("duplicate x-mcp-header {h}"));
                }
                out.push((path.clone(), h.to_string()));
            }
            walk(prop, path, out)?;
            path.pop();
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(schema, &mut Vec::new(), &mut out)?;
    Ok(out)
}

/// A header-safe value: as is when plain ASCII, else the spec's Base64 form.
fn header_value(v: &str) -> String {
    let plain = !v.is_empty()
        && v.trim() == v
        && v.bytes().all(|b| (0x20..=0x7e).contains(&b))
        && !(v.starts_with("=?base64?") && v.ends_with("?="));
    if plain {
        v.to_string()
    } else {
        format!(
            "=?base64?{}?=",
            base64::engine::general_purpose::STANDARD.encode(v.as_bytes())
        )
    }
}

/// A `tools/call` result as text: text content as is, other content
/// described, and structured content as JSON when there's nothing else.
fn tool_output(result: &Value) -> ToolOutput {
    let mut pieces = Vec::new();
    for item in result["content"].as_array().into_iter().flatten() {
        match item["type"].as_str() {
            Some("text") => pieces.push(item["text"].as_str().unwrap_or_default().to_string()),
            Some("image") | Some("audio") => pieces.push(format!(
                "[{} ({}), not shown]",
                item["type"].as_str().unwrap_or_default(),
                item["mimeType"].as_str().unwrap_or("unknown type")
            )),
            Some("resource") => {
                let r = &item["resource"];
                match r["text"].as_str() {
                    Some(t) => pieces.push(t.to_string()),
                    None => pieces.push(format!("[resource {}]", r["uri"].as_str().unwrap_or("?"))),
                }
            }
            Some("resource_link") => pieces.push(format!(
                "[link: {} {}]",
                item["name"].as_str().unwrap_or_default(),
                item["uri"].as_str().unwrap_or_default()
            )),
            _ => pieces.push(item.to_string()),
        }
    }
    if pieces.is_empty() {
        if let Some(s) = result.get("structuredContent").filter(|v| !v.is_null()) {
            pieces.push(s.to_string());
        }
    }
    let mut text = pieces.join("\n");
    if text.chars().count() > MAX_RESULT_CHARS {
        text = text.chars().take(MAX_RESULT_CHARS).collect();
        text.push_str("\n[cut: the result was too long]");
    }
    if text.is_empty() {
        text = "(no output)".into();
    }
    ToolOutput {
        text,
        is_error: result["isError"].as_bool().unwrap_or(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_values() {
        assert_eq!(header_value("us-west1"), "us-west1");
        assert_eq!(
            header_value("Hello, 世界"),
            "=?base64?SGVsbG8sIOS4lueVjA==?="
        );
        assert_eq!(header_value(" padded "), "=?base64?IHBhZGRlZCA=?=");
        assert_eq!(header_value("line1\nline2"), "=?base64?bGluZTEKbGluZTI=?=");
        assert_eq!(
            header_value("=?base64?literal?="),
            "=?base64?PT9iYXNlNjQ/bGl0ZXJhbD89?="
        );
    }

    #[test]
    fn parses_tools_and_header_params() {
        let t = parse_tool(&json!({
            "name": "execute_sql",
            "description": "Run SQL",
            "annotations": {"readOnlyHint": true},
            "inputSchema": {"type": "object", "properties": {
                "region": {"type": "string", "x-mcp-header": "Region"},
                "query": {"type": "string"}
            }}
        }))
        .unwrap();
        assert!(t.read_only);
        assert_eq!(
            t.header_params,
            vec![(vec!["region".to_string()], "Region".to_string())]
        );

        // Invalid annotations drop the tool.
        assert!(parse_tool(&json!({
            "name": "bad",
            "inputSchema": {"type": "object", "properties": {"n": {"type": "number", "x-mcp-header": "N"}}}
        }))
        .is_none());

        // A missing schema becomes an empty object schema.
        let t = parse_tool(&json!({"name": "ping"})).unwrap();
        assert_eq!(t.input_schema, json!({"type": "object"}));
    }

    #[test]
    fn flattens_results() {
        let out = tool_output(&json!({
            "content": [
                {"type": "text", "text": "hello"},
                {"type": "image", "data": "...", "mimeType": "image/png"}
            ],
            "isError": true
        }));
        assert_eq!(out.text, "hello\n[image (image/png), not shown]");
        assert!(out.is_error);
        let out = tool_output(&json!({"content": [], "structuredContent": {"t": 1}}));
        assert_eq!(out.text, r#"{"t":1}"#);
    }
}
