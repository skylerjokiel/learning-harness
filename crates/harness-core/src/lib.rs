//! # harness-core
//!
//! The provider-agnostic heart of the Simple AI Harness. It knows nothing about
//! Tauri or any GUI; the desktop app (and, later, a CLI or tests) drive it.
//!
//! The moving parts:
//!
//! * [`thread`]: the data model. A [`Thread`] is an ordered list of
//!   [`Message`]s. Messages hold provider-neutral [`Part`]s (text, thinking)
//!   plus, optionally, the provider's raw content so it can be replayed exactly.
//! * [`provider`]: the [`Provider`] trait every model backend implements, and a
//!   [`ProviderRegistry`] to look them up by id. [`provider::anthropic`] is the
//!   Claude implementation; adding Codex or another model means adding a sibling
//!   module and registering it.
//! * [`store`]: persists threads as JSON files on disk.
//! * [`settings`]: API keys and the default provider/model.
//! * [`harness`]: the orchestration loop that ties it together: take a user
//!   message, build a request from the thread's history, stream the reply back
//!   as [`StreamEvent`]s, and save the result.

pub mod error;
pub mod harness;
pub mod provider;
pub mod settings;
pub mod store;
pub mod thread;

pub use error::{Error, Result};
pub use harness::Harness;
pub use provider::{ChatRequest, ModelInfo, Provider, ProviderRegistry, StreamEvent};
pub use settings::Settings;
pub use store::ThreadStore;
pub use thread::{Message, Part, Role, Thread, ThreadSummary};
