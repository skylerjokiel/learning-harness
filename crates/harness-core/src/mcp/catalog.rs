//! Built-in integrations: a short list of well-known MCP servers the user can
//! add with one click, and a few that new installs start with.
//!
//! An integration is a [`McpServerConfig`] template. Values the user has to
//! give (a folder, a token) are named in [`Integration::fields`] and written
//! into the template as `{key}`; `{data_dir}` is the app's data folder.
//! Everything here is the official server for its job, run with `npx`
//! (Node.js) or `uvx` (Python's uv), which fetch it on first use.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{ApprovalMode, McpServerConfig, McpTransport};

/// A value the user fills in before adding an integration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Field {
    pub key: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    /// A path to a folder (the UI offers the home folder as a start).
    #[serde(default)]
    pub folder: bool,
    /// Hide what is typed (tokens).
    #[serde(default)]
    pub secret: bool,
    /// Where to get the value, shown under the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
}

/// One entry of the catalog, as Settings lists it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Integration {
    /// Also the server name it is added under.
    pub id: String,
    pub title: String,
    pub description: String,
    /// The program it runs with (`npx`, `uvx`), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires: Option<String>,
    /// Whether that program was found on this computer.
    pub available: bool,
    /// How to install the program when it is missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_hint: Option<String>,
    pub homepage: String,
    #[serde(default)]
    pub fields: Vec<Field>,
    /// New installs start with it turned on.
    pub default_on: bool,
    /// The server configuration, with `{key}` placeholders.
    pub template: McpServerConfig,
}

fn stdio(name: &str, command: &str, args: &[&str], approval: ApprovalMode) -> McpServerConfig {
    McpServerConfig {
        name: name.into(),
        enabled: true,
        transport: McpTransport::Stdio {
            command: command.into(),
            args: args.iter().map(|a| a.to_string()).collect(),
            env: BTreeMap::new(),
            cwd: None,
        },
        approval,
        always_allow: vec![],
    }
}

fn field(key: &str, label: &str) -> Field {
    Field {
        key: key.into(),
        label: label.into(),
        placeholder: None,
        folder: false,
        secret: false,
        help: None,
    }
}

const NODE_HINT: &str = "Install Node.js (brew install node, or nodejs.org) to get npx.";
const UV_HINT: &str = "Install uv (brew install uv, or docs.astral.sh/uv) to get uvx.";

/// The catalog. `available` is filled in by [`catalog`].
fn entries() -> Vec<Integration> {
    let mut memory = stdio(
        "memory",
        "npx",
        &["-y", "@modelcontextprotocol/server-memory"],
        ApprovalMode::AllowReadOnly,
    );
    if let McpTransport::Stdio { env, .. } = &mut memory.transport {
        env.insert("MEMORY_FILE_PATH".into(), "{data_dir}/memory.jsonl".into());
    }
    let github = McpServerConfig {
        name: "github".into(),
        enabled: true,
        transport: McpTransport::Http {
            url: "https://api.githubcopilot.com/mcp/".into(),
            headers: BTreeMap::from([("Authorization".into(), "Bearer {token}".into())]),
        },
        approval: ApprovalMode::AllowReadOnly,
        always_allow: vec![],
    };

    let uv = |id: &str, title: &str, description: &str, args: &[&str], approval, default_on| Integration {
        id: id.into(),
        title: title.into(),
        description: description.into(),
        requires: Some("uvx".into()),
        available: false,
        install_hint: Some(UV_HINT.into()),
        homepage: format!("https://github.com/modelcontextprotocol/servers/tree/main/src/{id}"),
        fields: vec![],
        default_on,
        template: stdio(id, "uvx", args, approval),
    };
    let node = |id: &str, title: &str, description: &str, template: McpServerConfig, default_on| Integration {
        id: id.into(),
        title: title.into(),
        description: description.into(),
        requires: Some("npx".into()),
        available: false,
        install_hint: Some(NODE_HINT.into()),
        homepage: format!("https://github.com/modelcontextprotocol/servers/tree/main/src/{id}"),
        fields: vec![],
        default_on,
        template,
    };

    vec![
        uv(
            "time",
            "Time",
            "The current time in any time zone, and converting between zones.",
            &["mcp-server-time"],
            ApprovalMode::AllowAll,
            true,
        ),
        uv(
            "fetch",
            "Web fetch",
            "Fetch a web page and read it as Markdown.",
            &["mcp-server-fetch"],
            ApprovalMode::Ask,
            true,
        ),
        node(
            "memory",
            "Memory",
            "A knowledge graph models can save facts to and recall across threads. Kept in the app's data folder.",
            memory,
            true,
        ),
        Integration {
            fields: vec![Field {
                placeholder: Some("~/Documents".into()),
                folder: true,
                help: Some("Models can read and change files only inside this folder.".into()),
                ..field("folder", "Folder")
            }],
            ..node(
                "filesystem",
                "Files",
                "Read, write, search and move files in one folder you choose.",
                stdio(
                    "filesystem",
                    "npx",
                    &["-y", "@modelcontextprotocol/server-filesystem", "{folder}"],
                    ApprovalMode::AllowReadOnly,
                ),
                false,
            )
        },
        Integration {
            fields: vec![Field {
                placeholder: Some("~/code/my-project".into()),
                folder: true,
                help: Some("A folder that is a git repository.".into()),
                ..field("repository", "Repository")
            }],
            ..uv(
                "git",
                "Git",
                "Status, diffs, log, branches and commits in one git repository.",
                &["mcp-server-git", "--repository", "{repository}"],
                ApprovalMode::AllowReadOnly,
                false,
            )
        },
        node(
            "sequential-thinking",
            "Sequential thinking",
            "A scratchpad tool for working through a problem step by step, revising as it goes.",
            stdio(
                "sequential-thinking",
                "npx",
                &["-y", "@modelcontextprotocol/server-sequential-thinking"],
                ApprovalMode::AllowAll,
            ),
            false,
        ),
        Integration {
            id: "github".into(),
            title: "GitHub".into(),
            description: "Repositories, issues, pull requests and code search, through GitHub's hosted MCP server."
                .into(),
            requires: None,
            available: true,
            install_hint: None,
            homepage: "https://github.com/github/github-mcp-server".into(),
            fields: vec![Field {
                placeholder: Some("github_pat_…".into()),
                secret: true,
                help: Some(
                    "A personal access token from github.com/settings/personal-access-tokens. \
                     Stored in plain text in Settings, like API keys."
                        .into(),
                ),
                ..field("token", "Personal access token")
            }],
            default_on: false,
            template: github,
        },
    ]
}

/// The catalog, with whether each one's program is installed here.
pub fn catalog() -> Vec<Integration> {
    entries()
        .into_iter()
        .map(|mut i| {
            if let Some(p) = &i.requires {
                i.available = super::transport::program_exists(p);
            }
            i
        })
        .collect()
}

/// The integrations new installs start with: the ones that need no setup,
/// turned on when their program is installed.
pub fn defaults(data_dir: &Path) -> Vec<McpServerConfig> {
    catalog()
        .into_iter()
        .filter(|i| i.default_on && i.fields.is_empty())
        .filter_map(|i| {
            let available = i.available;
            let mut c = fill(&i, &HashMap::new(), data_dir).ok()?;
            c.enabled = available;
            Some(c)
        })
        .collect()
}

/// The server configuration for integration `id` with the user's `values`.
pub fn config(id: &str, values: &HashMap<String, String>, data_dir: &Path) -> Result<McpServerConfig, String> {
    let i = entries()
        .into_iter()
        .find(|i| i.id == id)
        .ok_or_else(|| format!("there is no integration named {id}"))?;
    fill(&i, values, data_dir)
}

fn fill(i: &Integration, values: &HashMap<String, String>, data_dir: &Path) -> Result<McpServerConfig, String> {
    let mut vars: HashMap<String, String> = HashMap::new();
    vars.insert("data_dir".into(), data_dir.display().to_string());
    for f in &i.fields {
        let v = values.get(&f.key).map(|v| v.trim()).unwrap_or_default();
        if v.is_empty() {
            return Err(format!("{} needs a value for {}", i.title, f.label));
        }
        let v = if f.folder { expand_home(v) } else { v.to_string() };
        if f.folder && !Path::new(&v).is_dir() {
            return Err(format!("{v} is not a folder on this computer"));
        }
        vars.insert(f.key.clone(), v);
    }
    let sub = |s: &str| {
        let mut out = s.to_string();
        for (k, v) in &vars {
            out = out.replace(&format!("{{{k}}}"), v);
        }
        out
    };
    let mut c = i.template.clone();
    match &mut c.transport {
        McpTransport::Stdio { args, env, .. } => {
            for a in args.iter_mut() {
                *a = sub(a);
            }
            for v in env.values_mut() {
                *v = sub(v);
            }
        }
        McpTransport::Http { url, headers } => {
            *url = sub(url);
            for v in headers.values_mut() {
                *v = sub(v);
            }
        }
    }
    Ok(c)
}

/// `~/x` -> `$HOME/x`.
fn expand_home(p: &str) -> String {
    match (p.strip_prefix("~/").or(if p == "~" { Some("") } else { None }), std::env::var("HOME")) {
        (Some(rest), Ok(home)) => Path::new(&home).join(rest).display().to_string(),
        _ => p.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_templates() {
        let dir = Path::new("/data");
        let c = config("memory", &HashMap::new(), dir).unwrap();
        match c.transport {
            McpTransport::Stdio { env, .. } => assert_eq!(env["MEMORY_FILE_PATH"], "/data/memory.jsonl"),
            _ => panic!(),
        }
        assert!(config("filesystem", &HashMap::new(), dir).is_err());
        let tmp = std::env::temp_dir().display().to_string();
        let c = config("filesystem", &HashMap::from([("folder".into(), tmp.clone())]), dir).unwrap();
        match c.transport {
            McpTransport::Stdio { args, .. } => assert_eq!(args.last().unwrap(), &tmp),
            _ => panic!(),
        }
        let c = config("github", &HashMap::from([("token".into(), "abc".into())]), dir).unwrap();
        match c.transport {
            McpTransport::Http { headers, .. } => assert_eq!(headers["Authorization"], "Bearer abc"),
            _ => panic!(),
        }
    }

    #[test]
    fn catalog_is_valid() {
        let all = entries();
        let configs: Vec<McpServerConfig> = all.iter().map(|i| i.template.clone()).collect();
        super::super::validate(&configs).unwrap();
        for i in &all {
            assert_eq!(i.id, i.template.name);
        }
        // Only setup-free integrations start on.
        assert!(all.iter().filter(|i| i.default_on).all(|i| i.fields.is_empty()));
    }
}
