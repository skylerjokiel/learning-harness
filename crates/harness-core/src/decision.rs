//! The decision model: a small, fast model the harness and its agents ask
//! for quick judgments, so the expensive models only run when they are
//! worth it.
//!
//! It is used in two ways:
//!
//! * **Routing.** A thread set to *Auto* asks the decision model, before each
//!   turn, which [`Tier`] the next reply needs: `fast` (cheap and quick),
//!   `balanced`, or `smart` (most capable, slowest, priciest). Each tier maps
//!   to a model and an [`Effort`] in [`DecisionSettings`]. The decision is
//!   saved on the reply as a [`RouteDecision`] so the UI can show why a model
//!   was picked.
//! * **The `decide` tool.** An agent can hand a judgment call to the decision
//!   model (`depth: "quick"`) or get a careful second opinion from the smart
//!   tier (`depth: "careful"`), and gets back a choice, a confidence and a
//!   reason.
//!
//! Decisions come from one of two backends ([`DecisionBackend`]): a chat model
//! asked for JSON through structured output (Claude Haiku by default), or a
//! dedicated decision model such as Jev through a Decisions API (see
//! [`crate::decisions_api`]), which answers with probabilities instead of
//! text. If the Decisions API fails, the chat model is asked instead. The allowed-models list always wins: a tier
//! whose model is not allowed runs on the nearest allowed one, and the
//! decision says so.

use std::sync::Arc;

use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::decisions_api;
use crate::harness::Harness;
use crate::provider::{anthropic, ChatRequest, Effort, StreamEvent};
use crate::settings::{ProviderSettings, Settings};
use crate::thread::{excerpt, Message, Part, Thread, Usage};
use crate::{Error, Result};

/// How capable (and costly) a model a piece of work needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    Fast,
    Balanced,
    Smart,
}

impl Tier {
    pub const ALL: [Tier; 3] = [Tier::Fast, Tier::Balanced, Tier::Smart];

    pub fn as_str(self) -> &'static str {
        match self {
            Tier::Fast => "fast",
            Tier::Balanced => "balanced",
            Tier::Smart => "smart",
        }
    }

    fn parse(s: &str) -> Option<Tier> {
        Tier::ALL.into_iter().find(|t| t.as_str() == s.trim())
    }

    /// The other tiers, nearest first, for when this tier's model can't run.
    fn neighbours(self) -> [Tier; 2] {
        match self {
            Tier::Fast => [Tier::Balanced, Tier::Smart],
            Tier::Balanced => [Tier::Fast, Tier::Smart],
            Tier::Smart => [Tier::Balanced, Tier::Fast],
        }
    }
}

/// The model and effort a tier runs on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TierTarget {
    pub model: String,
    pub effort: Effort,
}

impl TierTarget {
    fn new(model: &str, effort: Effort) -> Self {
        Self {
            model: model.into(),
            effort,
        }
    }
}

/// Where decisions come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionBackend {
    /// A chat model (`DecisionSettings::model`) asked for JSON.
    #[default]
    Model,
    /// A dedicated decision model (`DecisionSettings::decisions_model`)
    /// through a Decisions API, such as Jev on OpenRouter.
    DecisionsApi,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionSettings {
    #[serde(default)]
    pub backend: DecisionBackend,
    /// Decision model on the Decisions API, e.g. `typesafe/jev-1.14`.
    #[serde(default = "default_decisions_model")]
    pub decisions_model: String,
    /// Key and endpoint for the Decisions API. The key falls back to
    /// `OPENROUTER_API_KEY`; the endpoint to OpenRouter.
    #[serde(default)]
    pub decisions_api: ProviderSettings,
    /// The chat model that makes decisions (and the fallback when the
    /// Decisions API fails). Should be fast and cheap.
    #[serde(default = "default_decision_model")]
    pub model: String,
    #[serde(default = "default_decision_effort")]
    pub effort: Effort,
    #[serde(default = "default_fast")]
    pub fast: TierTarget,
    #[serde(default = "default_balanced")]
    pub balanced: TierTarget,
    #[serde(default = "default_smart")]
    pub smart: TierTarget,
    /// New threads start in Auto (routed) mode.
    #[serde(default = "yes")]
    pub auto_route_new_threads: bool,
    /// Offer agents the `decide` tool.
    #[serde(default = "yes")]
    pub decide_tool: bool,
}

fn yes() -> bool {
    true
}
fn default_decisions_model() -> String {
    decisions_api::DEFAULT_MODEL.into()
}
fn default_decision_model() -> String {
    anthropic::TEST_MODEL.into()
}
fn default_decision_effort() -> Effort {
    Effort::Low
}
fn default_fast() -> TierTarget {
    TierTarget::new("claude-haiku-5-5", Effort::Low)
}
fn default_balanced() -> TierTarget {
    TierTarget::new("claude-sonnet-5-5", Effort::Medium)
}
fn default_smart() -> TierTarget {
    TierTarget::new("claude-opus-5-5", Effort::High)
}

impl Default for DecisionSettings {
    fn default() -> Self {
        Self {
            backend: DecisionBackend::Model,
            decisions_model: default_decisions_model(),
            decisions_api: ProviderSettings::default(),
            model: default_decision_model(),
            effort: default_decision_effort(),
            fast: default_fast(),
            balanced: default_balanced(),
            smart: default_smart(),
            auto_route_new_threads: true,
            decide_tool: true,
        }
    }
}

impl DecisionSettings {
    pub fn tier(&self, tier: Tier) -> &TierTarget {
        match tier {
            Tier::Fast => &self.fast,
            Tier::Balanced => &self.balanced,
            Tier::Smart => &self.smart,
        }
    }

    /// Where `tier` actually runs given the allowed models: its own target if
    /// allowed, else the nearest tier whose model is, else the first allowed
    /// model at the tier's effort. The second value is the model the tier
    /// wanted, when it had to move.
    pub fn resolve(&self, tier: Tier, settings: &Settings) -> (TierTarget, Option<String>) {
        let want = self.tier(tier);
        if settings.is_model_allowed(&want.model) {
            return (want.clone(), None);
        }
        let model = tier
            .neighbours()
            .into_iter()
            .map(|t| &self.tier(t).model)
            .find(|m| settings.is_model_allowed(m))
            .cloned()
            .or_else(|| settings.allowed_models.first().cloned())
            .unwrap_or_else(|| want.model.clone());
        (
            TierTarget {
                model,
                effort: want.effort,
            },
            Some(want.model.clone()),
        )
    }
}

/// Why a reply ran on the model it ran on. Saved on routed replies.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RouteDecision {
    pub tier: Tier,
    /// The model the reply ran on.
    pub model: String,
    pub effort: Effort,
    pub reason: String,
    /// The tier's own model, when it isn't allowed and another ran instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wanted_model: Option<String>,
    /// The decision model, or `None` when it failed and the harness fell
    /// back to the balanced tier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
    /// How sure the decision model was, 0 to 1, when it says (decision
    /// models do; chat models don't).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    /// Tokens the decision itself used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
}

/// Name of the agent tool.
pub const DECIDE: &str = "decide";

/// Longest context the router sees, in characters.
const ROUTER_CONTEXT: usize = 6_000;
/// Earlier messages shown to the router besides the latest one.
const ROUTER_HISTORY: usize = 6;
/// Output cap for decision calls: room for brief thinking plus a small JSON.
const DECISION_MAX_TOKENS: u32 = 4_096;

/// The tiers as options for a decision model.
fn tier_options(d: &DecisionSettings) -> Vec<(String, String)> {
    vec![
        (
            "fast".into(),
            format!(
                "{}: greetings, small talk, short factual answers, simple rewrites or \
                 formatting, quick lookups, status updates, simple or routine tool use",
                d.fast.model
            ),
        ),
        (
            "balanced".into(),
            format!(
                "{}: most everyday work: explanations, moderate coding, summaries, planning, \
                 multi-step tool use",
                d.balanced.model
            ),
        ),
        (
            "smart".into(),
            format!(
                "{}: hard reasoning, tricky debugging, architecture and design, math, long \
                 careful writing, high-stakes or ambiguous decisions, or a retry after a \
                 failed attempt",
                d.smart.model
            ),
        ),
    ]
}

const ROUTER_INSTRUCTIONS: &str = "This is a chat between a user and an AI agent; the agent's \
    next reply answers the latest message. Which model tier will handle that reply well at the \
    lowest cost and latency? Pick the cheapest tier likely to do the job well.";

fn http() -> &'static reqwest::Client {
    static HTTP: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    HTTP.get_or_init(reqwest::Client::new)
}

fn percent(p: f64) -> String {
    format!("{:.0}%", (p * 100.0).clamp(0.0, 100.0))
}

fn router_system(d: &DecisionSettings) -> String {
    format!(
        "You route each turn of a chat between a user and an AI agent to the model tier that \
         will handle it well at the lowest cost and latency. You see the recent conversation; \
         the agent's next reply answers its last message.\n\n\
         Tiers:\n\
         - fast ({fast}): greetings, small talk, short factual answers, simple rewrites or \
           formatting, quick lookups, status updates, simple or routine tool use.\n\
         - balanced ({balanced}): most everyday work: explanations, moderate coding, summaries, \
           planning, multi-step tool use.\n\
         - smart ({smart}): hard reasoning, tricky debugging, architecture and design, math, \
           long careful writing, high-stakes or ambiguous decisions, or when an earlier \
           attempt went wrong.\n\n\
         Pick the cheapest tier that is likely to do the job well. Give a reason of at most \
         15 words.",
        fast = d.fast.model,
        balanced = d.balanced.model,
        smart = d.smart.model,
    )
}

fn router_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "tier": {"type": "string", "enum": ["fast", "balanced", "smart"]},
            "reason": {"type": "string"},
        },
        "required": ["tier", "reason"],
        "additionalProperties": false,
    })
}

/// The conversation as the router sees it: a few earlier messages in short,
/// then the latest in full (both capped).
fn router_context(thread: &Thread) -> String {
    let history: Vec<&Message> = thread.history().collect();
    let Some((last, earlier)) = history.split_last() else {
        return String::new();
    };
    let mut out = String::new();
    let skip = earlier.len().saturating_sub(ROUTER_HISTORY);
    if !earlier.is_empty() {
        out.push_str("Earlier:\n");
        for m in &earlier[skip..] {
            out.push_str(&excerpt(&crate::tools::transcript_line(m), 400));
            out.push('\n');
        }
        out.push('\n');
    }
    out.push_str("Latest (the next reply answers this):\n");
    let latest = crate::tools::transcript_line(last);
    out.push_str(&latest.chars().take(ROUTER_CONTEXT).collect::<String>());
    out
}

fn decide_system() -> &'static str {
    "You make a single judgment call for an AI agent that is in the middle of its work. \
     Answer the question directly. When options are given, choose exactly one of them. Say \
     how confident you are and give a reason of one or two sentences. If the question \
     can't be answered from what you are given, choose the safest option and say so."
}

fn decide_schema(options: &[String]) -> Value {
    let choice = if options.is_empty() {
        json!({"type": "string"})
    } else {
        json!({"type": "string", "enum": options})
    };
    json!({
        "type": "object",
        "properties": {
            "choice": choice,
            "confidence": {"type": "string", "enum": ["low", "medium", "high"]},
            "reason": {"type": "string"},
        },
        "required": ["choice", "confidence", "reason"],
        "additionalProperties": false,
    })
}

/// Read a JSON object out of a reply's text. Structured output makes the
/// whole text JSON; this also copes with stray prose around it.
pub fn parse_json_reply(text: &str) -> Option<Value> {
    let text = text.trim();
    if let Ok(v @ Value::Object(_)) = serde_json::from_str(text) {
        return Some(v);
    }
    let (start, end) = (text.find('{')?, text.rfind('}')?);
    match serde_json::from_str(text.get(start..=end)?) {
        Ok(v @ Value::Object(_)) => Some(v),
        _ => None,
    }
}

/// A tier the decision model picked.
struct Picked {
    tier: Tier,
    reason: String,
    model: String,
    confidence: Option<f64>,
    usage: Usage,
}

/// A finished JSON answer from a model.
pub(crate) struct JsonAnswer {
    pub value: Value,
    pub model: String,
    pub usage: Usage,
}

impl Harness {
    /// One non-streamed-to-the-UI call that must return a JSON object.
    pub(crate) async fn ask_json(
        &self,
        model: &str,
        effort: Effort,
        system: String,
        user: String,
        schema: Value,
    ) -> Result<JsonAnswer> {
        let settings = self.settings().await;
        if !settings.is_model_allowed(model) {
            return Err(Error::ModelNotAllowed(model.into()));
        }
        let provider_id = self.provider_for_model(model)?;
        let provider = self.registry().get(&provider_id)?;
        let request = ChatRequest {
            model: model.into(),
            system: Some(system),
            messages: vec![Message::user(user)],
            tools: Vec::new(),
            effort: Some(effort),
            output_schema: Some(schema),
            max_tokens: Some(DECISION_MAX_TOKENS),
        };
        let mut stream = provider
            .stream(&settings.provider(&provider_id), request)
            .await?;
        while let Some(event) = stream.next().await {
            if let StreamEvent::Completed { completion } = event? {
                if let Some(e) = completion.error {
                    return Err(Error::Stream(e));
                }
                let text: String = completion
                    .parts
                    .iter()
                    .filter_map(|p| match p {
                        Part::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                let value = parse_json_reply(&text).ok_or_else(|| {
                    Error::Stream(format!(
                        "the decision model did not answer in JSON: {}",
                        excerpt(&text, 200)
                    ))
                })?;
                return Ok(JsonAnswer {
                    value,
                    model: completion.model,
                    usage: completion.usage,
                });
            }
        }
        Err(Error::Stream(
            "stream ended without a completed reply".into(),
        ))
    }

    /// Ask the decision model which tier the thread's next reply needs. Never
    /// fails: if the Decisions API fails the chat model is asked, and if that
    /// fails too, the balanced tier runs.
    pub(crate) async fn route(&self, thread: &Thread) -> RouteDecision {
        let settings = self.settings().await;
        let d = &settings.decision;
        let context = router_context(thread);

        let mut note = String::new();
        let mut picked: Option<Picked> = None;
        if d.backend == DecisionBackend::DecisionsApi {
            match decisions_api::choose(
                http(),
                &d.decisions_api,
                &d.decisions_model,
                &context,
                ROUTER_INSTRUCTIONS,
                &tier_options(d),
            )
            .await
            {
                Ok(a) => {
                    let p = a.probabilities.get(&a.choice).copied();
                    picked = Some(Picked {
                        tier: Tier::parse(&a.choice).unwrap_or(Tier::Balanced),
                        reason: match p {
                            Some(p) => format!("Picked with {} probability.", percent(p)),
                            None => "Picked by the decision model.".into(),
                        },
                        model: if a.model.is_empty() {
                            d.decisions_model.clone()
                        } else {
                            a.model
                        },
                        confidence: a.confidence,
                        usage: a.usage,
                    });
                }
                Err(e) => {
                    note = format!("{} failed ({e}); {} decided. ", d.decisions_model, d.model)
                }
            }
        }
        if picked.is_none() {
            match self.route_with_model(d, context).await {
                Ok(p) => picked = Some(p),
                Err(e) => note.push_str(&format!(
                    "The decision model failed ({e}), so the balanced tier ran."
                )),
            }
        }
        let (tier, reason, decided_by, confidence, usage) = match picked {
            Some(p) => (
                p.tier,
                format!("{note}{}", p.reason),
                Some(p.model),
                p.confidence,
                Some(p.usage),
            ),
            None => (Tier::Balanced, note.trim().to_string(), None, None, None),
        };
        let (target, wanted_model) = d.resolve(tier, &settings);
        RouteDecision {
            tier,
            model: target.model,
            effort: target.effort,
            reason,
            wanted_model,
            decided_by,
            confidence,
            usage,
        }
    }

    /// Route with the chat model: ask it for `{tier, reason}` as JSON.
    async fn route_with_model(&self, d: &DecisionSettings, context: String) -> Result<Picked> {
        let a = self
            .ask_json(
                &d.model,
                d.effort,
                router_system(d),
                context,
                router_schema(),
            )
            .await?;
        let tier = a.value["tier"]
            .as_str()
            .and_then(Tier::parse)
            .ok_or_else(|| Error::Stream(format!("no valid tier in {}", a.value)))?;
        Ok(Picked {
            tier,
            reason: a.value["reason"].as_str().unwrap_or("").trim().to_string(),
            model: a.model,
            confidence: None,
            usage: a.usage,
        })
    }

    /// The `decide` tool.
    pub(crate) async fn tool_decide(self: &Arc<Self>, input: &Value) -> Result<String, String> {
        let question = input["question"]
            .as_str()
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .ok_or("question is empty")?;
        let options: Vec<String> = input["options"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|o| o.as_str())
                    .map(|o| o.trim().to_string())
                    .filter(|o| !o.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        if !self.settings().await.decision.decide_tool {
            return Err("the decide tool is turned off in Settings".into());
        }
        let careful = input["depth"].as_str() == Some("careful");
        let context = input["context"].as_str().unwrap_or("").trim();

        let settings = self.settings().await;
        let d = &settings.decision;
        let (model, effort, wanted) = if careful {
            let (t, wanted) = d.resolve(Tier::Smart, &settings);
            (t.model, t.effort, wanted)
        } else {
            (d.model.clone(), d.effort, None)
        };

        // A quick choice between options suits a dedicated decision model.
        let mut note = None;
        if !careful && !options.is_empty() && d.backend == DecisionBackend::DecisionsApi {
            let mut state = question.to_string();
            if !context.is_empty() {
                state.push_str(&format!("\n\nContext:\n{context}"));
            }
            let opts: Vec<(String, String)> =
                options.iter().map(|o| (o.clone(), o.clone())).collect();
            match decisions_api::choose(
                http(),
                &d.decisions_api,
                &d.decisions_model,
                &state,
                question,
                &opts,
            )
            .await
            {
                Ok(a) => return Ok(json!({
                    "choice": a.choice,
                    "confidence": a.confidence,
                    "probabilities": a.probabilities,
                    "model": if a.model.is_empty() { d.decisions_model.clone() } else { a.model },
                    "depth": "quick",
                })
                .to_string()),
                Err(e) => {
                    note = Some(format!(
                        "{} failed ({e}), so {model} answered instead.",
                        d.decisions_model
                    ))
                }
            }
        }

        let mut user = format!("Question: {question}\n");
        if !options.is_empty() {
            user.push_str("\nOptions:\n");
            for o in &options {
                user.push_str(&format!("- {o}\n"));
            }
        }
        if !context.is_empty() {
            user.push_str(&format!("\nContext:\n{context}\n"));
        }
        let a = self
            .ask_json(
                &model,
                effort,
                decide_system().into(),
                user,
                decide_schema(&options),
            )
            .await
            .map_err(|e| format!("the decision model could not answer: {e}"))?;
        let mut out = json!({
            "choice": a.value["choice"],
            "confidence": a.value["confidence"],
            "reason": a.value["reason"],
            "model": a.model,
            "depth": if careful { "careful" } else { "quick" },
        });
        if let Some(w) = wanted {
            out["note"] = json!(format!("{w} is not allowed, so {model} answered instead."));
        }
        if let Some(n) = note {
            out["note"] = json!(n);
        }
        Ok(out.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_respects_allowlist() {
        let mut s = Settings::default(); // Haiku only
        let d = DecisionSettings::default();
        let (t, wanted) = d.resolve(Tier::Smart, &s);
        assert_eq!(t.model, "claude-haiku-5-5");
        assert_eq!(t.effort, Effort::High);
        assert_eq!(wanted.as_deref(), Some("claude-opus-5-5"));

        let (t, wanted) = d.resolve(Tier::Fast, &s);
        assert_eq!(t.model, "claude-haiku-5-5");
        assert!(wanted.is_none());

        // Smart falls back to balanced before fast.
        s.allowed_models = vec!["claude-haiku-5-5".into(), "claude-sonnet-5-5".into()];
        assert_eq!(d.resolve(Tier::Smart, &s).0.model, "claude-sonnet-5-5");

        s.allowed_models.clear();
        assert_eq!(d.resolve(Tier::Smart, &s).0.model, "claude-opus-5-5");
    }

    #[test]
    fn parses_json_replies() {
        assert_eq!(
            parse_json_reply(r#"{"tier":"fast","reason":"hi"}"#).unwrap()["tier"],
            "fast"
        );
        assert_eq!(
            parse_json_reply("Sure:\n```json\n{\"tier\": \"smart\"}\n```").unwrap()["tier"],
            "smart"
        );
        assert!(parse_json_reply("no json here").is_none());
        assert!(parse_json_reply("[1,2]").is_none());
    }

    #[test]
    fn router_context_caps_history() {
        let mut t = Thread::new("anthropic", "m");
        for i in 0..10 {
            t.messages.push(Message::user(format!("message {i}")));
        }
        let c = router_context(&t);
        assert!(!c.contains("message 2\n"));
        assert!(c.contains("message 3"));
        assert!(c.ends_with("[user] message 9"));
    }

    #[test]
    fn settings_defaults_and_old_files() {
        let d: DecisionSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(d, DecisionSettings::default());
        assert_eq!(serde_json::to_value(Effort::XHigh).unwrap(), json!("xhigh"));
    }
}
