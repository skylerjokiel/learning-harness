//! MCP (Model Context Protocol) servers: outside programs that give models
//! more tools.
//!
//! The user lists servers in Settings ([`McpServerConfig`]). The
//! [`McpManager`] connects to each enabled one when it is first needed, keeps
//! the connection open, and lists its tools. The harness offers those tools
//! to models as `mcp__<server>__<tool>`, next to its built-in tools (see
//! [`crate::tools`]), and asks the user before running one unless the
//! server's [`ApprovalMode`] says otherwise.

pub mod catalog;
pub mod client;
mod transport;

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use client::{McpClient, McpTool, ServerInfo, ToolOutput, LEGACY_VERSION, MODERN_VERSION};
use transport::{HttpTransport, StdioTransport, Transport};

/// How long a server may take to start and list its tools. Generous, because
/// `npx`/`uvx` may download the server the first time.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
/// How long to wait for an answer to `server/discover` before deciding a
/// stdio server is an older one waiting for `initialize`.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// One MCP server, as the user configured it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpServerConfig {
    /// Unique; part of the tool names models see. Letters, digits, `-`, `_`.
    pub name: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(flatten)]
    pub transport: McpTransport,
    #[serde(default)]
    pub approval: ApprovalMode,
    /// Tools the user chose "Always allow" for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub always_allow: Vec<String>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "transport", rename_all = "snake_case")]
pub enum McpTransport {
    /// A program the harness starts, talking JSON-RPC over stdin/stdout.
    Stdio {
        command: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
    },
    /// A server already running somewhere, reached over Streamable HTTP.
    Http {
        url: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
    },
}

/// When the user is asked before a server's tool runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode {
    /// Ask for every tool, unless the user chose "Always allow" for it.
    #[default]
    Ask,
    /// Run tools the server marks read-only without asking; ask for the rest.
    AllowReadOnly,
    /// Never ask.
    AllowAll,
}

impl McpServerConfig {
    /// Whether calling `tool` needs the user's go-ahead.
    pub fn needs_approval(&self, tool: &str, read_only: bool) -> bool {
        if self.always_allow.iter().any(|t| t == tool) {
            return false;
        }
        match self.approval {
            ApprovalMode::Ask => true,
            ApprovalMode::AllowReadOnly => !read_only,
            ApprovalMode::AllowAll => false,
        }
    }
}

/// Check a list of servers before saving it.
pub fn validate(servers: &[McpServerConfig]) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    for s in servers {
        if s.name.is_empty()
            || s.name.len() > 32
            || !s
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(format!(
                "MCP server name \"{}\" must be 1-32 letters, digits, - or _",
                s.name
            ));
        }
        if !seen.insert(s.name.to_ascii_lowercase()) {
            return Err(format!("two MCP servers are named \"{}\"", s.name));
        }
        match &s.transport {
            McpTransport::Stdio { command, .. } if command.trim().is_empty() => {
                return Err(format!("MCP server \"{}\" needs a command", s.name));
            }
            McpTransport::Http { url, .. }
                if !(url.trim().starts_with("http://") || url.trim().starts_with("https://")) =>
            {
                return Err(format!(
                    "MCP server \"{}\" needs an http:// or https:// URL",
                    s.name
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

/// The name a model sees for a server's tool: `mcp__<server>__<tool>`, made
/// to fit the APIs' rules (letters, digits, `_`, `-`; at most 64 long).
pub fn exposed_name(server: &str, tool: &str) -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    };
    let name = format!("mcp__{}__{}", clean(server), clean(tool));
    if name.len() <= 64 {
        return name;
    }
    // Too long: keep the start and add a short hash of the full name.
    let hash = name.bytes().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100000001b3)
    });
    format!("{}_{:08x}", &name[..55], hash as u32)
}

/// What Settings shows for a server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpServerStatus {
    pub name: String,
    pub state: McpState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_info: Option<ServerInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<String>,
    #[serde(default)]
    pub tools: Vec<McpToolInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpState {
    Disabled,
    /// Not connected yet (it connects when a thread first needs it).
    Idle,
    Connected,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpToolInfo {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub description: String,
    pub read_only: bool,
}

/// A live connection and the tools it listed.
pub struct Connection {
    pub client: McpClient,
    pub tools: Vec<McpTool>,
}

impl Connection {
    pub fn tool(&self, name: &str) -> Option<&McpTool> {
        self.tools.iter().find(|t| t.name == name)
    }
}

/// Connect to a server and list its tools.
pub async fn connect(config: &McpServerConfig) -> Result<Connection, String> {
    let work = async {
        let transport = match &config.transport {
            McpTransport::Stdio {
                command,
                args,
                env,
                cwd,
            } => Transport::Stdio(
                StdioTransport::spawn(command, args, env, cwd.as_deref())
                    .map_err(|e| e.to_string())?,
            ),
            McpTransport::Http { url, headers } => {
                Transport::Http(HttpTransport::new(url, headers))
            }
        };
        let client = McpClient::connect(transport, PROBE_TIMEOUT).await?;
        let tools = client.list_tools().await?;
        Ok(Connection { client, tools })
    };
    tokio::time::timeout(CONNECT_TIMEOUT, work)
        .await
        .unwrap_or_else(|_| {
            Err(format!(
                "the server did not finish starting within {} seconds",
                CONNECT_TIMEOUT.as_secs()
            ))
        })
}

/// One configured server and its connection, if any.
struct Slot {
    config: McpServerConfig,
    /// Held while connecting, so two threads don't start the server twice.
    conn: tokio::sync::Mutex<Option<Arc<Connection>>>,
    last_error: Mutex<Option<String>>,
}

/// The connections to the user's MCP servers.
#[derive(Default)]
pub struct McpManager {
    slots: Mutex<HashMap<String, Arc<Slot>>>,
}

impl McpManager {
    pub fn new(servers: &[McpServerConfig]) -> Self {
        let m = Self::default();
        m.sync(servers);
        m
    }

    /// Match the connections to a new list of servers: keep the ones whose
    /// settings didn't change, drop the rest (their processes stop).
    pub fn sync(&self, servers: &[McpServerConfig]) {
        let mut slots = self.slots.lock().unwrap();
        slots.retain(|name, slot| {
            servers
                .iter()
                .any(|s| &s.name == name && same_connection(s, &slot.config))
        });
        for s in servers {
            match slots.get(&s.name) {
                // Approval settings can change without reconnecting.
                Some(slot) if slot.config == *s => {}
                Some(slot) => {
                    let conn = slot.conn.try_lock().ok().and_then(|c| c.clone());
                    let new = Slot {
                        config: s.clone(),
                        conn: tokio::sync::Mutex::new(conn),
                        last_error: Mutex::new(slot.last_error.lock().unwrap().clone()),
                    };
                    slots.insert(s.name.clone(), Arc::new(new));
                }
                None => {
                    slots.insert(
                        s.name.clone(),
                        Arc::new(Slot {
                            config: s.clone(),
                            conn: tokio::sync::Mutex::new(None),
                            last_error: Mutex::new(None),
                        }),
                    );
                }
            }
        }
    }

    fn slot(&self, name: &str) -> Option<Arc<Slot>> {
        self.slots.lock().unwrap().get(name).cloned()
    }

    /// The server's live connection, connecting first if needed.
    pub async fn connection(&self, name: &str) -> Result<Arc<Connection>, String> {
        let slot = self.slot(name).ok_or_else(|| {
            format!("there is no MCP server named \"{name}\" in Settings any more")
        })?;
        if !slot.config.enabled {
            return Err(format!(
                "the MCP server \"{name}\" is turned off in Settings"
            ));
        }
        let mut conn = slot.conn.lock().await;
        if let Some(c) = conn.as_ref().filter(|c| !c.client.is_closed()) {
            return Ok(c.clone());
        }
        match connect(&slot.config).await {
            Ok(c) => {
                let c = Arc::new(c);
                *conn = Some(c.clone());
                *slot.last_error.lock().unwrap() = None;
                Ok(c)
            }
            Err(e) => {
                *conn = None;
                *slot.last_error.lock().unwrap() = Some(e.clone());
                Err(e)
            }
        }
    }

    /// Drop a server's connection; the next use reconnects.
    pub async fn disconnect(&self, name: &str) {
        if let Some(slot) = self.slot(name) {
            if let Some(c) = slot.conn.lock().await.take() {
                c.client.close().await;
            }
        }
    }

    /// The enabled servers' connections, connecting to them all at once.
    /// Servers that fail are returned as errors, by name.
    pub async fn connect_all(&self) -> Vec<(String, Result<Arc<Connection>, String>)> {
        let names: Vec<String> = {
            let slots = self.slots.lock().unwrap();
            let mut n: Vec<String> = slots
                .values()
                .filter(|s| s.config.enabled)
                .map(|s| s.config.name.clone())
                .collect();
            n.sort();
            n
        };
        let tasks = names.iter().map(|n| self.connection(n));
        let results = futures::future::join_all(tasks).await;
        names.into_iter().zip(results).collect()
    }

    /// What Settings shows. With `connect`, connects to enabled servers first.
    pub async fn status(&self, servers: &[McpServerConfig], connect: bool) -> Vec<McpServerStatus> {
        if connect {
            self.connect_all().await;
        }
        let mut out = Vec::new();
        for s in servers {
            let slot = self.slot(&s.name);
            let conn = match &slot {
                Some(slot) => slot.conn.try_lock().ok().and_then(|c| c.clone()),
                None => None,
            };
            let error = slot
                .as_ref()
                .and_then(|s| s.last_error.lock().unwrap().clone());
            out.push(match (s.enabled, conn, error) {
                (false, _, _) => status_of(&s.name, McpState::Disabled, None, None),
                (true, Some(c), _) => status_of(&s.name, McpState::Connected, Some(&c), None),
                (true, None, Some(e)) => status_of(&s.name, McpState::Failed, None, Some(e)),
                (true, None, None) => status_of(&s.name, McpState::Idle, None, None),
            });
        }
        out
    }
}

/// Status of a connection made just to test a configuration.
pub fn status_of(
    name: &str,
    state: McpState,
    conn: Option<&Connection>,
    error: Option<String>,
) -> McpServerStatus {
    McpServerStatus {
        name: name.to_string(),
        state,
        error,
        server_info: conn.and_then(|c| c.client.server_info.clone()),
        protocol_version: conn.map(|c| c.client.protocol_version.clone()),
        tools: conn
            .map(|c| {
                c.tools
                    .iter()
                    .map(|t| McpToolInfo {
                        name: t.name.clone(),
                        title: t.title.clone(),
                        description: t.description.clone(),
                        read_only: t.read_only,
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// Whether two configs reach the server the same way (so a connection can
/// be kept when only approval settings changed).
fn same_connection(a: &McpServerConfig, b: &McpServerConfig) -> bool {
    a.name == b.name && a.enabled == b.enabled && a.transport == b.transport
}

/// Arguments for a tool call: the model's input, or an empty object.
pub fn arguments(input: &Value) -> Value {
    if input.is_object() {
        input.clone()
    } else {
        Value::Object(Default::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn stdio(name: &str) -> McpServerConfig {
        McpServerConfig {
            name: name.into(),
            enabled: true,
            transport: McpTransport::Stdio {
                command: "x".into(),
                args: vec![],
                env: BTreeMap::new(),
                cwd: None,
            },
            approval: ApprovalMode::Ask,
            always_allow: vec![],
        }
    }

    #[test]
    fn config_json_shape() {
        let v = serde_json::to_value(stdio("notes")).unwrap();
        assert_eq!(
            v,
            json!({"name": "notes", "enabled": true, "transport": "stdio", "command": "x", "approval": "ask"})
        );
        let http: McpServerConfig = serde_json::from_value(
            json!({"name": "w", "transport": "http", "url": "https://x/mcp"}),
        )
        .unwrap();
        assert!(http.enabled);
        assert_eq!(http.approval, ApprovalMode::Ask);
    }

    #[test]
    fn names_and_validation() {
        assert_eq!(exposed_name("notes", "search"), "mcp__notes__search");
        assert_eq!(exposed_name("my server", "a.b"), "mcp__my_server__a_b");
        let long = exposed_name("server", &"t".repeat(80));
        assert_eq!(long.len(), 64);
        assert_ne!(long, exposed_name("server", &"t".repeat(81)));

        assert!(validate(&[stdio("a"), stdio("b")]).is_ok());
        assert!(validate(&[stdio("a"), stdio("A")]).is_err());
        assert!(validate(&[stdio("has space")]).is_err());
    }

    #[test]
    fn approval_rules() {
        let mut s = stdio("a");
        assert!(s.needs_approval("t", true));
        s.approval = ApprovalMode::AllowReadOnly;
        assert!(!s.needs_approval("t", true));
        assert!(s.needs_approval("t", false));
        s.always_allow.push("t".into());
        assert!(!s.needs_approval("t", false));
        s.approval = ApprovalMode::AllowAll;
        assert!(!s.needs_approval("u", false));
    }
}
