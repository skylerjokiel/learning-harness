//! Goals: a completion condition a primary thread keeps working toward.
//!
//! The user sets a goal with `/goal <condition>`. That runs the built-in
//! `goal` skill (which tells the model to plan with sub-threads, record the
//! plan with `update_goal_plan`, then hand each step to a sub-thread) and
//! stores a [`Goal`] on the thread. From then on, each time a turn in the
//! thread ends, the harness asks an evaluator model whether the condition
//! holds, judging only what the conversation shows:
//!
//! * **met**: the goal is done and the loop stops.
//! * **impossible**: the condition can't be satisfied; the loop stops.
//! * **not met**: the harness adds a goal-check message with the evaluator's
//!   reason and starts another turn.
//!
//! This is the shape Claude Code's `/goal` and Codex's goals share: a
//! durable, thread-scoped objective; continuation decided after each turn
//! rather than by the working model alone; evidence-based completion; a turn
//! budget; a guard against spinning (turns that use no tools); and pause,
//! resume and clear commands. Evaluation waits while any of the thread's
//! sub-threads is still working, because their results arrive as new turns.
//!
//! Commands: `/goal` (status), `/goal pause`, `/goal resume`, `/goal clear`.
//! The thread's chain of automatic turns gets a larger wake-up allowance
//! while a goal runs ([`GoalSettings::max_wakeups_per_turn`]), since a plan
//! of several sub-threads needs more than the default.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::harness::{ChatEvent, Emit, Harness};
use crate::provider::{ChatRequest, StreamEvent};
use crate::thread::{excerpt, Message, Part, Role, Thread};
use crate::{Error, Result};

/// The skill `/goal` runs.
pub const SKILL: &str = "goal";

/// Longest condition accepted, in characters.
pub const MAX_CONDITION: usize = 4000;

/// Goal turns in a row that may pass without a tool call before the goal
/// pauses as stuck.
pub const MAX_IDLE_TURNS: u32 = 2;

/// Most characters of conversation the evaluator reads (the latest ones).
const TRANSCRIPT_MAX: usize = 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalStatus {
    Active,
    Paused,
    Met,
    Impossible,
    /// Ran out of turns before the condition held.
    BudgetLimited,
}

impl GoalStatus {
    pub fn is_active(self) -> bool {
        self == GoalStatus::Active
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Pending,
    InProgress,
    Done,
    Blocked,
}

/// One step of the goal's plan, as the model last recorded it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanStep {
    pub title: String,
    pub status: StepStatus,
    /// How the step is checked, or what came of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The sub-thread working on the step, if one is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Met,
    NotMet,
    Impossible,
}

/// One evaluation of the condition, after a turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoalCheck {
    /// 1 for the check after the first turn, and so on.
    pub turn: u32,
    pub verdict: Verdict,
    pub reason: String,
    pub at: DateTime<Utc>,
    /// The model that judged.
    #[serde(default)]
    pub model: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Goal {
    pub id: String,
    pub condition: String,
    pub status: GoalStatus,
    /// Why the goal is paused or stopped, when the harness did it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_reason: Option<String>,
    #[serde(default)]
    pub plan: Vec<PlanStep>,
    pub started_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<DateTime<Utc>>,
    /// Turns evaluated so far.
    pub turns: u32,
    pub max_turns: u32,
    /// Goal turns in a row without a tool call.
    #[serde(default)]
    pub idle_turns: u32,
    /// Index in the thread's messages where the goal began (the `/goal`
    /// message), and where the last check stopped reading.
    pub from_message: usize,
    pub checked_upto: usize,
    #[serde(default)]
    pub checks: Vec<GoalCheck>,
}

impl Goal {
    pub fn new(condition: &str, from_message: usize, max_turns: u32) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            condition: condition.to_string(),
            status: GoalStatus::Active,
            status_reason: None,
            plan: Vec::new(),
            started_at: Utc::now(),
            ended_at: None,
            turns: 0,
            max_turns: max_turns.max(1),
            idle_turns: 0,
            from_message,
            checked_upto: from_message,
            checks: Vec::new(),
        }
    }

    pub fn last_check(&self) -> Option<&GoalCheck> {
        self.checks.last()
    }

    fn end(&mut self, status: GoalStatus, reason: Option<String>) {
        self.status = status;
        self.status_reason = reason;
        if status != GoalStatus::Paused {
            self.ended_at = Some(Utc::now());
        }
    }

    /// The plan as a short text list, for messages to the model.
    pub fn plan_text(&self) -> String {
        if self.plan.is_empty() {
            return "(no plan recorded yet)".into();
        }
        self.plan
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let mark = match s.status {
                    StepStatus::Pending => "[ ]",
                    StepStatus::InProgress => "[~]",
                    StepStatus::Done => "[x]",
                    StepStatus::Blocked => "[!]",
                };
                match &s.note {
                    Some(n) => format!("{}. {mark} {} ({n})", i + 1, s.title),
                    None => format!("{}. {mark} {}", i + 1, s.title),
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Set on the user-role message the harness adds to keep a goal going.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoalNote {
    pub goal_id: String,
    pub kind: GoalNoteKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalNoteKind {
    /// The condition isn't met yet: keep going.
    Continue,
    /// The turn budget ran out: summarise and stop.
    Budget,
    /// The user resumed a paused goal.
    Resume,
}

/// What `/goal ...` asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Status,
    Pause,
    Resume,
    Clear,
    Set(String),
}

/// Read the text after `/goal`.
pub fn parse_command(rest: &str) -> Command {
    let rest = rest.trim();
    match rest.to_ascii_lowercase().as_str() {
        "" | "status" => Command::Status,
        "pause" => Command::Pause,
        "resume" | "continue" => Command::Resume,
        "clear" | "stop" | "off" | "reset" | "none" | "cancel" => Command::Clear,
        _ => Command::Set(rest.to_string()),
    }
}

/// The evaluator's instructions.
const EVALUATOR_SYSTEM: &str = "You judge whether an AI agent has reached a goal. You read the \
goal's condition and the agent's conversation, and answer with one JSON object and nothing \
else: {\"verdict\": \"met\" | \"not_met\" | \"impossible\", \"reason\": \"...\"}.\n\n\
- met: the conversation shows evidence that every part of the condition holds (tool results, \
sub-thread reports, files written, checks that passed). The agent saying it is done is not \
evidence by itself.\n\
- not_met: the condition does not hold yet, or the evidence is missing. The reason is read by \
the agent as guidance, so name the most important thing still missing, in one or two \
sentences.\n\
- impossible: the condition can never be satisfied as written (it contradicts itself, needs \
something that does not exist, or needs the user and the agent cannot proceed without them). \
Say why.\n\n\
If the condition sets a limit (a number of turns, a time), judge it from what the \
conversation says. Keep the reason under 60 words.";

/// The text the evaluator is given: condition, plan, and the conversation
/// since the goal began, as plain text.
pub fn evaluator_prompt(goal: &Goal, thread: &Thread) -> String {
    let mut lines = Vec::new();
    for m in thread.messages.iter().skip(goal.from_message) {
        if let Some(line) = transcript_entry(m) {
            lines.push(line);
        }
    }
    let mut transcript = lines.join("\n\n");
    if transcript.len() > TRANSCRIPT_MAX {
        let mut cut = transcript.len() - TRANSCRIPT_MAX;
        while !transcript.is_char_boundary(cut) {
            cut += 1;
        }
        transcript = format!("[earlier conversation left out]\n{}", &transcript[cut..]);
    }
    format!(
        "<condition>\n{}\n</condition>\n\n<plan>\n{}\n</plan>\n\n\
         Turns so far: {} of at most {}.\n\n<conversation>\n{}\n</conversation>\n\n\
         Is the condition met? Answer with the JSON object only.",
        goal.condition,
        goal.plan_text(),
        goal.turns + 1,
        goal.max_turns,
        transcript
    )
}

fn transcript_entry(m: &Message) -> Option<String> {
    if m.error.is_some() {
        return None;
    }
    let mut out = Vec::new();
    for p in &m.parts {
        match p {
            Part::Text { text } if !text.trim().is_empty() => out.push(text.trim().to_string()),
            Part::ToolCall { name, input, .. } => out.push(format!(
                "[called {name} {}]",
                excerpt(&input.to_string(), 600)
            )),
            Part::ToolResult {
                name,
                content,
                is_error,
                ..
            } => out.push(format!(
                "[{name} {}: {}]",
                if *is_error { "failed" } else { "returned" },
                clip(content, 1500)
            )),
            _ => {}
        }
    }
    if out.is_empty() {
        return None;
    }
    let who = match (m.role, &m.from_thread, &m.goal_note) {
        (Role::Assistant, _, _) => "AGENT".to_string(),
        (_, Some(f), _) => format!("FROM THREAD \"{}\"", f.title),
        (_, _, Some(_)) => "GOAL CHECK".to_string(),
        _ if m.parts.iter().all(|p| matches!(p, Part::ToolResult { .. })) => "TOOLS".to_string(),
        _ => "USER".to_string(),
    };
    Some(format!("{who}: {}", out.join("\n")))
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        format!("{}…", text.chars().take(max).collect::<String>())
    }
}

/// Read the evaluator's answer. Anything unreadable counts as not met.
pub fn parse_verdict(text: &str) -> (Verdict, String) {
    let parsed = text
        .find('{')
        .zip(text.rfind('}'))
        .filter(|(s, e)| s < e)
        .and_then(|(s, e)| serde_json::from_str::<serde_json::Value>(&text[s..=e]).ok());
    let Some(v) = parsed else {
        return (
            Verdict::NotMet,
            format!(
                "The evaluator's answer could not be read: {}",
                excerpt(text, 200)
            ),
        );
    };
    let verdict = match v["verdict"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .replace([' ', '-'], "_")
        .as_str()
    {
        "met" => Verdict::Met,
        "impossible" => Verdict::Impossible,
        _ => Verdict::NotMet,
    };
    let reason = v["reason"].as_str().unwrap_or_default().trim().to_string();
    (verdict, reason)
}

/// The message that starts the next goal turn.
fn continue_text(goal: &Goal, reason: &str) -> String {
    format!(
        "Goal check after turn {} of {}: not met yet. {reason}\n\n\
         Keep working toward the goal: {}\n\n\
         Current plan:\n{}\n\n\
         Pick the next step, update the plan with update_goal_plan as steps start and finish, \
         and show the evidence when a step or the goal is done.",
        goal.turns,
        goal.max_turns,
        goal.condition,
        goal.plan_text()
    )
}

fn budget_text(goal: &Goal, reason: &str) -> String {
    format!(
        "Goal check: the goal used its budget of {} turns without the condition holding. \
         Last check: {reason}\n\n\
         Don't start new work. Reply with a short summary: what is done (with evidence), what \
         is left, any blockers, and the next step you would take.",
        goal.max_turns
    )
}

fn resume_text(goal: &Goal) -> String {
    format!(
        "The user resumed the goal: {}\n\nCurrent plan:\n{}\n\nContinue from where the work \
         stopped.",
        goal.condition,
        goal.plan_text()
    )
}

/// What happened to a goal after a turn, for tests and the UI.
#[derive(Debug, Clone, PartialEq)]
pub enum AfterTurn {
    NoGoal,
    /// Sub-threads are still working, or another turn is running.
    Deferred,
    Checked(Verdict),
    Paused,
}

impl Harness {
    /// Handle `/goal ...` typed in a thread. `Ok(None)` means the command was
    /// handled without a model turn (status, pause, clear); `Ok(Some(c))`
    /// means `send_message` should go on and run the skill with condition
    /// `c`, which sets the goal.
    pub(crate) async fn goal_command(
        self: &Arc<Self>,
        thread_id: &str,
        rest: &str,
        emit: &Emit,
    ) -> Result<Option<String>> {
        match parse_command(rest) {
            Command::Set(condition) => {
                let thread = self.get_thread(thread_id)?;
                if !thread.is_primary() {
                    return Err(Error::Goal(
                        "goals run in a primary (top-level) thread, which can start sub-threads"
                            .into(),
                    ));
                }
                if condition.chars().count() > MAX_CONDITION {
                    return Err(Error::Goal(format!(
                        "the condition is longer than {MAX_CONDITION} characters"
                    )));
                }
                Ok(Some(condition))
            }
            Command::Status => {
                let thread = self.get_thread(thread_id)?;
                match thread.goal {
                    Some(_) => Ok(None), // the UI shows it
                    None => Err(Error::Goal(
                        "no goal is set. Type /goal followed by the condition to reach".into(),
                    )),
                }
            }
            Command::Pause => {
                self.goal_action(thread_id, GoalAction::Pause, emit.clone())
                    .await?;
                Ok(None)
            }
            Command::Resume => {
                self.goal_action(thread_id, GoalAction::Resume, emit.clone())
                    .await?;
                Ok(None)
            }
            Command::Clear => {
                self.goal_action(thread_id, GoalAction::Clear, emit.clone())
                    .await?;
                Ok(None)
            }
        }
    }

    /// Pause, resume or clear a thread's goal (the banner's buttons and the
    /// `/goal pause|resume|clear` commands).
    pub async fn goal_action(
        self: &Arc<Self>,
        thread_id: &str,
        action: GoalAction,
        emit: Emit,
    ) -> Result<Thread> {
        let thread = self.get_thread(thread_id)?;
        let Some(goal) = thread.goal.clone() else {
            return Err(Error::Goal("no goal is set in this thread".into()));
        };
        match action {
            GoalAction::Clear => {
                let t = self.modify(thread_id, |t| t.goal = None).await?;
                emit(ChatEvent::GoalUpdated {
                    thread_id: thread_id.to_string(),
                    goal: None,
                });
                Ok(t)
            }
            GoalAction::Pause => {
                if goal.status != GoalStatus::Active {
                    return Err(Error::Goal("the goal isn't active".into()));
                }
                let t = self
                    .set_goal(thread_id, &emit, |g| {
                        g.end(GoalStatus::Paused, Some("Paused by you.".into()))
                    })
                    .await?;
                Ok(t)
            }
            GoalAction::Resume => {
                if goal.status == GoalStatus::Active {
                    return Err(Error::Goal("the goal is already active".into()));
                }
                let max_turns = self.settings().await.goal.max_turns;
                let token = self.begin_turn(thread_id).await?;
                let saved = self
                    .modify(thread_id, |t| {
                        if let Some(g) = t.goal.as_mut() {
                            g.status = GoalStatus::Active;
                            g.status_reason = None;
                            g.ended_at = None;
                            g.idle_turns = 0;
                            // A goal that ran out of turns gets a fresh budget.
                            if g.turns >= g.max_turns {
                                g.max_turns = g.turns + max_turns.max(1);
                            }
                            let mut m = Message::user(resume_text(g));
                            m.goal_note = Some(GoalNote {
                                goal_id: g.id.clone(),
                                kind: GoalNoteKind::Resume,
                            });
                            t.messages.push(m);
                        }
                    })
                    .await;
                let t = match saved {
                    Ok(t) => t,
                    Err(e) => {
                        self.end_turn(thread_id);
                        return Err(e);
                    }
                };
                emit(ChatEvent::GoalUpdated {
                    thread_id: thread_id.to_string(),
                    goal: t.goal.clone(),
                });
                if let Some(m) = t.messages.last() {
                    emit(ChatEvent::MessageAdded {
                        thread_id: thread_id.to_string(),
                        message: m.clone(),
                    });
                }
                let chain = self.new_goal_chain().await;
                self.spawn_turn(thread_id.to_string(), chain, false, token, emit);
                Ok(t)
            }
        }
    }

    /// A new chain of automatic turns with the goal's wake-up allowance.
    pub(crate) async fn new_goal_chain(&self) -> String {
        let chain = Uuid::new_v4().to_string();
        let max = self.settings().await.goal.max_wakeups_per_turn;
        self.set_chain_limit(&chain, max);
        chain
    }

    async fn set_goal(
        &self,
        thread_id: &str,
        emit: &Emit,
        f: impl FnOnce(&mut Goal),
    ) -> Result<Thread> {
        let t = self
            .modify(thread_id, |t| {
                if let Some(g) = t.goal.as_mut() {
                    f(g);
                }
            })
            .await?;
        emit(ChatEvent::GoalUpdated {
            thread_id: thread_id.to_string(),
            goal: t.goal.clone(),
        });
        Ok(t)
    }

    /// Called when a turn in `thread_id` has ended (and its inbox has been
    /// handed over): check the goal, if there is one, and keep it going.
    pub(crate) async fn after_goal_turn(
        self: &Arc<Self>,
        thread_id: &str,
        last: &Message,
        emit: Emit,
    ) -> AfterTurn {
        let Ok(thread) = self.get_thread(thread_id) else {
            return AfterTurn::NoGoal;
        };
        let Some(goal) = thread.goal.clone().filter(|g| g.status.is_active()) else {
            return AfterTurn::NoGoal;
        };
        // A turn started meanwhile (a sub-thread's result arrived): that
        // turn's end will check.
        if self.is_running(thread_id) {
            return AfterTurn::Deferred;
        }
        // A failed or stopped turn pauses the goal; /goal resume goes on.
        if let Some(err) = &last.error {
            let reason = if err == "Stopped." {
                "Paused because you stopped the turn.".to_string()
            } else {
                format!("Paused because a turn failed: {}", excerpt(err, 200))
            };
            let _ = self
                .set_goal(thread_id, &emit, |g| {
                    g.end(GoalStatus::Paused, Some(reason))
                })
                .await;
            return AfterTurn::Paused;
        }
        // Sub-threads still working: their results will start new turns.
        if self.subthreads_running(thread_id) {
            return AfterTurn::Deferred;
        }

        let upto = thread.messages.len();
        let used_tools = thread
            .messages
            .iter()
            .skip(goal.checked_upto)
            .any(|m| m.role == Role::Assistant && m.tool_calls().next().is_some());

        let (verdict, reason, model) = match self.evaluate(&goal, &thread).await {
            Ok(v) => v,
            Err(e) => {
                let reason = format!("Paused because the goal check failed: {e}");
                let _ = self
                    .set_goal(thread_id, &emit, |g| {
                        g.end(GoalStatus::Paused, Some(reason))
                    })
                    .await;
                return AfterTurn::Paused;
            }
        };

        // Record the check. Decide what happens next from the updated goal.
        let check_reason = reason.clone();
        let saved = self
            .set_goal(thread_id, &emit, |g| {
                g.turns += 1;
                g.checked_upto = upto;
                g.idle_turns = if used_tools { 0 } else { g.idle_turns + 1 };
                g.checks.push(GoalCheck {
                    turn: g.turns,
                    verdict,
                    reason: check_reason.clone(),
                    at: Utc::now(),
                    model,
                });
                match verdict {
                    Verdict::Met => g.end(GoalStatus::Met, None),
                    Verdict::Impossible => g.end(GoalStatus::Impossible, Some(check_reason)),
                    Verdict::NotMet if g.idle_turns >= MAX_IDLE_TURNS => g.end(
                        GoalStatus::Paused,
                        Some(format!(
                            "Paused: {MAX_IDLE_TURNS} goal turns in a row made no tool calls, \
                             so the work looks stuck. Send a message or /goal resume to go on."
                        )),
                    ),
                    Verdict::NotMet if g.turns >= g.max_turns => {
                        g.end(GoalStatus::BudgetLimited, None)
                    }
                    Verdict::NotMet => {}
                }
            })
            .await;
        let Ok(thread) = saved else {
            return AfterTurn::Checked(verdict);
        };
        let Some(goal) = thread.goal.clone() else {
            return AfterTurn::Checked(verdict);
        };

        let next = match goal.status {
            GoalStatus::Active => Some((continue_text(&goal, &reason), GoalNoteKind::Continue)),
            GoalStatus::BudgetLimited => Some((budget_text(&goal, &reason), GoalNoteKind::Budget)),
            GoalStatus::Paused => return AfterTurn::Paused,
            _ => None,
        };
        if let Some((text, kind)) = next {
            self.start_goal_turn(thread_id, &goal, text, kind, emit)
                .await;
        }
        AfterTurn::Checked(verdict)
    }

    /// Add a goal-check message and start a turn on it.
    async fn start_goal_turn(
        self: &Arc<Self>,
        thread_id: &str,
        goal: &Goal,
        text: String,
        kind: GoalNoteKind,
        emit: Emit,
    ) {
        let token = match self.begin_turn(thread_id).await {
            Ok(t) => t,
            // Busy: a turn started meanwhile, and its end checks again.
            Err(Error::Busy) => return,
            Err(e) => {
                let reason = format!("Paused: {e}");
                let _ = self
                    .set_goal(thread_id, &emit, |g| {
                        g.end(GoalStatus::Paused, Some(reason))
                    })
                    .await;
                return;
            }
        };
        let mut m = Message::user(text);
        m.goal_note = Some(GoalNote {
            goal_id: goal.id.clone(),
            kind,
        });
        let msg = m.clone();
        if self
            .modify(thread_id, move |t| t.messages.push(m))
            .await
            .is_err()
        {
            self.end_turn(thread_id);
            return;
        }
        emit(ChatEvent::MessageAdded {
            thread_id: thread_id.to_string(),
            message: msg,
        });
        let chain = self.new_goal_chain().await;
        self.spawn_turn(thread_id.to_string(), chain, false, token, emit);
    }

    /// Whether any sub-thread of `primary_id` has a turn running.
    fn subthreads_running(&self, primary_id: &str) -> bool {
        self.list_threads()
            .map(|all| {
                all.iter()
                    .filter(|t| t.parent_id.as_deref() == Some(primary_id))
                    .any(|t| self.is_running(&t.id))
            })
            .unwrap_or(false)
    }

    /// Ask the evaluator model whether the goal's condition holds.
    async fn evaluate(&self, goal: &Goal, thread: &Thread) -> Result<(Verdict, String, String)> {
        let settings = self.settings().await;
        // The configured evaluator if it may be used, else the thread's model.
        let wanted = settings.goal.evaluator_model.trim().to_string();
        let mut choice = (thread.provider.clone(), thread.model.clone());
        if !wanted.is_empty() && settings.is_model_allowed(&wanted) {
            if let Some(p) = self
                .provider_infos()
                .into_iter()
                .find(|p| p.models.iter().any(|m| m.id == wanted))
            {
                if self.provider_status(&p.id).await?.is_none() {
                    choice = (p.id, wanted);
                }
            }
        }
        let (provider_id, model) = choice;
        let provider = self.provider(&provider_id)?;
        let request = ChatRequest {
            model: model.clone(),
            system: Some(EVALUATOR_SYSTEM.into()),
            messages: vec![Message::user(evaluator_prompt(goal, thread))],
            tools: Vec::new(),
            drop_mismatched_thinking: false,
        };
        let mut stream = provider
            .stream(&settings.provider(&provider_id), request)
            .await?;
        let mut text = String::new();
        while let Some(event) = stream.next().await {
            match event? {
                StreamEvent::TextDelta { text: t } => text.push_str(&t),
                StreamEvent::Completed { completion } => {
                    if let Some(e) = completion.error {
                        return Err(Error::Stream(e));
                    }
                    let full: String = completion
                        .parts
                        .iter()
                        .filter_map(|p| match p {
                            Part::Text { text } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect();
                    if !full.is_empty() {
                        text = full;
                    }
                    break;
                }
                _ => {}
            }
        }
        let (verdict, reason) = parse_verdict(&text);
        Ok((verdict, reason, model))
    }

    /// The `update_goal_plan` tool: replace the goal's plan.
    pub(crate) async fn tool_update_goal_plan(
        &self,
        thread_id: &str,
        input: &serde_json::Value,
        emit: &Emit,
    ) -> std::result::Result<String, String> {
        let thread = self.get_thread(thread_id).map_err(|e| e.to_string())?;
        if thread.goal.is_none() {
            return Err("No goal is set in this thread. The user sets one with /goal.".into());
        }
        let steps = input["steps"]
            .as_array()
            .ok_or("missing array field: steps")?;
        let mut plan = Vec::new();
        for (i, s) in steps.iter().enumerate() {
            let title = s["title"].as_str().unwrap_or_default().trim();
            if title.is_empty() {
                return Err(format!("step {} has no title", i + 1));
            }
            let status = match s["status"].as_str().unwrap_or("pending") {
                "pending" => StepStatus::Pending,
                "in_progress" => StepStatus::InProgress,
                "done" => StepStatus::Done,
                "blocked" => StepStatus::Blocked,
                other => return Err(format!("step {}: unknown status \"{other}\"", i + 1)),
            };
            let text = |k: &str| {
                s[k].as_str()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(|v| excerpt(v, 300))
            };
            plan.push(PlanStep {
                title: excerpt(title, 200),
                status,
                note: text("note"),
                thread_id: text("thread_id"),
            });
        }
        let t = self
            .set_goal(thread_id, emit, |g| g.plan = plan)
            .await
            .map_err(|e| e.to_string())?;
        let g = t.goal.expect("goal checked above");
        let done = g
            .plan
            .iter()
            .filter(|s| s.status == StepStatus::Done)
            .count();
        Ok(format!(
            "Plan saved: {done} of {} steps done.\n{}",
            g.plan.len(),
            g.plan_text()
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalAction {
    Pause,
    Resume,
    Clear,
}

/// Goal settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoalSettings {
    /// Turns a goal may take before it stops and summarises.
    #[serde(default = "default_max_turns")]
    pub max_turns: u32,
    /// The model that judges whether a goal is met. If it isn't allowed or
    /// its provider isn't set up, the thread's own model judges.
    #[serde(default = "default_evaluator")]
    pub evaluator_model: String,
    /// Wake-ups each goal turn's chain may use: a plan step's sub-thread
    /// takes two (its task and its result).
    #[serde(default = "default_goal_wakeups")]
    pub max_wakeups_per_turn: u32,
}

fn default_max_turns() -> u32 {
    20
}

fn default_evaluator() -> String {
    crate::provider::anthropic::TEST_MODEL.into()
}

fn default_goal_wakeups() -> u32 {
    16
}

impl Default for GoalSettings {
    fn default() -> Self {
        Self {
            max_turns: default_max_turns(),
            evaluator_model: default_evaluator(),
            max_wakeups_per_turn: default_goal_wakeups(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands() {
        assert_eq!(parse_command(""), Command::Status);
        assert_eq!(parse_command(" pause "), Command::Pause);
        assert_eq!(parse_command("Resume"), Command::Resume);
        for alias in ["clear", "stop", "off", "reset", "none", "cancel"] {
            assert_eq!(parse_command(alias), Command::Clear);
        }
        assert_eq!(
            parse_command("all tests pass"),
            Command::Set("all tests pass".into())
        );
    }

    #[test]
    fn verdicts() {
        assert_eq!(
            parse_verdict(r#"{"verdict":"met","reason":"Tests pass."}"#),
            (Verdict::Met, "Tests pass.".into())
        );
        assert_eq!(
            parse_verdict("Sure:\n```json\n{\"verdict\": \"not met\", \"reason\": \"x\"}\n```").0,
            Verdict::NotMet
        );
        assert_eq!(
            parse_verdict(r#"{"verdict":"impossible","reason":"No such file."}"#).0,
            Verdict::Impossible
        );
        let (v, reason) = parse_verdict("no idea");
        assert_eq!(v, Verdict::NotMet);
        assert!(reason.contains("could not be read"));
    }

    #[test]
    fn plan_text_marks_steps() {
        let mut g = Goal::new("x", 0, 5);
        assert_eq!(g.plan_text(), "(no plan recorded yet)");
        g.plan = vec![
            PlanStep {
                title: "Survey".into(),
                status: StepStatus::Done,
                note: Some("found 3 files".into()),
                thread_id: None,
            },
            PlanStep {
                title: "Write".into(),
                status: StepStatus::InProgress,
                note: None,
                thread_id: None,
            },
        ];
        assert_eq!(g.plan_text(), "1. [x] Survey (found 3 files)\n2. [~] Write");
    }

    #[test]
    fn evaluator_sees_the_conversation_since_the_goal() {
        let mut t = Thread::new("anthropic", "m");
        t.messages.push(Message::user("before the goal"));
        t.messages.push(Message::user("/goal write a haiku"));
        let mut reply = Message::user("Here is the haiku.");
        reply.role = Role::Assistant;
        t.messages.push(reply);
        let g = Goal::new("write a haiku", 1, 5);
        let prompt = evaluator_prompt(&g, &t);
        assert!(!prompt.contains("before the goal"));
        assert!(prompt.contains("USER: /goal write a haiku"));
        assert!(prompt.contains("AGENT: Here is the haiku."));
        assert!(prompt.contains("<condition>\nwrite a haiku\n</condition>"));
    }
}
