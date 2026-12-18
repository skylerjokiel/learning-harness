//! Coordination tools: how threads learn about and talk to each other.
//!
//! Threads come in two kinds:
//!
//! * **Primary** threads are the top-level threads the user creates. They see
//!   a status board of the other primaries (`list_threads`, `read_thread`),
//!   can message another primary (`send_to_primary`), and can start
//!   sub-threads (`spawn_subthread`).
//! * **Sub-threads** belong to one primary and can't start sub-threads of
//!   their own. They see nothing outside their family; to reach another
//!   primary they ask their own primary (`ask_primary`).
//!
//! A primary and its sub-threads share an append-only [`crate::log`]
//! (`post_to_log`, `read_log`). Every thread can set a one-line status
//! (`set_status`) that shows on the board.
//!
//! Threads "listen" by being woken: a message from another primary, a task, a
//! sub-thread's finished reply or a sub-thread's question is stored in the
//! receiving thread (as a user-role message with [`Message::from_thread`])
//! and starts a turn there. If the receiver is mid-turn the message waits in
//! an inbox until that turn ends, because a message can't be wedged between
//! a tool call and its result.
//!
//! ## The tool set
//!
//! Which tools a thread offers is decided once, at its first request, and
//! kept in [`Thread::tool_set`]: the built-in tools above (as the settings
//! were then) plus the tools of every MCP server that was enabled and
//! reachable ([`crate::mcp`]). Later requests send the same list, even if
//! the settings or servers changed, because Claude's earlier reasoning is
//! bound to the tools it saw and prompt caching needs an unchanged prefix.
//! New settings apply to new threads.
//!
//! A tool call goes to [`Harness::run_tool`], which sends MCP tools to their
//! server (after asking the user, if the server's approval setting says so)
//! and runs built-in tools here.
//!
//! To keep threads from running away, every message the user sends starts a
//! *chain*, and each wake-up a thread causes in another counts against it.
//! Once a chain has used `max_wakeups_per_chain` (setting, default 5),
//! messages are still delivered but start nothing.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::harness::{ApprovalDecision, ApprovalRequest, ChatEvent, Emit, Harness};
use crate::log::LogKind;
use crate::provider::ToolSpec;
use crate::skills;
use crate::thread::{
    excerpt, tidy_title, InboundKind, Message, Part, Role, Thread, ThreadRef, ThreadSummary,
    DEFAULT_TITLE,
};
use crate::{Error, Result};

/// Default and maximum number of messages `read_thread` returns.
const READ_DEFAULT: usize = 10;
const READ_MAX: usize = 50;

pub const LIST_THREADS: &str = "list_threads";
pub const READ_THREAD: &str = "read_thread";
pub const SEND_TO_PRIMARY: &str = "send_to_primary";
pub const SPAWN_SUBTHREAD: &str = "spawn_subthread";
pub const ASK_PRIMARY: &str = "ask_primary";
pub const POST_TO_LOG: &str = "post_to_log";
pub const READ_LOG: &str = "read_log";
pub const SET_STATUS: &str = "set_status";
pub const LOAD_SKILL: &str = "load_skill";
pub const SAVE_SKILL: &str = "save_skill";
pub const UPDATE_GOAL_PLAN: &str = "update_goal_plan";

fn spec(name: &str, description: &str, properties: Value, required: &[&str]) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        description: description.into(),
        input_schema: json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        }),
    }
}

/// The tools offered to a primary thread or to a sub-thread.
pub fn tool_specs(primary: bool) -> Vec<ToolSpec> {
    let mut tools = Vec::new();
    if primary {
        tools.push(spec(
            LIST_THREADS,
            "The status board: every primary (top-level) thread with its thread_id, title, \
             model, whether it is working right now, its status line, the start of its latest \
             reply, and when it last changed; plus your own sub-threads. The entry with \
             this_thread: true is you.",
            json!({}),
            &[],
        ));
        tools.push(spec(
            READ_THREAD,
            "Read the recent messages of another primary thread or of one of your sub-threads, \
             oldest first, as plain text.",
            json!({
                "thread_id": {"type": "string"},
                "last_n": {
                    "type": "integer",
                    "description": format!("How many messages; {READ_DEFAULT} if omitted, at most {READ_MAX}."),
                },
            }),
            &["thread_id"],
        ));
        tools.push(spec(
            SEND_TO_PRIMARY,
            "Send a message to another primary thread. It is woken to read it and may answer \
             with send_to_primary; the answer arrives here as a new message. Write the message \
             so it stands on its own: the other thread does not see this conversation.",
            json!({
                "thread_id": {"type": "string", "description": "A primary thread from list_threads."},
                "message": {"type": "string"},
            }),
            &["thread_id", "message"],
        ));
        tools.push(spec(
            SPAWN_SUBTHREAD,
            "Start a sub-thread to work on a task in parallel. It runs the task right away and \
             its final reply comes back to you as a new message. Sub-threads see only the task \
             you give them and the shared log, so make the task self-contained.",
            json!({
                "title": {"type": "string", "description": "Short name for the sub-thread."},
                "task": {"type": "string"},
            }),
            &["title", "task"],
        ));
    } else {
        tools.push(spec(
            ASK_PRIMARY,
            "Ask your primary thread for something you can't do from here, such as \
             information from another primary thread. It is woken to read the question; its \
             answer comes back only if it decides to reply.",
            json!({"message": {"type": "string"}}),
            &["message"],
        ));
    }
    tools.push(spec(
        POST_TO_LOG,
        "Add an entry to the log your thread family shares (your primary thread and its \
         sub-threads). Use it for progress, findings and hand-offs that the others should see. \
         It does not wake anyone.",
        json!({"text": {"type": "string"}}),
        &["text"],
    ));
    tools.push(spec(
        READ_LOG,
        "Read your thread family's shared log, oldest first. Pass since (an entry's seq) to get \
         only newer entries.",
        json!({"since": {"type": "integer"}}),
        &[],
    ));
    tools.push(spec(
        SET_STATUS,
        "Set the one-line status other threads see for this thread, such as what you are \
         working on or waiting for.",
        json!({"status": {"type": "string"}}),
        &["status"],
    ));
    tools
}

/// The goal tool, offered to every primary thread whatever the coordination
/// setting (a goal can run without sub-threads). See [`crate::goal`].
pub fn goal_tool_specs() -> Vec<ToolSpec> {
    vec![spec(
        UPDATE_GOAL_PLAN,
        "Record the plan for this thread's goal (set by the user with /goal), replacing the \
         previous one. Call it once the plan is drafted, and again whenever a step starts, \
         finishes, gets blocked or the plan changes. Keep steps few (3 to 8) and concrete; \
         note says how the step is checked or what came of it.",
        json!({
            "steps": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "title": {"type": "string"},
                        "status": {
                            "type": "string",
                            "enum": ["pending", "in_progress", "done", "blocked"],
                        },
                        "note": {"type": "string"},
                        "thread_id": {
                            "type": "string",
                            "description": "The sub-thread working on this step, if any.",
                        },
                    },
                    "required": ["title", "status"],
                },
            },
        }),
        &["steps"],
    )]
}

/// The skill tools, offered to every thread whatever the coordination
/// setting. Their descriptions never change: the list of skills reaches the
/// model through the conversation instead (see [`crate::skills`]).
pub fn skill_tool_specs() -> Vec<ToolSpec> {
    vec![
        spec(
            LOAD_SKILL,
            "Load a skill: a saved set of instructions for a kind of task. When the user's \
             request matches a skill in the latest <available-skills> list, load it and follow \
             it. Pass file to read one of the skill's other files instead of its instructions.",
            json!({
                "name": {"type": "string"},
                "file": {"type": "string", "description": "A file the skill lists, such as REFERENCE.md."},
            }),
            &["name"],
        ),
        spec(
            SAVE_SKILL,
            "Create or replace a skill, which the user can then run by typing /name. Only \
             save a skill the user asked for and agreed to. Saving under an existing name \
             replaces that skill.",
            json!({
                "name": {
                    "type": "string",
                    "description": "Lowercase letters, digits and hyphens, such as release-notes.",
                },
                "description": {
                    "type": "string",
                    "description": "What the skill does, then \"Use when ...\" with its triggers. At most 1024 characters.",
                },
                "instructions": {"type": "string", "description": "The skill's instructions, in Markdown."},
                "files": {
                    "type": "object",
                    "description": "Optional extra files for the skill's folder: path relative to it -> content.",
                    "additionalProperties": {"type": "string"},
                },
            }),
            &["name", "description", "instructions"],
        ),
    ]
}

/// The tools a thread offers its model. See the module docs.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ToolSet {
    /// Every tool, as sent to the model.
    pub tools: Vec<ToolSpec>,
    /// Which of them belong to MCP servers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp: Vec<McpToolRef>,
}

/// An MCP server's tool in a [`ToolSet`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpToolRef {
    /// The name the model sees: `mcp__<server>__<tool>`.
    pub name: String,
    pub server: String,
    /// The tool's own name on its server.
    pub tool: String,
    /// The server marked it read-only (a hint).
    #[serde(default)]
    pub read_only: bool,
}

impl ToolSet {
    pub fn mcp_tool(&self, name: &str) -> Option<&McpToolRef> {
        self.mcp.iter().find(|t| t.name == name)
    }
}

/// The turn a tool call is made from.
pub(crate) struct CallContext<'a> {
    pub thread: &'a Thread,
    /// The chain this turn belongs to.
    pub chain: &'a str,
    pub emit: &'a Emit,
    /// Cancelled when the user stops the turn.
    pub token: &'a CancellationToken,
}

impl CallContext<'_> {
    pub(crate) fn from(&self, kind: InboundKind) -> ThreadRef {
        ThreadRef {
            id: self.thread.id.clone(),
            title: self.thread.title.clone(),
            kind,
            chain: self.chain.to_string(),
        }
    }
}

impl Harness {
    /// Run one tool call and return its result part. Never fails: errors are
    /// returned to the model as an error result.
    pub(crate) async fn run_tool(
        self: &Arc<Self>,
        cx: &CallContext<'_>,
        id: &str,
        name: &str,
        input: &Value,
    ) -> Part {
        let mcp = cx
            .thread
            .tool_set
            .as_ref()
            .and_then(|s| s.mcp_tool(name))
            .cloned();
        let result = match (name, mcp) {
            (_, Some(tool)) => self.tool_mcp(cx, id, &tool, input).await,
            (name, None) => {
                (cx.emit)(ChatEvent::ToolStarted {
                    thread_id: cx.thread.id.clone(),
                    call_id: id.to_string(),
                    name: name.to_string(),
                });
                self.run_builtin(cx, name, input).await
            }
        };
        let (content, is_error) = match result {
            Ok(c) => (c, false),
            Err(e) => (e, true),
        };
        Part::ToolResult {
            tool_call_id: id.to_string(),
            name: name.to_string(),
            content,
            is_error,
        }
    }

    /// Run an MCP server's tool, asking the user first if needed. `Ok` with
    /// the text, or `Err` with the reason for the model.
    async fn tool_mcp(
        self: &Arc<Self>,
        cx: &CallContext<'_>,
        id: &str,
        tool: &McpToolRef,
        input: &Value,
    ) -> Result<String, String> {
        let config = self
            .settings()
            .await
            .mcp_server(&tool.server)
            .cloned()
            .ok_or_else(|| format!("the MCP server \"{}\" was removed in Settings", tool.server))?;
        if config.needs_approval(&tool.tool, tool.read_only) {
            let request = ApprovalRequest {
                thread_id: cx.thread.id.clone(),
                call_id: id.to_string(),
                tool: tool.name.clone(),
                server: tool.server.clone(),
                server_tool: tool.tool.clone(),
                input: input.clone(),
                read_only: tool.read_only,
            };
            match self.ask_approval(request, cx.token, cx.emit).await {
                ApprovalDecision::AllowOnce | ApprovalDecision::AlwaysAllow => {}
                ApprovalDecision::Deny => {
                    return Err(
                        "The user declined to run this tool. Don't retry it unless they ask; \
                                ask them what to do instead if it matters."
                            .into(),
                    )
                }
            }
        }
        (cx.emit)(ChatEvent::ToolStarted {
            thread_id: cx.thread.id.clone(),
            call_id: id.to_string(),
            name: tool.name.clone(),
        });
        let conn = self
            .mcp
            .connection(&tool.server)
            .await
            .map_err(|e| format!("could not reach the MCP server \"{}\": {e}", tool.server))?;
        let spec = conn.tool(&tool.tool).ok_or_else(|| {
            format!(
                "the MCP server \"{}\" no longer offers {}",
                tool.server, tool.tool
            )
        })?;
        let out = tokio::select! {
            r = conn.client.call_tool(spec, crate::mcp::arguments(input)) => r,
            _ = cx.token.cancelled() => return Err("Stopped: the user stopped this turn.".into()),
        }?;
        if out.is_error {
            Err(out.text)
        } else {
            Ok(out.text)
        }
    }

    async fn run_builtin(
        self: &Arc<Self>,
        cx: &CallContext<'_>,
        name: &str,
        input: &Value,
    ) -> Result<String, String> {
        let primary = cx.thread.is_primary();
        match name {
            LIST_THREADS if primary => self.tool_list_threads(cx),
            READ_THREAD if primary => self.tool_read_thread(cx, input),
            SEND_TO_PRIMARY if primary => self.tool_send_to_primary(cx, input).await,
            SPAWN_SUBTHREAD if primary => self.tool_spawn(cx, input).await,
            ASK_PRIMARY if !primary => self.tool_ask_primary(cx, input).await,
            POST_TO_LOG => self.tool_post(cx, input).await,
            READ_LOG => self.tool_read_log(cx, input),
            SET_STATUS => self.tool_set_status(cx, input).await,
            LOAD_SKILL => self.tool_load_skill(input),
            SAVE_SKILL => self.tool_save_skill(input),
            UPDATE_GOAL_PLAN if primary => {
                self.tool_update_goal_plan(&cx.thread.id, input, cx.emit)
                    .await
            }
            n if crate::inspect::is_inspect_tool(n) => self.run_inspect(cx, n, input).await,
            other => Err(format!("{other} is not available in this thread")),
        }
    }

    fn tool_load_skill(&self, input: &Value) -> Result<String, String> {
        let name = nonempty(input, "name")?;
        let name = name.trim_start_matches(['/', '\\']);
        match input["file"]
            .as_str()
            .map(str::trim)
            .filter(|f| !f.is_empty())
        {
            Some(file) => self.skills.read_file(name, file).map_err(|e| e.to_string()),
            None => {
                let s = self.skills.get(name).map_err(|e| e.to_string())?;
                let mut out = format!(
                    "<skill name=\"{}\">\n{}\n</skill>",
                    s.info.name, s.instructions
                );
                if !s.info.files.is_empty() {
                    out.push_str(&format!(
                        "\n\nOther files in this skill (load with file): {}",
                        s.info.files.join(", ")
                    ));
                }
                Ok(out)
            }
        }
    }

    fn tool_save_skill(&self, input: &Value) -> Result<String, String> {
        let name = nonempty(input, "name")?;
        let description = nonempty(input, "description")?;
        let instructions = nonempty(input, "instructions")?;
        if description.chars().count() > 1024 {
            return Err("the description is over 1024 characters".into());
        }
        let mut files = Vec::new();
        match &input["files"] {
            Value::Null => {}
            Value::Object(map) => {
                for (path, content) in map {
                    let content = content
                        .as_str()
                        .ok_or_else(|| format!("files.{path} must be a string"))?;
                    files.push((path.clone(), content.to_string()));
                }
            }
            _ => return Err("files must be an object of path -> content".into()),
        }
        let existed = self.skills.get(name).is_ok_and(|s| !s.info.builtin);
        let s = self
            .skills
            .save(name, description, instructions, &files)
            .map_err(|e| e.to_string())?;
        Ok(format!(
            "{} the skill /{}. The user can run it by typing /{} at the start of a message.",
            if existed { "Replaced" } else { "Saved" },
            s.info.name,
            s.info.name
        ))
    }

    fn tool_list_threads(&self, cx: &CallContext<'_>) -> Result<String, String> {
        let all = self.list_threads().map_err(|e| e.to_string())?;
        let card = |t: &ThreadSummary| {
            json!({
                "thread_id": t.id,
                "title": t.title,
                "role": t.role,
                "model": t.model,
                "working": self.is_running(&t.id),
                "status": t.status,
                "latest_reply": t.last_reply,
                "updated_at": t.updated_at,
            })
        };
        let primaries: Vec<Value> = all
            .iter()
            .filter(|t| t.parent_id.is_none())
            .map(|t| {
                let mut c = card(t);
                let subs = all
                    .iter()
                    .filter(|s| s.parent_id.as_deref() == Some(t.id.as_str()));
                if t.id == cx.thread.id {
                    c["this_thread"] = json!(true);
                    c["subthreads"] = Value::Array(subs.map(card).collect());
                } else {
                    c["subthread_count"] = json!(subs.count());
                }
                c
            })
            .collect();
        Ok(Value::Array(primaries).to_string())
    }

    /// A thread a primary may look at: another primary, or its own sub-thread.
    fn visible_to(&self, cx: &CallContext<'_>, id: &str) -> Result<Thread, String> {
        let t = self.get_thread(id).map_err(|e| e.to_string())?;
        if t.is_primary() || t.parent_id.as_deref() == Some(cx.thread.id.as_str()) {
            Ok(t)
        } else {
            Err("that is another primary thread's sub-thread; only its primary can see it".into())
        }
    }

    fn tool_read_thread(&self, cx: &CallContext<'_>, input: &Value) -> Result<String, String> {
        let thread = self.visible_to(cx, str_arg(input, "thread_id")?)?;
        let n = input["last_n"]
            .as_u64()
            .map(|n| (n as usize).clamp(1, READ_MAX))
            .unwrap_or(READ_DEFAULT);
        let history: Vec<&Message> = thread.history().collect();
        let start = history.len().saturating_sub(n);
        let mut out = format!(
            "Thread \"{}\" ({} messages, showing the last {}):\n",
            thread.title,
            history.len(),
            history.len() - start
        );
        for m in &history[start..] {
            out.push('\n');
            out.push_str(&transcript_line(m));
        }
        Ok(out)
    }

    async fn tool_send_to_primary(
        self: &Arc<Self>,
        cx: &CallContext<'_>,
        input: &Value,
    ) -> Result<String, String> {
        let target = self
            .get_thread(str_arg(input, "thread_id")?)
            .map_err(|e| e.to_string())?;
        let text = nonempty(input, "message")?;
        if target.id == cx.thread.id {
            return Err("that is this thread".into());
        }
        if !target.is_primary() {
            return Err("that is a sub-thread; you can only message primary threads".into());
        }
        let message = Message::from_thread(text, cx.from(InboundKind::Message));
        let status = self
            .deliver(&target.id, vec![message], cx.emit.clone())
            .await
            .map_err(|e| e.to_string())?;
        Ok(format!("Delivered to \"{}\". {status}", target.title))
    }

    async fn tool_spawn(
        self: &Arc<Self>,
        cx: &CallContext<'_>,
        input: &Value,
    ) -> Result<String, String> {
        let title = nonempty(input, "title")?;
        let task = nonempty(input, "task")?;
        let mut sub = Thread::new(&cx.thread.provider, &cx.thread.model);
        sub.title = tidy_title(title);
        if sub.title.is_empty() {
            sub.title = DEFAULT_TITLE.into();
        }
        sub.parent_id = Some(cx.thread.id.clone());
        let siblings = self.list_threads().map_err(|e| e.to_string())?;
        sub.sub_number = Some(
            siblings
                .iter()
                .filter(|t| t.parent_id.as_deref() == Some(cx.thread.id.as_str()))
                .filter_map(|t| t.sub_number)
                .max()
                .unwrap_or(0)
                + 1,
        );
        sub.system_prompt = cx.thread.system_prompt.clone();
        self.save_new_thread(&sub).map_err(|e| e.to_string())?;
        let note = format!("Started {} \"{}\": {task}", sub.role(), sub.title);
        self.log(&cx.thread.id, cx.thread, LogKind::Spawned, &note, cx.emit)
            .await;
        let message = Message::from_thread(task, cx.from(InboundKind::Task));
        let status = self
            .deliver(&sub.id, vec![message], cx.emit.clone())
            .await
            .map_err(|e| e.to_string())?;
        Ok(format!(
            "Started {} \"{}\" (thread_id {}). {status}",
            sub.role(),
            sub.title,
            sub.id
        ))
    }

    async fn tool_ask_primary(
        self: &Arc<Self>,
        cx: &CallContext<'_>,
        input: &Value,
    ) -> Result<String, String> {
        let text = nonempty(input, "message")?;
        let parent = cx.thread.primary_id().to_string();
        self.log(&parent, cx.thread, LogKind::Ask, text, cx.emit)
            .await;
        let message = Message::from_thread(text, cx.from(InboundKind::Ask));
        let status = self
            .deliver(&parent, vec![message], cx.emit.clone())
            .await
            .map_err(|e| e.to_string())?;
        Ok(format!("Asked your primary thread. {status}"))
    }

    async fn tool_post(&self, cx: &CallContext<'_>, input: &Value) -> Result<String, String> {
        let text = nonempty(input, "text")?;
        match self
            .log(
                cx.thread.primary_id(),
                cx.thread,
                LogKind::Post,
                text,
                cx.emit,
            )
            .await
        {
            Some(seq) => Ok(format!("Posted as entry {seq}.")),
            None => Err("could not write to the log".into()),
        }
    }

    fn tool_read_log(&self, cx: &CallContext<'_>, input: &Value) -> Result<String, String> {
        let since = input["since"].as_u64().unwrap_or(0);
        let entries = self
            .get_log(cx.thread.primary_id())
            .map_err(|e| e.to_string())?;
        let lines: Vec<String> = entries
            .into_iter()
            .filter(|e| e.seq > since)
            .map(|e| {
                let kind = serde_json::to_value(e.kind)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_default();
                let who = if e.thread_role.is_empty() {
                    format!("\"{}\"", e.thread_title)
                } else {
                    format!("{} \"{}\"", e.thread_role, e.thread_title)
                };
                format!(
                    "#{} {} [{}] {}: {}",
                    e.seq,
                    e.at.format("%H:%M:%S"),
                    kind,
                    who,
                    e.text
                )
            })
            .collect();
        if lines.is_empty() {
            Ok("No entries.".into())
        } else {
            Ok(lines.join("\n"))
        }
    }

    async fn tool_set_status(&self, cx: &CallContext<'_>, input: &Value) -> Result<String, String> {
        let status = excerpt(nonempty(input, "status")?, 200);
        let s = status.clone();
        self.modify(&cx.thread.id, move |t| t.status = Some(s))
            .await
            .map_err(|e| e.to_string())?;
        self.log(
            cx.thread.primary_id(),
            cx.thread,
            LogKind::Status,
            &status,
            cx.emit,
        )
        .await;
        Ok("Status updated.".into())
    }

    /// Append to a family log and tell the UI. Returns the entry's seq.
    pub(crate) async fn log(
        &self,
        primary_id: &str,
        by: &Thread,
        kind: LogKind,
        text: &str,
        emit: &Emit,
    ) -> Option<u64> {
        let entry = self
            .append_log(primary_id, &by.id, &by.title, &by.role(), kind, text)
            .await
            .ok()?;
        let seq = entry.seq;
        emit(ChatEvent::LogAppended {
            primary_id: primary_id.to_string(),
            entry,
        });
        Some(seq)
    }

    /// Put messages from other threads into `target` and wake it if the
    /// chain allows. If `target` is mid-turn they wait in its inbox. Returns
    /// a sentence for the sender saying what happened.
    pub(crate) async fn deliver(
        self: &Arc<Self>,
        target: &str,
        messages: Vec<Message>,
        emit: Emit,
    ) -> Result<String> {
        let Some(chain) = messages
            .iter()
            .rev()
            .find_map(|m| m.from_thread.as_ref().map(|f| f.chain.clone()))
        else {
            return Err(Error::Stream(
                "deliver needs a message from a thread".into(),
            ));
        };
        if self.is_running(target) {
            return Ok(self.queue(target, messages));
        }
        let max = match self.chain_limit(&chain) {
            Some(max) => max,
            None => self.settings().await.max_wakeups_per_chain,
        };
        if !self.take_wakeup(&chain, max) {
            self.append_inbound(target, messages, &emit).await?;
            return Ok(format!(
                "It was not woken: this chain of automatic turns used its limit of {max} \
                 wake-ups. It will see the message the next time the user writes there."
            ));
        }
        // Claim the thread before appending, so nothing can start a turn in
        // between.
        let token = match self.begin_turn(target).await {
            Ok(token) => token,
            Err(Error::Busy) => {
                self.refund_wakeup(&chain);
                return Ok(self.queue(target, messages));
            }
            Err(e) => {
                self.refund_wakeup(&chain);
                self.append_inbound(target, messages, &emit).await?;
                return Ok(format!("It could not be woken: {e}."));
            }
        };
        if let Err(e) = self.append_inbound(target, messages, &emit).await {
            self.end_turn(target);
            return Err(e);
        }
        self.spawn_turn(target.to_string(), chain, false, token, emit);
        Ok("It is working on it now.".into())
    }

    fn queue(&self, target: &str, messages: Vec<Message>) -> String {
        self.inbox
            .lock()
            .unwrap()
            .entry(target.to_string())
            .or_default()
            .extend(messages);
        "That thread is busy; it gets the message when its current turn ends.".to_string()
    }

    pub(crate) async fn append_inbound(
        &self,
        target: &str,
        messages: Vec<Message>,
        emit: &Emit,
    ) -> Result<()> {
        let list = self.skills_list_text();
        let mut added = messages;
        let saved = self
            .modify(target, |t| {
                // The list of skills rides on the first message, like a user's.
                if let Some(first) = added.first_mut() {
                    skills::attach_list(&t.messages, first, &list);
                }
                t.messages.extend(added.iter().cloned());
            })
            .await;
        saved?;
        for message in added {
            emit(ChatEvent::MessageAdded {
                thread_id: target.to_string(),
                message,
            });
        }
        Ok(())
    }

    /// Called when a turn ends: hand over anything that arrived meanwhile.
    pub(crate) async fn flush_inbox(self: &Arc<Self>, thread_id: &str, emit: Emit) {
        let pending = self.inbox.lock().unwrap().remove(thread_id);
        if let Some(messages) = pending.filter(|m| !m.is_empty()) {
            // Deleted thread or disk error: nothing sensible left to do.
            let _ = self.deliver(thread_id, messages, emit).await;
        }
    }

    /// Called when a sub-thread's turn ends: log its reply, and unless the
    /// user started the turn, send the reply back to the primary.
    pub(crate) async fn report_to_primary(
        self: &Arc<Self>,
        thread_id: &str,
        chain: &str,
        by_user: bool,
        reply: &Message,
        emit: Emit,
    ) {
        let Ok(thread) = self.get_thread(thread_id) else {
            return;
        };
        let Some(parent) = thread.parent_id.clone() else {
            return;
        };
        let text = match &reply.error {
            Some(e) => format!("(the turn failed: {e})"),
            None => reply.text(),
        };
        if text.trim().is_empty() {
            return;
        }
        self.log(&parent, &thread, LogKind::Result, &text, &emit)
            .await;
        if by_user {
            return; // the user is talking to the sub-thread directly
        }
        if thread.comparison.is_some() {
            return; // compare_models waits for the reply and returns it itself
        }
        let from = ThreadRef {
            id: thread.id.clone(),
            title: thread.title.clone(),
            kind: InboundKind::SubthreadResult,
            chain: chain.to_string(),
        };
        let _ = self
            .deliver(&parent, vec![Message::from_thread(text, from)], emit)
            .await;
    }
}

pub(crate) fn str_arg<'a>(input: &'a Value, key: &str) -> Result<&'a str, String> {
    input[key]
        .as_str()
        .ok_or_else(|| format!("missing string field: {key}"))
}

pub(crate) fn nonempty<'a>(input: &'a Value, key: &str) -> Result<&'a str, String> {
    let s = str_arg(input, key)?.trim();
    if s.is_empty() {
        Err(format!("{key} is empty"))
    } else {
        Ok(s)
    }
}

/// One message as a line of plain-text transcript, for `read_thread`.
pub(crate) fn transcript_line(m: &Message) -> String {
    let mut pieces = Vec::new();
    for p in &m.parts {
        match p {
            Part::Text { text } if !text.is_empty() => pieces.push(text.clone()),
            Part::ToolCall { name, input, .. } => pieces.push(format!("(called {name} {input})")),
            Part::ToolResult { name, content, .. } => {
                pieces.push(format!("({name} returned: {})", excerpt(content, 200)))
            }
            _ => {}
        }
    }
    let who = match (&m.role, &m.from_thread) {
        (_, Some(f)) => format!("from thread \"{}\"", f.title),
        (Role::User, None) if m.parts.iter().all(|p| matches!(p, Part::ToolResult { .. })) => {
            "tools".to_string()
        }
        (Role::User, None) => "user".to_string(),
        (Role::Assistant, None) => "assistant".to_string(),
    };
    format!("[{who}] {}", pieces.join(" "))
}
