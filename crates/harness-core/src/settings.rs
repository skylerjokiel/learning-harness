//! User settings, persisted as JSON.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::goal::GoalSettings;
use crate::mcp::McpServerConfig;
use crate::provider::anthropic;
use crate::Result;

/// Per-provider configuration. Fields a provider does not use are ignored.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProviderSettings {
    /// API key. When empty, providers fall back to their environment variable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Override the API endpoint (proxies, gateways, local mocks).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    /// Provider and model new threads start with.
    pub default_provider: String,
    pub default_model: String,
    /// System prompt new threads start with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_system_prompt: Option<String>,
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderSettings>,
    /// Models the harness may call. Others are still listed but can't be
    /// picked or sent to. Empty means every model is allowed. Defaults to
    /// Claude Haiku 5.5 only, to keep testing cheap.
    #[serde(default = "default_allowed_models")]
    pub allowed_models: Vec<String>,
    /// Give threads the coordination tools: status board, sub-threads, the
    /// family log and messages between primaries.
    #[serde(default = "yes")]
    pub thread_tools: bool,
    /// Give threads the inspection tools: read the run data of any thread
    /// (calls, tokens, timing, tools, reasoning) and, in primary threads,
    /// run one prompt on several models to compare them.
    #[serde(default = "yes")]
    pub inspect_tools: bool,
    /// How many times threads may wake each other (start a turn in another
    /// thread) per message from the user. Past it, messages are still
    /// delivered but start nothing. 0 turns automatic turns off.
    #[serde(default = "default_max_wakeups")]
    pub max_wakeups_per_chain: u32,
    /// MCP servers whose tools models may use. A thread gets the tools of the
    /// servers enabled when it makes its first request (see
    /// [`crate::tools::ToolSet`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_servers: Vec<McpServerConfig>,
    /// Set once the default integrations were added (see
    /// [`crate::mcp::catalog::defaults`]), so removing them sticks.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub integrations_seeded: bool,
    /// How `/goal` runs: turn budget, evaluator model, wake-ups per turn.
    #[serde(default)]
    pub goal: GoalSettings,
}

fn yes() -> bool {
    true
}

pub const DEFAULT_MAX_WAKEUPS: u32 = 5;

fn default_max_wakeups() -> u32 {
    DEFAULT_MAX_WAKEUPS
}

fn default_allowed_models() -> Vec<String> {
    vec![anthropic::TEST_MODEL.into()]
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            default_provider: anthropic::PROVIDER_ID.into(),
            default_model: anthropic::TEST_MODEL.into(),
            default_system_prompt: None,
            providers: BTreeMap::new(),
            allowed_models: default_allowed_models(),
            thread_tools: true,
            inspect_tools: true,
            max_wakeups_per_chain: DEFAULT_MAX_WAKEUPS,
            mcp_servers: Vec::new(),
            integrations_seeded: false,
            goal: GoalSettings::default(),
        }
    }
}

impl Settings {
    pub fn provider(&self, id: &str) -> ProviderSettings {
        self.providers.get(id).cloned().unwrap_or_default()
    }

    pub fn mcp_server(&self, name: &str) -> Option<&McpServerConfig> {
        self.mcp_servers.iter().find(|s| s.name == name)
    }

    pub fn is_model_allowed(&self, model: &str) -> bool {
        self.allowed_models.is_empty() || self.allowed_models.iter().any(|m| m == model)
    }

    /// Point the default model at an allowed one if it isn't.
    pub fn normalize(&mut self) {
        if !self.is_model_allowed(&self.default_model) {
            self.default_model = self.allowed_models[0].clone();
        }
    }

    /// Load from `path`, or defaults when the file does not exist yet.
    pub fn load(path: &Path) -> Result<Self> {
        let mut settings: Self = match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(e.into()),
        };
        settings.normalize();
        Ok(settings)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        write_atomic(path, &serde_json::to_vec_pretty(self)?)
    }
}

/// Write to a temp file then rename, so a crash never leaves half a file.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp: PathBuf = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert_eq!(Settings::load(&path).unwrap(), Settings::default());
        let mut s = Settings::default();
        s.providers.insert(
            "anthropic".into(),
            ProviderSettings {
                api_key: Some("k".into()),
                base_url: None,
            },
        );
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path).unwrap(), s);
        assert_eq!(s.provider("missing"), ProviderSettings::default());
    }

    #[test]
    fn allowlist() {
        let mut s = Settings::default();
        assert!(s.is_model_allowed("claude-haiku-5-5"));
        assert!(!s.is_model_allowed("claude-opus-5-5"));
        s.allowed_models.clear();
        assert!(s.is_model_allowed("claude-opus-5-5"));

        // Older settings files without the field get the Haiku-only default,
        // and a disallowed default model is moved to an allowed one.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{"default_provider":"anthropic","default_model":"claude-opus-5-5"}"#,
        )
        .unwrap();
        let s = Settings::load(&path).unwrap();
        assert_eq!(s.allowed_models, vec!["claude-haiku-5-5".to_string()]);
        assert_eq!(s.default_model, "claude-haiku-5-5");
    }
}
