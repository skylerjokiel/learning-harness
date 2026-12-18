use thiserror::Error;

/// Every error the core can return. Kept as one enum so the GUI layer can turn
/// any of them into a string for the user.
#[derive(Debug, Error)]
pub enum Error {
    #[error("thread not found: {0}")]
    ThreadNotFound(String),

    #[error("unknown provider: {0}")]
    UnknownProvider(String),

    #[error("{provider} is not configured: {reason}")]
    NotConfigured { provider: String, reason: String },

    #[error("API error ({status}): {message}")]
    Api { status: u16, message: String },

    #[error("stream error: {0}")]
    Stream(String),

    #[error("{0} is not in the allowed models (change this in Settings)")]
    ModelNotAllowed(String),

    #[error("invalid settings: {0}")]
    InvalidSettings(String),

    #[error("no skill named /{0} (type / to see the skills you have)")]
    SkillNotFound(String),

    #[error("invalid skill: {0}")]
    InvalidSkill(String),

    #[error("MCP: {0}")]
    Mcp(String),

    #[error("a reply is already being generated in this thread")]
    Busy,

    #[error("goal: {0}")]
    Goal(String),

    #[error("cancelled")]
    Cancelled,

    #[error(transparent)]
    Http(#[from] reqwest::Error),

    #[error(transparent)]
    Io(#[from] std::io::Error),

    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

impl Error {
    /// The API refused earlier reasoning because something before it changed
    /// since it was produced (the tool list, the system prompt, a message).
    /// Retrying with `drop_mismatched_thinking` gets the thread going again.
    pub fn is_thinking_binding_mismatch(&self) -> bool {
        matches!(self, Error::Api { status: 400, message }
            if message.contains("bound to a different conversation"))
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
