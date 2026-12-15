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

use chrono::Utc;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex as AsyncMutex, RwLock};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::decision::RouteDecision;
use crate::log::{LogEntry, LogKind, LogStore};
use crate::provider::{ChatRequest, Completion, ProviderInfo, ProviderRegistry, StreamEvent};
use crate::settings::Settings;
use crate::store::ThreadStore;
use crate::thread::{title_from, Message, Part, Role, Thread, ThreadSummary, DEFAULT_TITLE};
use crate::tools::{decide_spec, tool_specs, CallContext};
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
        /// Set in an Auto thread: the decision model's pick for this turn.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        route: Option<RouteDecision>,
    },
    /// An Auto thread is asking the decision model which model to use.
    Routing { thread_id: String },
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
    /// An entry was added to the shared log of `primary_id`'s family.
    LogAppended { primary_id: String, entry: LogEntry },
    /// The turn ended. `message.error` is set if it failed or was stopped.
    Finished { thread_id: String, message: Message },
}

/// Most model calls in one turn. Each tool round is one call.
pub const MAX_TOOL_ROUNDS: usize = 8;

pub type Emit = Arc<dyn Fn(ChatEvent) + Send + Sync>;

pub struct Harness {
    store: ThreadStore,
    logs: LogStore,
    registry: ProviderRegistry,
    settings: RwLock<Settings>,
    settings_path: PathBuf,
    /// Serialises read-modify-write cycles on thread files.
    write_lock: AsyncMutex<()>,
    /// Turns in flight, by thread id.
    running: Mutex<HashMap<String, CancellationToken>>,
    /// Messages from other threads waiting for a busy thread's turn to end.
    pub(crate) inbox: Mutex<HashMap<String, Vec<Message>>>,
    /// Wake-ups used so far, by chain id.
    chains: Mutex<HashMap<String, u32>>,
}

impl Harness {
    /// `data_dir` holds `settings.json` and a `threads/` directory.
    pub fn open(data_dir: impl Into<PathBuf>, registry: ProviderRegistry) -> Result<Self> {
        let data_dir = data_dir.into();
        let settings_path = data_dir.join("settings.json");
        Ok(Self {
            store: ThreadStore::new(data_dir.join("threads"))?,
            logs: LogStore::new(data_dir.join("logs"))?,
            registry,
            settings: RwLock::new(Settings::load(&settings_path)?),
            settings_path,
            write_lock: AsyncMutex::new(()),
            running: Mutex::new(HashMap::new()),
            inbox: Mutex::new(HashMap::new()),
            chains: Mutex::new(HashMap::new()),
        })
    }

    // ----- providers & settings -------------------------------------------------

    pub fn providers(&self) -> Vec<ProviderInfo> {
        self.registry.infos()
    }

    pub(crate) fn registry(&self) -> &ProviderRegistry {
        &self.registry
    }

    /// The provider that serves `model`.
    pub(crate) fn provider_for_model(&self, model: &str) -> Result<String> {
        self.registry
            .infos()
            .into_iter()
            .find(|p| p.models.iter().any(|m| m.id == model))
            .map(|p| p.id)
            .ok_or_else(|| Error::InvalidSettings(format!("no provider serves the model {model}")))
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
        if !settings.is_model_allowed(&settings.decision.model) {
            return Err(Error::InvalidSettings(format!(
                "the decision model {} is not in the allowed models",
                settings.decision.model
            )));
        }
        let d = &settings.decision;
        for m in [&d.model, &d.fast.model, &d.balanced.model, &d.smart.model] {
            self.provider_for_model(m)?;
        }
        settings.save(&self.settings_path)?;
        *self.settings.write().await = settings.clone();
        Ok(settings)
    }

    /// `None` if the provider can be used now, else why not.
    pub async fn provider_status(&self, provider_id: &str) -> Result<Option<String>> {
        let provider = self.registry.get(provider_id)?;
        let settings = self.settings.read().await.provider(provider_id);
        Ok(provider.check_configured(&settings))
    }

    // ----- threads --------------------------------------------------------------

    pub fn list_threads(&self) -> Result<Vec<ThreadSummary>> {
        self.store.list()
    }

    pub fn get_thread(&self, id: &str) -> Result<Thread> {
        self.store.load(id)
    }

    pub async fn create_thread(&self) -> Result<Thread> {
        let s = self.settings.read().await;
        let mut thread = Thread::new(&s.default_provider, &s.default_model);
        thread.system_prompt = s.default_system_prompt.clone();
        thread.auto_route = s.decision.auto_route_new_threads;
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
        kind: LogKind,
        text: &str,
    ) -> Result<LogEntry> {
        let _g = self.write_lock.lock().await;
        self.logs
            .append(primary_id, thread_id, thread_title, kind, text)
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
            t.auto_route = false;
        })
        .await
    }

    /// Turn Auto mode on or off: in Auto, the decision model picks the model
    /// for each turn.
    pub async fn set_thread_auto_route(&self, id: &str, on: bool) -> Result<Thread> {
        self.modify(id, |t| t.auto_route = on).await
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
        let token = self.begin_turn(thread_id).await?;
        let saved = self
            .modify(thread_id, |t| {
                if t.messages.is_empty() && t.title == DEFAULT_TITLE {
                    t.title = title_from(text);
                }
                t.messages.push(Message::user(text));
            })
            .await;
        let thread = match saved {
            Ok(t) => t,
            Err(e) => {
                self.end_turn(thread_id);
                return Err(e);
            }
        };
        // Each message from the user starts a new chain of automatic turns.
        let chain = Uuid::new_v4().to_string();
        self.spawn_turn(thread_id.to_string(), chain, true, token, emit);
        Ok(thread)
    }

    /// Check that a turn can run in the thread and mark it as running. Fails
    /// fast, before the thread is touched, if the provider can't run.
    pub(crate) async fn begin_turn(&self, thread_id: &str) -> Result<CancellationToken> {
        let thread = self.store.load(thread_id)?;
        // An Auto thread needs the decision model; the model it routes to is
        // always an allowed one.
        let (provider, model) = if thread.auto_route {
            let model = self.settings.read().await.decision.model.clone();
            (self.provider_for_model(&model)?, model)
        } else {
            (thread.provider, thread.model)
        };
        if !self.settings.read().await.is_model_allowed(&model) {
            return Err(Error::ModelNotAllowed(model));
        }
        if let Some(reason) = self.provider_status(&provider).await? {
            return Err(Error::NotConfigured { provider, reason });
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
            this.flush_inbox(&thread_id, emit).await;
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
        // In an Auto thread the decision model picks the model once per turn;
        // every tool round of the turn then stays on it.
        let route = match self.store.load(thread_id) {
            Ok(t) if t.auto_route => {
                emit(ChatEvent::Routing {
                    thread_id: thread_id.to_string(),
                });
                tokio::select! {
                    r = self.route(&t) => Some(r),
                    _ = token.cancelled() => None,
                }
            }
            _ => None,
        };
        let mut round = 0;
        loop {
            round += 1;
            let mut message = self
                .model_call(thread_id, &token, &emit, route.as_ref())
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
            match &not_run {
                Some(reason) => {
                    for (id, name, _) in &calls {
                        results.push(Part::ToolResult {
                            tool_call_id: id.clone(),
                            name: name.clone(),
                            content: reason.clone(),
                            is_error: true,
                        });
                    }
                }
                None => {
                    for (id, name, input) in &calls {
                        // Reload each time: a tool may have changed the thread.
                        let part = match self.store.load(thread_id) {
                            Ok(thread) => {
                                let cx = CallContext {
                                    thread: &thread,
                                    chain,
                                    emit: &emit,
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
                        results.push(part);
                    }
                }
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
        token: &CancellationToken,
        emit: &Emit,
        route: Option<&RouteDecision>,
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
        // What this call runs on: the routed model, or the thread's own.
        let (provider, model, effort) = match route {
            Some(r) => match self.provider_for_model(&r.model) {
                Ok(p) => (p, r.model.clone(), Some(r.effort)),
                Err(_) => (thread.provider.clone(), thread.model.clone(), None),
            },
            None => (thread.provider.clone(), thread.model.clone(), None),
        };
        emit(ChatEvent::Started {
            thread_id: thread_id.to_string(),
            message_id: message_id.clone(),
            model: model.clone(),
            route: route.cloned(),
        });

        let mut partial = Partial::default();
        let target = Target {
            provider: &provider,
            model: &model,
            effort,
        };
        let outcome = if token.is_cancelled() {
            Err(Error::Cancelled)
        } else {
            tokio::select! {
                r = self.generate(&thread, &target, &message_id, emit, &mut partial) => r,
                _ = token.cancelled() => Err(Error::Cancelled),
            }
        };

        let mut message = Message {
            id: message_id,
            role: Role::Assistant,
            parts: Vec::new(),
            created_at: Utc::now(),
            provider: Some(provider.clone()),
            model: Some(model.clone()),
            raw: None,
            stop_reason: None,
            usage: None,
            error: None,
            from_thread: None,
            route: route.cloned(),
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

    async fn generate(
        &self,
        thread: &Thread,
        target: &Target<'_>,
        message_id: &str,
        emit: &Emit,
        partial: &mut Partial,
    ) -> Result<Completion> {
        let thread_id = thread.id.as_str();
        let provider = self.registry.get(target.provider)?;
        let all = self.settings.read().await.clone();
        let settings = all.provider(target.provider);
        let mut tools = if all.thread_tools {
            tool_specs(thread.is_primary())
        } else {
            Vec::new()
        };
        if all.decision.decide_tool {
            tools.push(decide_spec());
        }
        let request = ChatRequest {
            model: target.model.to_string(),
            system: thread.system_prompt.clone(),
            messages: thread.history().cloned().collect(),
            tools,
            effort: target.effort,
            output_schema: None,
            max_tokens: None,
        };
        let mut stream = provider.stream(&settings, request).await?;
        let (tid, mid) = (thread_id.to_string(), message_id.to_string());
        while let Some(event) = stream.next().await {
            match event? {
                StreamEvent::TextDelta { text } => {
                    partial.text.push_str(&text);
                    emit(ChatEvent::TextDelta {
                        thread_id: tid.clone(),
                        message_id: mid.clone(),
                        text,
                    });
                }
                StreamEvent::ThinkingDelta { text } => {
                    partial.thinking.push_str(&text);
                    emit(ChatEvent::ThinkingDelta {
                        thread_id: tid.clone(),
                        message_id: mid.clone(),
                        text,
                    });
                }
                StreamEvent::Notice { message } => {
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
}

/// The provider, model and effort one model call runs on.
struct Target<'a> {
    provider: &'a str,
    model: &'a str,
    effort: Option<crate::provider::Effort>,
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
