//! The orchestration loop.
//!
//! A turn goes: user text -> append to thread -> build a [`ChatRequest`] from
//! the thread's history -> stream from the thread's provider -> forward each
//! delta as a [`ChatEvent`] -> append the finished assistant message -> save.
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

use crate::provider::{ChatRequest, Completion, ProviderInfo, ProviderRegistry, StreamEvent};
use crate::settings::Settings;
use crate::store::ThreadStore;
use crate::thread::{title_from, Message, Part, Role, Thread, ThreadSummary, DEFAULT_TITLE};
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
    /// The turn ended. `message.error` is set if it failed or was stopped.
    Finished { thread_id: String, message: Message },
}

pub type Emit = Arc<dyn Fn(ChatEvent) + Send + Sync>;

pub struct Harness {
    store: ThreadStore,
    registry: ProviderRegistry,
    settings: RwLock<Settings>,
    settings_path: PathBuf,
    /// Serialises read-modify-write cycles on thread files.
    write_lock: AsyncMutex<()>,
    /// Turns in flight, by thread id.
    running: Mutex<HashMap<String, CancellationToken>>,
}

impl Harness {
    /// `data_dir` holds `settings.json` and a `threads/` directory.
    pub fn open(data_dir: impl Into<PathBuf>, registry: ProviderRegistry) -> Result<Self> {
        let data_dir = data_dir.into();
        let settings_path = data_dir.join("settings.json");
        Ok(Self {
            store: ThreadStore::new(data_dir.join("threads"))?,
            registry,
            settings: RwLock::new(Settings::load(&settings_path)?),
            settings_path,
            write_lock: AsyncMutex::new(()),
            running: Mutex::new(HashMap::new()),
        })
    }

    // ----- providers & settings -------------------------------------------------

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
        drop(s);
        self.store.save(&thread)?;
        Ok(thread)
    }

    pub async fn delete_thread(&self, id: &str) -> Result<()> {
        self.stop(id);
        let _g = self.write_lock.lock().await;
        self.store.delete(id)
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

    async fn modify(&self, id: &str, f: impl FnOnce(&mut Thread)) -> Result<Thread> {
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

        // Fail fast, before touching the thread, if the provider can't run.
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
        {
            let mut running = self.running.lock().unwrap();
            if running.contains_key(thread_id) {
                return Err(Error::Busy);
            }
            running.insert(thread_id.to_string(), token.clone());
        }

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
                self.running.lock().unwrap().remove(thread_id);
                return Err(e);
            }
        };

        let this = Arc::clone(self);
        let snapshot = thread.clone();
        tokio::spawn(async move {
            this.run_turn(snapshot, token, emit).await;
        });
        Ok(thread)
    }

    async fn run_turn(self: Arc<Self>, thread: Thread, token: CancellationToken, emit: Emit) {
        let thread_id = thread.id.clone();
        let message_id = Uuid::new_v4().to_string();
        emit(ChatEvent::Started {
            thread_id: thread_id.clone(),
            message_id: message_id.clone(),
            model: thread.model.clone(),
        });

        let mut partial = Partial::default();
        let outcome = tokio::select! {
            r = self.generate(&thread, &thread_id, &message_id, &emit, &mut partial) => r,
            _ = token.cancelled() => Err(Error::Cancelled),
        };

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

        let saved = {
            let _g = self.write_lock.lock().await;
            self.store.load(&thread_id).and_then(|mut t| {
                t.messages.push(message.clone());
                t.updated_at = Utc::now();
                self.store.save(&t)
            })
        };
        if let Err(e) = saved {
            // Thread deleted mid-turn, or a disk error: still tell the UI.
            message
                .error
                .get_or_insert_with(|| format!("could not save reply: {e}"));
        }
        self.running.lock().unwrap().remove(&thread_id);
        emit(ChatEvent::Finished { thread_id, message });
    }

    async fn generate(
        &self,
        thread: &Thread,
        thread_id: &str,
        message_id: &str,
        emit: &Emit,
        partial: &mut Partial,
    ) -> Result<Completion> {
        let provider = self.registry.get(&thread.provider)?;
        let settings = self.settings.read().await.provider(&thread.provider);
        let request = ChatRequest {
            model: thread.model.clone(),
            system: thread.system_prompt.clone(),
            messages: thread.history().cloned().collect(),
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
