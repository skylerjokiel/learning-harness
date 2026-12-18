//! The orchestration loop.
//!
//! A turn goes: user text -> append to thread -> build a [`ChatRequest`] from
//! the thread's history -> stream from the thread's provider -> forward each
//! delta as a [`ChatEvent`] -> append the finished assistant message -> save.
//! If the reply asks for tools, the harness runs them, saves the reply and the
//! results together, and asks the model again, up to [`MAX_TOOL_ROUNDS`]
//! times. The tools themselves live in [`crate::tools`].
//!
//! The harness is UI-agnostic: it reports progress through a callback, which
//! the Tauri app turns into window events.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use chrono::Utc;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex as AsyncMutex, RwLock};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::goal::{self, Goal};
use crate::log::{LogEntry, LogKind, LogStore};
use crate::mcp::{self, McpManager, McpServerConfig, McpServerStatus, McpState};
use crate::provider::{
    ChatRequest, Completion, ProviderInfo, ProviderRegistry, StreamEvent, ToolSpec,
};
use crate::settings::{ProviderSettings, Settings};
use crate::skills::{self, Skill, SkillInfo, SkillStore, SkillUse};
use crate::store::ThreadStore;
use crate::thread::{title_from, Message, Part, Role, Thread, ThreadSummary, DEFAULT_TITLE};
use crate::tools::{
    goal_tool_specs, skill_tool_specs, tool_specs, CallContext, McpToolRef, ToolSet,
};
use crate::trace::{RequestShape, RequestTrace, Stopwatch, ToolRun};
use crate::{Error, Result};

/// Progress of an assistant turn, for the UI.
#[allow(clippy::large_enum_variant)] // short-lived, one per delta
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChatEvent {
    Started {
        thread_id: String,
        message_id: String,
        model: String,
    },
    TextDelta {
        thread_id: String,
        message_id: String,
        text: String,
    },
    ThinkingDelta {
        thread_id: String,
        message_id: String,
        text: String,
    },
    Notice {
        thread_id: String,
        message_id: String,
        message: String,
    },
    /// A message was saved to the thread while a turn runs: an assistant reply
    /// that called tools, the tools' results, or a message from another
    /// thread.
    MessageAdded { thread_id: String, message: Message },
    /// A tool started running (after the user approved it, if needed).
    ToolStarted {
        thread_id: String,
        call_id: String,
        name: String,
    },
    /// A tool call waits for the user to allow or deny it.
    ApprovalRequested { request: ApprovalRequest },
    /// The user answered, or the turn was stopped (`Deny`).
    ApprovalResolved {
        thread_id: String,
        call_id: String,
        decision: ApprovalDecision,
    },
    /// An entry was added to the shared log of `primary_id`'s family.
    LogAppended { primary_id: String, entry: LogEntry },
    /// The turn ended. `message.error` is set if it failed or was stopped.
    Finished { thread_id: String, message: Message },
    /// The thread's goal changed: set, checked, re-planned, paused, ended,
    /// or cleared (`goal: None`).
    GoalUpdated {
        thread_id: String,
        goal: Option<crate::goal::Goal>,
    },
}

/// A tool call the user has to allow first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub thread_id: String,
    pub call_id: String,
    /// The name the model used, such as `mcp__notes__search`.
    pub tool: String,
    pub server: String,
    /// The tool's name on its server.
    pub server_tool: String,
    pub input: serde_json::Value,
    pub read_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    AllowOnce,
    /// Allow, and don't ask again for this tool of this server.
    AlwaysAllow,
    Deny,
}

/// Most model calls in one turn. Each tool round is one call.
pub const MAX_TOOL_ROUNDS: usize = 8;

pub type Emit = Arc<dyn Fn(ChatEvent) + Send + Sync>;

pub struct Harness {
    store: ThreadStore,
    logs: LogStore,
    pub(crate) skills: SkillStore,
    registry: ProviderRegistry,
    settings: RwLock<Settings>,
    settings_path: PathBuf,
    data_dir: PathBuf,
    /// Serialises read-modify-write cycles on thread files.
    write_lock: AsyncMutex<()>,
    /// Turns in flight, by thread id.
    running: Mutex<HashMap<String, CancellationToken>>,
    /// Messages from other threads waiting for a busy thread's turn to end.
    pub(crate) inbox: Mutex<HashMap<String, Vec<Message>>>,
    /// Wake-ups used so far, by chain id.
    chains: Mutex<HashMap<String, u32>>,
    /// Chains with their own wake-up limit (goal turns), by chain id.
    chain_limits: Mutex<HashMap<String, u32>>,
    /// Connections to the user's MCP servers.
    pub(crate) mcp: McpManager,
    /// Tool calls waiting for the user, by call id.
    approvals: Mutex<HashMap<String, PendingApproval>>,
}

struct PendingApproval {
    request: ApprovalRequest,
    answer: tokio::sync::oneshot::Sender<ApprovalDecision>,
}

impl Harness {
    /// `data_dir` holds `settings.json` and the `threads/`, `logs/` and
    /// `skills/` directories.
    pub fn open(data_dir: impl Into<PathBuf>, registry: ProviderRegistry) -> Result<Self> {
        let data_dir = data_dir.into();
        let settings_path = data_dir.join("settings.json");
        let settings = Settings::load(&settings_path)?;
        Ok(Self {
            mcp: McpManager::new(&settings.mcp_servers),
            approvals: Mutex::new(HashMap::new()),
            store: ThreadStore::new(data_dir.join("threads"))?,
            logs: LogStore::new(data_dir.join("logs"))?,
            skills: SkillStore::new(data_dir.join("skills"))?,
            registry,
            settings: RwLock::new(settings),
            settings_path,
            data_dir,
            write_lock: AsyncMutex::new(()),
            running: Mutex::new(HashMap::new()),
            inbox: Mutex::new(HashMap::new()),
            chains: Mutex::new(HashMap::new()),
            chain_limits: Mutex::new(HashMap::new()),
        })
    }

    // ----- providers & settings -------------------------------------------------

    pub(crate) fn provider(&self, id: &str) -> Result<Arc<dyn crate::Provider>> {
        self.registry.get(id)
    }

    pub(crate) fn provider_infos(&self) -> Vec<ProviderInfo> {
        self.registry.infos()
    }

    pub fn providers(&self) -> Vec<ProviderInfo> {
        self.registry.infos()
    }

    pub async fn settings(&self) -> Settings {
        self.settings.read().await.clone()
    }

    pub async fn update_settings(&self, settings: Settings) -> Result<Settings> {
        self.registry.get(&settings.default_provider)?;
        if !settings.is_model_allowed(&settings.default_model) {
            return Err(Error::InvalidSettings(format!(
                "the default model {} is not in the allowed models",
                settings.default_model
            )));
        }
        mcp::validate(&settings.mcp_servers).map_err(Error::InvalidSettings)?;
        settings.save(&self.settings_path)?;
        *self.settings.write().await = settings.clone();
        self.mcp.sync(&settings.mcp_servers);
        Ok(settings)
    }

    // ----- MCP servers ----------------------------------------------------------

    /// Each configured server's state and tools. With `connect`, first
    /// connects to the enabled servers that aren't connected.
    pub async fn mcp_status(&self, connect: bool) -> Vec<McpServerStatus> {
        let servers = self.settings.read().await.mcp_servers.clone();
        self.mcp.status(&servers, connect).await
    }

    /// The built-in integrations, with whether each one's program is
    /// installed.
    pub fn integrations(&self) -> Vec<mcp::catalog::Integration> {
        mcp::catalog::catalog()
    }

    /// The server configuration for an integration and the user's values (a
    /// folder, a token). Not saved: the caller adds it to the settings.
    pub fn integration_config(
        &self,
        id: &str,
        values: &HashMap<String, String>,
    ) -> Result<McpServerConfig> {
        mcp::catalog::config(id, values, &self.data_dir).map_err(Error::Mcp)
    }

    /// On the first run, add the integrations new installs start with. Does
    /// nothing after that, so the user's removals stick. The app calls this
    /// at start; tests and other embedders don't have to.
    pub async fn seed_default_integrations(&self) -> Result<()> {
        let mut settings = self.settings().await;
        if settings.integrations_seeded {
            return Ok(());
        }
        for c in mcp::catalog::defaults(&self.data_dir) {
            if !settings.mcp_servers.iter().any(|s| s.name == c.name) {
                settings.mcp_servers.push(c);
            }
        }
        settings.integrations_seeded = true;
        self.update_settings(settings).await.map(|_| ())
    }

    /// Drop a server's connection and connect again.
    pub async fn reconnect_mcp(&self, name: &str) -> Vec<McpServerStatus> {
        self.mcp.disconnect(name).await;
        let _ = self.mcp.connection(name).await;
        self.mcp_status(false).await
    }

    /// Try a server configuration without saving it: connect, list its tools,
    /// disconnect.
    pub async fn test_mcp_server(&self, config: McpServerConfig) -> McpServerStatus {
        if let Err(e) = mcp::validate(std::slice::from_ref(&config)) {
            return mcp::status_of(&config.name, McpState::Failed, None, Some(e));
        }
        match mcp::connect(&config).await {
            Ok(c) => {
                let s = mcp::status_of(&config.name, McpState::Connected, Some(&c), None);
                c.client.close().await;
                s
            }
            Err(e) => mcp::status_of(&config.name, McpState::Failed, None, Some(e)),
        }
    }

    /// Tool calls waiting for the user.
    pub fn pending_approvals(&self) -> Vec<ApprovalRequest> {
        let mut v: Vec<ApprovalRequest> = self
            .approvals
            .lock()
            .unwrap()
            .values()
            .map(|p| p.request.clone())
            .collect();
        v.sort_by(|a, b| a.call_id.cmp(&b.call_id));
        v
    }

    /// The user's answer to an [`ApprovalRequest`]. "Always allow" is saved
    /// in the server's settings.
    pub async fn resolve_approval(&self, call_id: &str, decision: ApprovalDecision) -> Result<()> {
        let pending = self
            .approvals
            .lock()
            .unwrap()
            .remove(call_id)
            .ok_or_else(|| Error::Mcp("that tool call is no longer waiting".into()))?;
        if decision == ApprovalDecision::AlwaysAllow {
            let mut settings = self.settings().await;
            if let Some(server) = settings
                .mcp_servers
                .iter_mut()
                .find(|s| s.name == pending.request.server)
            {
                if !server.always_allow.contains(&pending.request.server_tool) {
                    server
                        .always_allow
                        .push(pending.request.server_tool.clone());
                }
                settings.save(&self.settings_path)?;
                *self.settings.write().await = settings.clone();
                self.mcp.sync(&settings.mcp_servers);
            }
        }
        let _ = pending.answer.send(decision);
        Ok(())
    }

    /// Ask the user about a tool call and wait for the answer. Stopping the
    /// turn counts as a no.
    pub(crate) async fn ask_approval(
        &self,
        request: ApprovalRequest,
        token: &CancellationToken,
        emit: &Emit,
    ) -> ApprovalDecision {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let (thread_id, call_id) = (request.thread_id.clone(), request.call_id.clone());
        self.approvals.lock().unwrap().insert(
            call_id.clone(),
            PendingApproval {
                request: request.clone(),
                answer: tx,
            },
        );
        emit(ChatEvent::ApprovalRequested { request });
        let decision = tokio::select! {
            d = rx => d.unwrap_or(ApprovalDecision::Deny),
            _ = token.cancelled() => ApprovalDecision::Deny,
        };
        self.approvals.lock().unwrap().remove(&call_id);
        emit(ChatEvent::ApprovalResolved {
            thread_id,
            call_id,
            decision,
        });
        decision
    }

    /// The tools a thread offers from now on: built-in tools per the current
    /// settings, plus the tools of each enabled MCP server that answers. Also
    /// returns a note for each server that didn't.
    async fn build_tool_set(&self, thread: &Thread) -> (ToolSet, Vec<String>) {
        let settings = self.settings().await;
        let mut tools = if settings.thread_tools {
            tool_specs(thread.is_primary())
        } else {
            Vec::new()
        };
        tools.extend(skill_tool_specs());
        if thread.is_primary() {
            tools.extend(goal_tool_specs());
        }
        if settings.inspect_tools {
            tools.extend(crate::inspect::tool_specs(thread.is_primary()));
        }
        let mut set = ToolSet {
            tools,
            mcp: Vec::new(),
        };
        let mut notes = Vec::new();
        for (server, conn) in self.mcp.connect_all().await {
            let conn = match conn {
                Ok(c) => c,
                Err(e) => {
                    notes.push(format!(
                        "The MCP server \"{server}\" could not be reached, so its tools aren't in \
                         this thread: {}",
                        e.lines().next().unwrap_or_default()
                    ));
                    continue;
                }
            };
            for t in &conn.tools {
                let name = mcp::exposed_name(&server, &t.name);
                if set.tools.iter().any(|x| x.name == name) {
                    continue;
                }
                let mut description = if t.description.trim().is_empty() {
                    t.title.clone().unwrap_or_else(|| t.name.clone())
                } else {
                    t.description.clone()
                };
                description = format!("[MCP server \"{server}\"] {description}");
                set.tools.push(ToolSpec {
                    name: name.clone(),
                    description,
                    input_schema: t.input_schema.clone(),
                });
                set.mcp.push(McpToolRef {
                    name,
                    server: server.clone(),
                    tool: t.name.clone(),
                    read_only: t.read_only,
                });
            }
        }
        (set, notes)
    }

    /// `None` if the provider can be used now, else why not.
    pub async fn provider_status(&self, provider_id: &str) -> Result<Option<String>> {
        let provider = self.registry.get(provider_id)?;
        let settings = self.settings.read().await.provider(provider_id);
        Ok(provider.check_configured(&settings))
    }

    /// Check that a provider's credentials work, by calling it. With
    /// `settings`, checks those (unsaved values from the Settings dialog);
    /// otherwise the saved ones. `None` when the key works, else why not.
    pub async fn verify_provider_key(
        &self,
        provider_id: &str,
        settings: Option<ProviderSettings>,
    ) -> Result<Option<String>> {
        let provider = self.registry.get(provider_id)?;
        let settings = match settings {
            Some(s) => s,
            None => self.settings.read().await.provider(provider_id),
        };
        Ok(provider.verify_key(&settings).await)
    }

    // ----- skills ---------------------------------------------------------------

    pub fn list_skills(&self) -> Result<Vec<SkillInfo>> {
        self.skills.list()
    }

    pub fn get_skill(&self, name: &str) -> Result<Skill> {
        self.skills.get(name)
    }

    pub fn save_skill(&self, name: &str, description: &str, instructions: &str) -> Result<Skill> {
        self.skills.save(name, description, instructions, &[])
    }

    pub fn delete_skill(&self, name: &str) -> Result<()> {
        self.skills.delete(name)
    }

    /// The list of skills as models see it.
    pub(crate) fn skills_list_text(&self) -> String {
        skills::list_text(&self.skills.list().unwrap_or_default())
    }

    /// The folder user skills are saved in.
    pub fn skills_dir(&self) -> PathBuf {
        self.skills.dir().to_path_buf()
    }

    // ----- threads --------------------------------------------------------------

    pub fn list_threads(&self) -> Result<Vec<ThreadSummary>> {
        self.store.list()
    }

    /// Global search over thread titles and message text.
    pub fn search_threads(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<crate::search::SearchHit>> {
        self.store.search(query, limit)
    }

    pub fn get_thread(&self, id: &str) -> Result<Thread> {
        self.store.load(id)
    }

    pub async fn create_thread(&self) -> Result<Thread> {
        let s = self.settings.read().await;
        let mut thread = Thread::new(&s.default_provider, &s.default_model);
        thread.system_prompt = s.default_system_prompt.clone();
        drop(s);
        self.store.save(&thread)?;
        Ok(thread)
    }

    /// Delete a thread. Deleting a primary also deletes its sub-threads and
    /// its family's log.
    pub async fn delete_thread(&self, id: &str) -> Result<()> {
        let thread = self.store.load(id)?;
        let mut ids = vec![id.to_string()];
        if thread.is_primary() {
            ids.extend(
                self.store
                    .list()?
                    .into_iter()
                    .filter(|t| t.parent_id.as_deref() == Some(id))
                    .map(|t| t.id),
            );
        }
        for id in &ids {
            self.stop(id);
            self.inbox.lock().unwrap().remove(id);
        }
        let _g = self.write_lock.lock().await;
        for id in &ids {
            self.store.delete(id)?;
        }
        if thread.is_primary() {
            self.logs.delete(id)?;
        }
        Ok(())
    }

    pub(crate) fn save_new_thread(&self, thread: &Thread) -> Result<()> {
        self.store.save(thread)
    }

    // ----- family logs ----------------------------------------------------------

    /// The shared log of a primary thread and its sub-threads.
    pub fn get_log(&self, primary_id: &str) -> Result<Vec<LogEntry>> {
        self.logs.read(primary_id)
    }

    pub(crate) async fn append_log(
        &self,
        primary_id: &str,
        thread_id: &str,
        thread_title: &str,
        thread_role: &str,
        kind: LogKind,
        text: &str,
    ) -> Result<LogEntry> {
        let _g = self.write_lock.lock().await;
        self.logs
            .append(primary_id, thread_id, thread_title, thread_role, kind, text)
    }

    // ----- wake-up budget -------------------------------------------------------

    /// Use one wake-up of `chain`, if any are left.
    pub(crate) fn take_wakeup(&self, chain: &str, max: u32) -> bool {
        let mut chains = self.chains.lock().unwrap();
        let used = chains.entry(chain.to_string()).or_insert(0);
        if *used < max {
            *used += 1;
            true
        } else {
            false
        }
    }

    /// Give `chain` its own wake-up limit instead of the setting's.
    pub(crate) fn set_chain_limit(&self, chain: &str, max: u32) {
        self.chain_limits
            .lock()
            .unwrap()
            .insert(chain.to_string(), max);
    }

    /// The wake-up limit of `chain`, if it has its own.
    pub(crate) fn chain_limit(&self, chain: &str) -> Option<u32> {
        self.chain_limits.lock().unwrap().get(chain).copied()
    }

    pub(crate) fn refund_wakeup(&self, chain: &str) {
        if let Some(used) = self.chains.lock().unwrap().get_mut(chain) {
            *used = used.saturating_sub(1);
        }
    }

    pub async fn rename_thread(&self, id: &str, title: &str) -> Result<Thread> {
        let title = title.trim();
        self.modify(id, |t| {
            t.title = if title.is_empty() {
                DEFAULT_TITLE.into()
            } else {
                title.into()
            }
        })
        .await
    }

    pub async fn set_thread_model(&self, id: &str, provider: &str, model: &str) -> Result<Thread> {
        self.registry.get(provider)?;
        if !self.settings.read().await.is_model_allowed(model) {
            return Err(Error::ModelNotAllowed(model.into()));
        }
        self.modify(id, |t| {
            t.provider = provider.into();
            t.model = model.into();
        })
        .await
    }

    pub async fn set_system_prompt(&self, id: &str, prompt: Option<String>) -> Result<Thread> {
        let prompt = prompt.filter(|p| !p.trim().is_empty());
        self.modify(id, |t| t.system_prompt = prompt).await
    }

    pub(crate) async fn modify(&self, id: &str, f: impl FnOnce(&mut Thread)) -> Result<Thread> {
        let _g = self.write_lock.lock().await;
        let mut thread = self.store.load(id)?;
        f(&mut thread);
        thread.updated_at = Utc::now();
        self.store.save(&thread)?;
        Ok(thread)
    }

    // ----- turns ----------------------------------------------------------------

    pub fn is_running(&self, thread_id: &str) -> bool {
        self.running.lock().unwrap().contains_key(thread_id)
    }

    /// Stop the turn running in a thread, if any.
    pub fn stop(&self, thread_id: &str) -> bool {
        match self.running.lock().unwrap().get(thread_id) {
            Some(token) => {
                token.cancel();
                true
            }
            None => false,
        }
    }

    /// Append a user message and start generating the reply in the
    /// background. Returns the thread with the user message added; the reply
    /// arrives through `emit`.
    pub async fn send_message(
        self: &Arc<Self>,
        thread_id: &str,
        text: &str,
        emit: Emit,
    ) -> Result<Thread> {
        let text = text.trim();
        if text.is_empty() {
            return Err(Error::Stream("message is empty".into()));
        }
        // `/name ...` runs a skill. Look it up before anything is saved, so an
        // unknown command fails without touching the thread.
        let mut goal_condition = None;
        if let Some((name, rest)) = skills::parse_command(text) {
            if name == goal::SKILL
                && self
                    .skills
                    .get(name)
                    .map(|s| s.info.builtin)
                    .unwrap_or(false)
            {
                match self.goal_command(thread_id, rest, &emit).await? {
                    Some(condition) => goal_condition = Some(condition),
                    // Handled without a model turn.
                    None => return self.get_thread(thread_id),
                }
            }
        }
        let skill = match skills::parse_command(text) {
            Some((name, _)) => {
                let s = self.skills.get(name)?;
                Some(SkillUse {
                    name: s.info.name,
                    instructions: s.instructions,
                })
            }
            None => None,
        };
        let token = self.begin_turn(thread_id).await?;
        let list = self.skills_list_text();
        let max_turns = self.settings().await.goal.max_turns;
        let saved = self
            .modify(thread_id, |t| {
                if t.messages.is_empty() && t.title == DEFAULT_TITLE {
                    t.title = match &goal_condition {
                        Some(c) => title_from(c),
                        None => title_from(text),
                    };
                }
                if let Some(c) = &goal_condition {
                    // A new goal replaces any earlier one.
                    t.goal = Some(Goal::new(c, t.messages.len(), max_turns));
                }
                let mut m = Message::user(text);
                m.skill = skill;
                skills::attach_list(&t.messages, &mut m, &list);
                t.messages.push(m);
            })
            .await;
        let thread = match saved {
            Ok(t) => t,
            Err(e) => {
                self.end_turn(thread_id);
                return Err(e);
            }
        };
        if goal_condition.is_some() {
            emit(ChatEvent::GoalUpdated {
                thread_id: thread_id.to_string(),
                goal: thread.goal.clone(),
            });
        }
        // Each message from the user starts a new chain of automatic turns,
        // with more wake-ups while a goal runs.
        let chain = if thread.goal.as_ref().is_some_and(|g| g.status.is_active()) {
            self.new_goal_chain().await
        } else {
            Uuid::new_v4().to_string()
        };
        self.spawn_turn(thread_id.to_string(), chain, true, token, emit);
        Ok(thread)
    }

    /// Check that a turn can run in the thread and mark it as running. Fails
    /// fast, before the thread is touched, if the provider can't run.
    pub(crate) async fn begin_turn(&self, thread_id: &str) -> Result<CancellationToken> {
        let thread = self.store.load(thread_id)?;
        if !self.settings.read().await.is_model_allowed(&thread.model) {
            return Err(Error::ModelNotAllowed(thread.model));
        }
        if let Some(reason) = self.provider_status(&thread.provider).await? {
            return Err(Error::NotConfigured {
                provider: thread.provider,
                reason,
            });
        }
        let token = CancellationToken::new();
        let mut running = self.running.lock().unwrap();
        if running.contains_key(thread_id) {
            return Err(Error::Busy);
        }
        running.insert(thread_id.to_string(), token.clone());
        Ok(token)
    }

    pub(crate) fn end_turn(&self, thread_id: &str) {
        self.running.lock().unwrap().remove(thread_id);
    }

    /// Run a turn claimed with [`Self::begin_turn`] in the background.
    /// `chain` is the chain of automatic turns it belongs to; `by_user` is
    /// true when the user's own message started it.
    pub(crate) fn spawn_turn(
        self: &Arc<Self>,
        thread_id: String,
        chain: String,
        by_user: bool,
        token: CancellationToken,
        emit: Emit,
    ) {
        let this = Arc::clone(self);
        tokio::spawn(async move {
            let last = this.run_turn(&thread_id, &chain, token, emit.clone()).await;
            this.end_turn(&thread_id);
            this.report_to_primary(&thread_id, &chain, by_user, &last, emit.clone())
                .await;
            this.flush_inbox(&thread_id, emit.clone()).await;
            this.after_goal_turn(&thread_id, &last, emit).await;
        });
    }

    /// The tool loop. Returns the turn's last reply.
    async fn run_turn(
        self: &Arc<Self>,
        thread_id: &str,
        chain: &str,
        token: CancellationToken,
        emit: Emit,
    ) -> Message {
        let turn_id = Uuid::new_v4().to_string();
        let mut round = 0;
        loop {
            round += 1;
            let mut message = self
                .model_call(thread_id, &turn_id, round as u32, &token, &emit)
                .await;

            // Tool calls in a usable reply. Results are always saved with the
            // reply, even when the tools are not run, because the API rejects
            // a tool call that has no result.
            let calls: Vec<(String, String, serde_json::Value)> = if message.error.is_none() {
                message
                    .tool_calls()
                    .map(|(id, name, input)| (id.into(), name.into(), input.clone()))
                    .collect()
            } else {
                Vec::new()
            };
            if calls.is_empty() {
                return self.finish(thread_id, message, None, &emit).await;
            }

            let wants_results = message.stop_reason.as_deref() == Some("tool_use");
            let not_run = if token.is_cancelled() {
                Some("Not run: the user stopped this turn.".to_string())
            } else if !wants_results {
                Some(format!(
                    "Not run: the reply ended ({}) before the call was complete.",
                    message.stop_reason.as_deref().unwrap_or("unknown reason")
                ))
            } else if round >= MAX_TOOL_ROUNDS {
                Some(format!(
                    "Not run: this turn reached its limit of {MAX_TOOL_ROUNDS} tool rounds."
                ))
            } else {
                None
            };

            let mut results = Vec::new();
            let mut runs = Vec::new();
            match &not_run {
                Some(reason) => {
                    for (id, name, _) in &calls {
                        let part = Part::ToolResult {
                            tool_call_id: id.clone(),
                            name: name.clone(),
                            content: reason.clone(),
                            is_error: true,
                        };
                        runs.extend(ToolRun::of(&part, 0, true));
                        results.push(part);
                    }
                }
                None => {
                    for (id, name, input) in &calls {
                        let started = Instant::now();
                        // Reload each time: a tool may have changed the thread.
                        let part = match self.store.load(thread_id) {
                            Ok(thread) => {
                                let cx = CallContext {
                                    thread: &thread,
                                    chain,
                                    emit: &emit,
                                    token: &token,
                                };
                                self.run_tool(&cx, id, name, input).await
                            }
                            Err(e) => Part::ToolResult {
                                tool_call_id: id.clone(),
                                name: name.clone(),
                                content: e.to_string(),
                                is_error: true,
                            },
                        };
                        let ms = started.elapsed().as_millis() as u64;
                        runs.extend(ToolRun::of(&part, ms, false));
                        results.push(part);
                    }
                }
            }
            if let Some(trace) = message.trace.as_mut() {
                trace.tool_runs = runs;
            }
            let results = Message::tool_results(results);

            if not_run.is_some() {
                return self.finish(thread_id, message, Some(results), &emit).await;
            }

            // Save the reply and its results together, then go round again.
            let saved = {
                let (m, r) = (message.clone(), results.clone());
                self.modify(thread_id, move |t| {
                    t.messages.push(m);
                    t.messages.push(r);
                })
                .await
            };
            if let Err(e) = saved {
                message.error = Some(format!("could not save reply: {e}"));
                emit(ChatEvent::Finished {
                    thread_id: thread_id.to_string(),
                    message: message.clone(),
                });
                return message;
            }
            for m in [message, results] {
                emit(ChatEvent::MessageAdded {
                    thread_id: thread_id.to_string(),
                    message: m,
                });
            }
        }
    }

    /// One model call: stream a reply and return it as a message (with
    /// `error` set if it failed or was stopped).
    async fn model_call(
        self: &Arc<Self>,
        thread_id: &str,
        turn_id: &str,
        round: u32,
        token: &CancellationToken,
        emit: &Emit,
    ) -> Message {
        let message_id = Uuid::new_v4().to_string();
        let thread = match self.store.load(thread_id) {
            Ok(t) => t,
            Err(e) => {
                let mut m = Message::user("");
                m.id = message_id;
                m.role = Role::Assistant;
                m.parts.clear();
                m.error = Some(e.to_string());
                return m;
            }
        };
        emit(ChatEvent::Started {
            thread_id: thread_id.to_string(),
            message_id: message_id.clone(),
            model: thread.model.clone(),
        });

        let mut thread = thread;
        // Fix the thread's tools at its first request.
        if thread.tool_set.is_none() {
            let (set, notes) = self.build_tool_set(&thread).await;
            for note in notes {
                emit(ChatEvent::Notice {
                    thread_id: thread_id.to_string(),
                    message_id: message_id.clone(),
                    message: note,
                });
            }
            match self
                .modify(thread_id, move |t| {
                    t.tool_set.get_or_insert(set);
                })
                .await
            {
                Ok(t) => thread = t,
                Err(e) => {
                    let mut m = Message::user("");
                    m.id = message_id;
                    m.role = Role::Assistant;
                    m.parts.clear();
                    m.error = Some(e.to_string());
                    return m;
                }
            }
        }
        let mut partial = Partial::default();
        let mut watch = Stopwatch::start();
        let mut shape = RequestShape::default();
        let mut attempts = 1;
        let mut notices = Vec::new();
        let mut outcome = tokio::select! {
            r = self.generate(&thread, thread_id, &message_id, emit, &mut partial, &mut watch, &mut shape, &mut notices) => r,
            _ = token.cancelled() => Err(Error::Cancelled),
        };
        // The API refused earlier reasoning because something before it
        // changed (for example the tools offered, after an upgrade). Remember
        // to drop such reasoning in this thread from now on, and try once more.
        if matches!(&outcome, Err(e) if e.is_thinking_binding_mismatch())
            && !thread.drop_mismatched_thinking
        {
            if let Ok(t) = self
                .modify(thread_id, |t| t.drop_mismatched_thinking = true)
                .await
            {
                thread = t;
                let notice = "Earlier reasoning in this thread no longer matches what came \
                              before it, so it was left out of this request.";
                notices.push(notice.to_string());
                emit(ChatEvent::Notice {
                    thread_id: thread_id.to_string(),
                    message_id: message_id.clone(),
                    message: notice.into(),
                });
                partial = Partial::default();
                watch.restart_stream();
                attempts += 1;
                outcome = tokio::select! {
                    r = self.generate(&thread, thread_id, &message_id, emit, &mut partial, &mut watch, &mut shape, &mut notices) => r,
                    _ = token.cancelled() => Err(Error::Cancelled),
                };
            }
        }

        let mut message = Message {
            id: message_id,
            role: Role::Assistant,
            parts: Vec::new(),
            created_at: Utc::now(),
            provider: Some(thread.provider.clone()),
            model: Some(thread.model.clone()),
            raw: None,
            stop_reason: None,
            usage: None,
            error: None,
            from_thread: None,
            skill: None,
            skills_list: None,
            goal_note: None,
            trace: Some(RequestTrace {
                turn_id: turn_id.to_string(),
                round,
                requested_model: thread.model.clone(),
                started_at: watch.started_at,
                first_token_ms: watch.first_token_ms,
                first_text_ms: watch.first_text_ms,
                duration_ms: watch.elapsed_ms(),
                attempts,
                request: shape,
                stream: watch.stream,
                notices,
                tool_runs: Vec::new(),
            }),
        };
        match outcome {
            Ok(c) => {
                message.parts = c.parts;
                message.model = Some(c.model);
                message.raw = c.raw;
                message.stop_reason = c.stop_reason;
                message.usage = Some(c.usage);
                message.error = c.error;
            }
            Err(e) => {
                message.parts = partial.into_parts();
                message.error = Some(match e {
                    Error::Cancelled => "Stopped.".to_string(),
                    other => other.to_string(),
                });
            }
        }
        message
    }

    /// Save the turn's last reply (and the results of any tool calls in it
    /// that were not run) and tell the UI the turn is over.
    async fn finish(
        &self,
        thread_id: &str,
        mut message: Message,
        results: Option<Message>,
        emit: &Emit,
    ) -> Message {
        let saved = {
            let (m, r) = (message.clone(), results.clone());
            self.modify(thread_id, move |t| {
                t.messages.push(m);
                t.messages.extend(r);
            })
            .await
        };
        if let Err(e) = saved {
            // Thread deleted mid-turn, or a disk error: still tell the UI.
            message
                .error
                .get_or_insert_with(|| format!("could not save reply: {e}"));
        }
        emit(ChatEvent::Finished {
            thread_id: thread_id.to_string(),
            message: message.clone(),
        });
        if let Some(r) = results {
            emit(ChatEvent::MessageAdded {
                thread_id: thread_id.to_string(),
                message: r,
            });
        }
        message
    }

    #[allow(clippy::too_many_arguments)]
    async fn generate(
        &self,
        thread: &Thread,
        thread_id: &str,
        message_id: &str,
        emit: &Emit,
        partial: &mut Partial,
        watch: &mut Stopwatch,
        shape: &mut RequestShape,
        notices: &mut Vec<String>,
    ) -> Result<Completion> {
        let provider = self.registry.get(&thread.provider)?;
        let settings = self.settings.read().await.provider(&thread.provider);
        let request = self.build_request(thread, thread.messages.len()).await;
        let preview = provider.request_preview(&settings, &request);
        *shape = RequestShape::of(&request, preview.as_ref().map(|p| &p["body"]));
        let mut stream = provider.stream(&settings, request).await?;
        let (tid, mid) = (thread_id.to_string(), message_id.to_string());
        while let Some(event) = stream.next().await {
            match event? {
                StreamEvent::TextDelta { text } => {
                    watch.text(&text);
                    partial.text.push_str(&text);
                    emit(ChatEvent::TextDelta {
                        thread_id: tid.clone(),
                        message_id: mid.clone(),
                        text,
                    });
                }
                StreamEvent::ThinkingDelta { text } => {
                    watch.thinking(&text);
                    partial.thinking.push_str(&text);
                    emit(ChatEvent::ThinkingDelta {
                        thread_id: tid.clone(),
                        message_id: mid.clone(),
                        text,
                    });
                }
                StreamEvent::Notice { message } => {
                    notices.push(message.clone());
                    emit(ChatEvent::Notice {
                        thread_id: tid.clone(),
                        message_id: mid.clone(),
                        message,
                    });
                }
                StreamEvent::Completed { completion } => return Ok(completion),
            }
        }
        Err(Error::Stream(
            "stream ended without a completed reply".into(),
        ))
    }

    /// The request a model call sends: the thread's history before message
    /// `upto` (an index into `thread.messages`), with its system prompt and
    /// the tools threads are offered.
    async fn build_request(&self, thread: &Thread, upto: usize) -> ChatRequest {
        // The thread's fixed tool list; empty until its first request.
        let tools = thread
            .tool_set
            .as_ref()
            .map(|s| s.tools.clone())
            .unwrap_or_default();
        ChatRequest {
            model: thread.model.clone(),
            system: thread.system_prompt.clone(),
            messages: thread.messages[..upto]
                .iter()
                .filter(|m| m.error.is_none())
                .map(skills::for_model)
                .collect(),
            tools,
            drop_mismatched_thinking: thread.drop_mismatched_thinking,
        }
    }

    // ----- inspector ------------------------------------------------------------

    /// The HTTP request that produced assistant message `message_id`, rebuilt
    /// from the thread: the history before the message, with the model and
    /// settings the call used. The system prompt and tools are the thread's
    /// current ones; `notes` says when those differ from what the call sent.
    pub async fn inspect_request(
        &self,
        thread_id: &str,
        message_id: &str,
    ) -> Result<serde_json::Value> {
        let thread = self.store.load(thread_id)?;
        let idx = thread
            .messages
            .iter()
            .position(|m| m.id == message_id)
            .ok_or_else(|| Error::Stream(format!("no message {message_id} in this thread")))?;
        let message = &thread.messages[idx];
        let mut request = self.build_request(&thread, idx).await;
        let mut notes = Vec::new();
        if let Some(trace) = &message.trace {
            request.model = trace.requested_model.clone();
            request.drop_mismatched_thinking = trace.request.drop_mismatched_thinking;
            let names: Vec<&str> = request.tools.iter().map(|t| t.name.as_str()).collect();
            if names
                != trace
                    .request
                    .tools
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
            {
                request
                    .tools
                    .retain(|t| trace.request.tools.contains(&t.name));
                notes.push("The tools offered have changed since; this shows today's descriptions of the tools that were offered.".to_string());
            }
            let chars = request.system.as_deref().map_or(0, |s| s.chars().count());
            if chars != trace.request.system_chars {
                notes.push(format!(
                    "The system prompt has changed since: the call sent {} characters, this shows today's {}.",
                    trace.request.system_chars, chars
                ));
            }
            if request.messages.len() != trace.request.messages {
                notes.push(format!(
                    "The call sent {} messages; this rebuild has {} (the thread changed after it).",
                    trace.request.messages,
                    request.messages.len()
                ));
            }
        } else {
            notes.push(
                "This reply was saved before the harness recorded requests, so the model, \
                 system prompt and tools shown are the thread's current ones."
                    .to_string(),
            );
            if let Some(model) = &message.model {
                request.model = model.clone();
            }
        }
        let provider = self.registry.get(&thread.provider)?;
        let settings = self.settings.read().await.provider(&thread.provider);
        let preview = provider
            .request_preview(&settings, &request)
            .ok_or_else(|| Error::Stream(format!("{} can't show its requests", thread.provider)))?;
        Ok(serde_json::json!({ "notes": notes, "request": preview }))
    }
}

/// What has streamed so far, kept so a failed or stopped turn still shows it.
#[derive(Default)]
struct Partial {
    thinking: String,
    text: String,
}

impl Partial {
    fn into_parts(self) -> Vec<Part> {
        let mut parts = Vec::new();
        if !self.thinking.is_empty() {
            parts.push(Part::Thinking {
                text: self.thinking,
            });
        }
        if !self.text.is_empty() {
            parts.push(Part::Text { text: self.text });
        }
        parts
    }
}
