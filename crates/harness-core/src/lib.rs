//! # harness-core
//!
//! The provider-agnostic heart of the Learning Harness. It knows nothing about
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
//!   as [`StreamEvent`]s, run any tools the model calls, and save the result.
//! * [`skills`]: named instructions the user runs with `/name`, and that
//!   models can load or save with the `load_skill` and `save_skill` tools.
//! * [`tools`]: the coordination tools. Primary (top-level) threads see a
//!   status board of the other primaries, message them, and start
//!   sub-threads; a primary and its sub-threads share a [`log`]. Each thread's
//!   tool list ([`tools::ToolSet`]) is fixed at its first request.
//! * [`mcp`]: a client for MCP servers (stdio and Streamable HTTP), whose
//!   tools models can call next to the built-in ones, with the user's
//!   approval.
//! * [`goal`]: `/goal <condition>`: plan with sub-threads, then keep working,
//!   turn after turn, until an evaluator model judges the condition met.
//! * [`inspect`]: tools that let a model read the harness's own run data
//!   (any thread's calls, tokens, timing and reasoning) and run one prompt on
//!   several models side by side.
//! * [`trace`]: what the inspector shows about each model call (timing,
//!   tokens, the request's shape, tools run), recorded as the harness works.

pub mod error;
pub mod goal;
pub mod harness;
pub mod inspect;
pub mod log;
pub mod mcp;
pub mod provider;
pub mod search;
pub mod settings;
pub mod skills;
pub mod store;
pub mod thread;
pub mod tools;
pub mod trace;

pub use error::{Error, Result};
pub use harness::{ApprovalDecision, ApprovalRequest, Harness};
pub use provider::{ChatRequest, ModelInfo, Provider, ProviderRegistry, StreamEvent};
pub use settings::Settings;
pub use skills::{Skill, SkillInfo, SkillStore};
pub use store::ThreadStore;
pub use thread::{InboundKind, Message, Part, Role, Thread, ThreadRef, ThreadSummary};
pub use tools::ToolSet;
