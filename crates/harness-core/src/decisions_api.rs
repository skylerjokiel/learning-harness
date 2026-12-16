//! A client for dedicated decision models through a Decisions API
//! (`POST {base}/decisions`), such as TypeSafe's Jev on OpenRouter.
//!
//! Decision models don't write text. They take a `state` (the facts) and
//! typed `questions`, and answer each with a typed result and probabilities.
//! The harness only needs one kind: a **choice** between named options, which
//! comes back as the chosen key, a probability per option, and a confidence.
//!
//! ```json
//! {"model": "typesafe/jev-1.14",
//!  "state": "...",
//!  "questions": {"tier": {"type": "choice", "instructions": "...",
//!                         "criteria": {"fast": "...", "smart": "..."}}}}
//! -> {"model": "...", "answers": {"tier": {"type": "choice", "choice": "fast",
//!      "probabilities": {"fast": 0.9, "smart": 0.1}, "confidence": 0.8}},
//!     "usage": {"input_tokens": 120, "output_tokens": 1}}
//! ```

use std::collections::BTreeMap;

use serde_json::{json, Map, Value};

use crate::settings::ProviderSettings;
use crate::thread::Usage;
use crate::{Error, Result};

pub const DEFAULT_BASE_URL: &str = "https://openrouter.ai/api/v1";
pub const API_KEY_ENV: &str = "OPENROUTER_API_KEY";
/// Jev, pinned. `~typesafe/jev-latest` follows new versions.
pub const DEFAULT_MODEL: &str = "typesafe/jev-1.14";

/// The answer to a choice question.
#[derive(Debug, Clone, PartialEq)]
pub struct ChoiceAnswer {
    pub choice: String,
    /// Probability of each option, when the model reports them.
    pub probabilities: BTreeMap<String, f64>,
    /// 0 to 1, when the model reports it.
    pub confidence: Option<f64>,
    /// The model that answered (may carry a version suffix).
    pub model: String,
    pub usage: Usage,
}

pub fn api_key(settings: &ProviderSettings) -> Option<String> {
    settings
        .api_key
        .clone()
        .filter(|k| !k.trim().is_empty())
        .or_else(|| {
            std::env::var(API_KEY_ENV)
                .ok()
                .filter(|k| !k.trim().is_empty())
        })
}

fn base_url(settings: &ProviderSettings) -> String {
    settings
        .base_url
        .clone()
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_BASE_URL.to_string())
        .trim_end_matches('/')
        .to_string()
}

/// The request body for one choice question named `name`.
pub fn choice_body(
    model: &str,
    state: &str,
    name: &str,
    instructions: &str,
    options: &[(String, String)],
) -> Value {
    let criteria: Map<String, Value> = options.iter().map(|(k, d)| (k.clone(), json!(d))).collect();
    json!({
        "model": model,
        "state": state,
        "questions": {
            name: {
                "type": "choice",
                "instructions": instructions,
                "criteria": criteria,
            }
        }
    })
}

/// Read the answer to choice question `name` out of a response body.
pub fn parse_choice(
    body: &Value,
    name: &str,
    options: &[(String, String)],
) -> Result<ChoiceAnswer> {
    let answer = &body["answers"][name];
    if answer["type"] == "refusal" {
        return Err(Error::Stream(
            "the decision model declined the question".into(),
        ));
    }
    let choice = answer["choice"]
        .as_str()
        .filter(|c| options.iter().any(|(k, _)| k == c))
        .ok_or_else(|| Error::Stream(format!("no valid choice in the answer: {answer}")))?
        .to_string();
    let probabilities = answer["probabilities"]
        .as_object()
        .map(|p| {
            p.iter()
                .filter_map(|(k, v)| v.as_f64().map(|v| (k.clone(), v)))
                .collect()
        })
        .unwrap_or_default();
    let usage = Usage {
        input_tokens: body["usage"]["input_tokens"].as_u64().unwrap_or(0),
        output_tokens: body["usage"]["output_tokens"].as_u64().unwrap_or(0),
    };
    Ok(ChoiceAnswer {
        choice,
        probabilities,
        confidence: answer["confidence"].as_f64(),
        model: body["model"].as_str().unwrap_or_default().to_string(),
        usage,
    })
}

/// Ask a decision model to pick one of `options` (key, description) given
/// `state`.
pub async fn choose(
    http: &reqwest::Client,
    settings: &ProviderSettings,
    model: &str,
    state: &str,
    instructions: &str,
    options: &[(String, String)],
) -> Result<ChoiceAnswer> {
    let key = api_key(settings).ok_or_else(|| Error::NotConfigured {
        provider: "decisions".into(),
        reason: format!(
            "no API key for the decision model: add one in Settings or set {API_KEY_ENV}"
        ),
    })?;
    const NAME: &str = "decision";
    let body = choice_body(model, state, NAME, instructions, options);
    let resp = http
        .post(format!("{}/decisions", base_url(settings)))
        .bearer_auth(key)
        .json(&body)
        .send()
        .await?;
    let status = resp.status();
    let text = resp.text().await?;
    if !status.is_success() {
        let message = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
            .unwrap_or(text);
        return Err(Error::Api {
            status: status.as_u16(),
            message,
        });
    }
    let body: Value = serde_json::from_str(&text)?;
    parse_choice(&body, NAME, options)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts() -> Vec<(String, String)> {
        vec![
            ("fast".into(), "quick".into()),
            ("smart".into(), "hard".into()),
        ]
    }

    #[test]
    fn body_shape() {
        let b = choice_body("typesafe/jev-1.14", "the state", "tier", "Pick", &opts());
        assert_eq!(b["model"], "typesafe/jev-1.14");
        assert_eq!(b["state"], "the state");
        assert_eq!(b["questions"]["tier"]["type"], "choice");
        assert_eq!(b["questions"]["tier"]["criteria"]["smart"], "hard");
    }

    #[test]
    fn parses_answers() {
        let body = json!({
            "model": "typesafe/jev-1.14-20261014",
            "answers": {"tier": {"type": "choice", "choice": "smart",
                "probabilities": {"fast": 0.1, "smart": 0.9}, "confidence": 0.8}},
            "usage": {"input_tokens": 120, "output_tokens": 1}
        });
        let a = parse_choice(&body, "tier", &opts()).unwrap();
        assert_eq!(a.choice, "smart");
        assert_eq!(a.probabilities["smart"], 0.9);
        assert_eq!(a.confidence, Some(0.8));
        assert_eq!(a.usage.input_tokens, 120);

        let refused = json!({"model": "m", "answers": {"tier": {"type": "refusal"}}, "usage": {}});
        assert!(parse_choice(&refused, "tier", &opts()).is_err());
        let unknown = json!({"model": "m", "answers": {"tier": {"type": "choice", "choice": "other"}}, "usage": {}});
        assert!(parse_choice(&unknown, "tier", &opts()).is_err());
    }
}
