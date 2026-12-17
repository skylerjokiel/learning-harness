//! Connect to an MCP server, print what it offers, and optionally call a tool.
//!
//! ```text
//! cargo run -p harness-core --example mcp-probe -- npx -y @modelcontextprotocol/server-everything
//! cargo run -p harness-core --example mcp-probe -- https://example.com/mcp
//! cargo run -p harness-core --example mcp-probe -- --call echo '{"message":"hi"}' npx -y ...
//! ```

use std::collections::BTreeMap;

use harness_core::mcp::{self, ApprovalMode, McpServerConfig, McpTransport};

#[tokio::main]
async fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let call = if args.first().map(String::as_str) == Some("--call") && args.len() >= 3 {
        let tool = args.remove(1);
        let input = args.remove(1);
        args.remove(0);
        Some((
            tool,
            serde_json::from_str(&input).expect("tool input must be JSON"),
        ))
    } else {
        None
    };
    if args.is_empty() {
        eprintln!("usage: mcp-probe [--call TOOL JSON] (URL | COMMAND [ARGS...])");
        std::process::exit(2);
    }
    let transport = if args[0].starts_with("http://") || args[0].starts_with("https://") {
        McpTransport::Http {
            url: args[0].clone(),
            headers: BTreeMap::new(),
        }
    } else {
        McpTransport::Stdio {
            command: args[0].clone(),
            args: args[1..].to_vec(),
            env: BTreeMap::new(),
            cwd: None,
        }
    };
    let config = McpServerConfig {
        name: "probe".into(),
        enabled: true,
        transport,
        approval: ApprovalMode::Ask,
        always_allow: vec![],
    };
    let conn = match mcp::connect(&config).await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("could not connect: {e}");
            std::process::exit(1);
        }
    };
    let info = conn.client.server_info.clone();
    println!(
        "Connected to {} (MCP {})",
        info.map(|i| format!("{} {}", i.name, i.version.unwrap_or_default()))
            .unwrap_or("a server".into()),
        conn.client.protocol_version
    );
    println!("{} tools:", conn.tools.len());
    for t in &conn.tools {
        let first = t.description.lines().next().unwrap_or_default();
        println!(
            "  {}{}  {}",
            t.name,
            if t.read_only { " (read-only)" } else { "" },
            first
        );
    }
    if let Some((name, input)) = call {
        let tool = conn.tool(&name).expect("no such tool");
        match conn.client.call_tool(tool, input).await {
            Ok(out) => println!(
                "\n{} returned{}:\n{}",
                name,
                if out.is_error { " an error" } else { "" },
                out.text
            ),
            Err(e) => println!("\n{name} failed: {e}"),
        }
    }
    conn.client.close().await;
}
