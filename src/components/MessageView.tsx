import { memo, useState, type ReactNode } from "react";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { RoleBadge } from "./RoleBadge";
import { isToolResults, mcpName, parseCommand, type InboundKind, type Message, type Part } from "../types";

export const Markdown = memo(function Markdown({ text }: { text: string }) {
  return (
    <div className="md">
      <ReactMarkdown
        remarkPlugins={[remarkGfm]}
        components={{
          a: ({ node: _n, ...props }) => <a {...props} target="_blank" rel="noreferrer" />,
        }}
      >
        {text}
      </ReactMarkdown>
    </div>
  );
});

export function ThinkingBlock({ text, live = false }: { text: string; live?: boolean }) {
  const [open, setOpen] = useState(false);
  return (
    <div className="thinking">
      <button className="thinking-toggle" onClick={() => setOpen((o) => !o)}>
        {open ? "▾" : "▸"} {live ? "Thinking…" : "Thought process"}
      </button>
      {(open || live) && <div className="thinking-body">{text}</div>}
    </div>
  );
}

type ToolResult = Extract<Part, { type: "tool_result" }>;

interface MessageProps {
  message: Message;
  /** Tool results in the thread, by the id of the call they answer. */
  results: Map<string, ToolResult>;
  /** Thread titles by id, to name the threads tools point at. */
  titles: Map<string, string>;
  /** Thread roles by id ("Orchestrator", "Sub-thread 1"...). */
  roles?: Map<string, string>;
  onOpenThread: (id: string) => void;
  /** Open the inspector on this (assistant) message. */
  onInspect?: (id: string) => void;
  /** The inspector is showing this message. */
  inspected?: boolean;
}

const TOOL_LABELS: Record<string, string> = {
  list_threads: "Checked the status board",
  read_thread: "Read",
  send_to_primary: "Messaged",
  spawn_subthread: "Started a sub-thread",
  ask_primary: "Asked the primary thread",
  post_to_log: "Posted to the log",
  read_log: "Read the log",
  set_status: "Set status",
  load_skill: "Loaded skill",
  save_skill: "Saved skill",
  update_goal_plan: "Updated the goal's plan",
  inspect_threads: "Inspected the run data of all threads",
  inspect_thread: "Inspected the run data of",
  inspect_call: "Inspected",
};

const INBOUND_LABELS: Record<InboundKind, string> = {
  message: "Message from",
  task: "Task from",
  subthread_result: "Result from",
  ask: "Question from",
};

/** The free-text argument worth showing for each tool. */
const shownText = (call: Extract<Part, { type: "tool_call" }>) => {
  const i = call.input;
  const v = i.message ?? i.task ?? i.text ?? i.status;
  return typeof v === "string" ? v : null;
};

function ThreadLink({ id, title, onOpen }: { id: string; title: string; onOpen: (id: string) => void }) {
  return (
    <button className="link thread-link" onClick={() => onOpen(id)} title="Open this thread">
      {title}
    </button>
  );
}

function ToolCallView({
  call,
  result,
  titles,
  onOpenThread,
}: {
  call: Extract<Part, { type: "tool_call" }>;
  result?: ToolResult;
  titles: Map<string, string>;
  onOpenThread: (id: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const target = typeof call.input.thread_id === "string" ? call.input.thread_id : null;
  const message = shownText(call);
  const spawnedTitle = call.name === "spawn_subthread" && typeof call.input.title === "string" ? call.input.title : null;
  const skillName =
    (call.name === "load_skill" || call.name === "save_skill") && typeof call.input.name === "string"
      ? `/${call.input.name.replace(/^[/\\]/, "")}${typeof call.input.file === "string" ? ` · ${call.input.file}` : ""}`
      : null;
  const status = !result ? "running" : result.is_error ? "error" : "ok";
  const mcp = mcpName(call.name);
  if (call.name === "compare_models")
    return <CompareView call={call} result={result} titles={titles} onOpenThread={onOpenThread} />;
  // The inspection tools take a thread_id, part of a title, or nothing (this thread).
  const inspects = call.name === "inspect_thread" || call.name === "inspect_call";
  const inspected = inspects
    ? `${call.name === "inspect_call" ? (typeof call.input.call === "number" ? `call ${call.input.call} of ` : "the latest call of ") : ""}${
        target && titles.has(target) ? "" : target ? `"${target}"` : "this thread"
      }`
    : null;
  if (mcp) return <McpToolCallView call={call} result={result} server={mcp.server} tool={mcp.tool} />;
  return (
    <div className={`tool ${status}`}>
      <div className="tool-head">
        <span className="tool-icon" aria-hidden>
          {status === "running" ? "…" : status === "error" ? "!" : "✓"}
        </span>
        <span>{TOOL_LABELS[call.name] ?? call.name}</span>
        {inspected && <span>{inspected}</span>}
        {target && (!inspects || titles.has(target)) && (
          <ThreadLink id={target} title={titles.get(target) ?? "a deleted thread"} onOpen={onOpenThread} />
        )}
        {spawnedTitle && <strong>{spawnedTitle}</strong>}
        {skillName && <strong className="tool-skill">{skillName}</strong>}
        <button className="link tool-toggle" onClick={() => setOpen((o) => !o)}>
          {open ? "Hide details" : "Details"}
        </button>
      </div>
      {message && <div className="tool-message">{message}</div>}
      {result && (result.is_error || ["send_to_primary", "spawn_subthread", "ask_primary", "save_skill"].includes(call.name)) && (
        <div className="tool-result">{result.content}</div>
      )}
      {open && (
        <pre className="tool-details">
          {call.name}({JSON.stringify(call.input, null, 2)})
          {result ? `\n\n→ ${result.content}` : ""}
        </pre>
      )}
    </div>
  );
}

interface CompareResult {
  thread_id: string;
  model: string;
  model_name: string;
  reply?: string;
  error?: string;
  model_calls?: number;
  input_tokens?: number;
  output_tokens?: number;
  cost_usd?: number | null;
  seconds?: number;
  tools_used?: Record<string, number>;
}

function parseCompare(content: string): { results: CompareResult[]; stopped?: string } | null {
  try {
    const v = JSON.parse(content);
    return Array.isArray(v?.results) ? v : null;
  } catch {
    return null;
  }
}

/** compare_models: the same prompt on several models, their answers side by side. */
function CompareView({
  call,
  result,
  titles,
  onOpenThread,
}: {
  call: Extract<Part, { type: "tool_call" }>;
  result?: ToolResult;
  titles: Map<string, string>;
  onOpenThread: (id: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const status = !result ? "running" : result.is_error ? "error" : "ok";
  const models = Array.isArray(call.input.models) ? (call.input.models as string[]) : [];
  const prompt = typeof call.input.prompt === "string" ? call.input.prompt : "";
  const data = result && !result.is_error ? parseCompare(result.content) : null;
  const fastest = data ? Math.min(...data.results.map((r) => r.seconds ?? Infinity)) : null;
  return (
    <div className={`tool compare ${status}`}>
      <div className="tool-head">
        <span className="tool-icon" aria-hidden>
          {status === "running" ? "…" : status === "error" ? "!" : "✓"}
        </span>
        <span>{status === "running" ? "Comparing" : "Compared"}</span>
        <strong>{models.length} models</strong>
        <button className="link tool-toggle" onClick={() => setOpen((o) => !o)}>
          {open ? "Hide details" : "Details"}
        </button>
      </div>
      {prompt && <div className="tool-message compare-prompt">{prompt}</div>}
      {status === "running" && <div className="tool-running">Running {models.join(", ")} in sub-threads…</div>}
      {result?.is_error && <div className="tool-result">{result.content}</div>}
      {data && (
        <div className="compare-grid" style={{ gridTemplateColumns: `repeat(${Math.min(data.results.length, 4)}, minmax(0, 1fr))` }}>
          {data.results.map((r) => (
            <div key={r.thread_id} className={`compare-col ${r.error ? "failed" : ""}`}>
              <div className="compare-head">
                <strong>{r.model_name}</strong>
                {titles.has(r.thread_id) && (
                  <button className="link" onClick={() => onOpenThread(r.thread_id)} title={titles.get(r.thread_id)}>
                    Open run
                  </button>
                )}
              </div>
              <div className="compare-stats">
                {r.seconds != null && (
                  <span className={r.seconds === fastest && data.results.length > 1 ? "best" : ""}>{r.seconds}s</span>
                )}
                {r.output_tokens != null && <span>{r.output_tokens.toLocaleString()} out</span>}
                {r.input_tokens != null && <span>{r.input_tokens.toLocaleString()} in</span>}
                {r.cost_usd != null && <span>${r.cost_usd < 0.01 ? r.cost_usd.toFixed(5) : r.cost_usd.toFixed(3)}</span>}
                {r.model_calls != null && r.model_calls > 1 && <span>{r.model_calls} calls</span>}
              </div>
              {r.error && <div className="msg-error">{r.error}</div>}
              {r.reply && (
                <div className="compare-reply">
                  <Markdown text={r.reply} />
                </div>
              )}
            </div>
          ))}
        </div>
      )}
      {data?.stopped && <div className="tool-result">{data.stopped}</div>}
      {open && (
        <pre className="tool-details">
          compare_models({JSON.stringify(call.input, null, 2)})
          {result ? `\n\n→ ${result.content}` : ""}
        </pre>
      )}
    </div>
  );
}

/** The arguments of a call on one line: `a: 1, text: "hi"`. */
function argsLine(input: Record<string, unknown>): string {
  return Object.entries(input)
    .map(([k, v]) => `${k}: ${typeof v === "string" ? JSON.stringify(v) : JSON.stringify(v)}`)
    .join(", ");
}

/** A call to an MCP server's tool: server and tool, arguments, and what it returned. */
function McpToolCallView({
  call,
  result,
  server,
  tool,
}: {
  call: Extract<Part, { type: "tool_call" }>;
  result?: ToolResult;
  server: string;
  tool: string;
}) {
  const [open, setOpen] = useState(false);
  const status = !result ? "running" : result.is_error ? "error" : "ok";
  const args = argsLine(call.input);
  return (
    <div className={`tool mcp ${status}`}>
      <div className="tool-head">
        <span className="tool-icon" aria-hidden>
          {status === "running" ? "…" : status === "error" ? "!" : "✓"}
        </span>
        <span className="mcp-badge">MCP</span>
        <strong>
          {server} · {tool}
        </strong>
        {args && <code className="tool-args">({args.length > 90 ? `${args.slice(0, 90)}…` : args})</code>}
        <button className="link tool-toggle" onClick={() => setOpen((o) => !o)}>
          {open ? "Hide details" : "Details"}
        </button>
      </div>
      {result && !open && (
        <div className={`tool-output ${result.content.split("\n").length > 4 || result.content.length > 400 ? "clipped" : ""}`}>
          {result.content}
        </div>
      )}
      {open && (
        <pre className="tool-details">
          {JSON.stringify(call.input, null, 2)}
          {result ? `\n\n→ ${result.content}` : ""}
        </pre>
      )}
    </div>
  );
}

/** Longer than this (or more lines than COLLAPSED_LINES) starts collapsed. */
const COLLAPSE_CHARS = 280;
const COLLAPSED_LINES = 3;

/**
 * A message from another thread. Replies from sub-threads start collapsed to
 * their first few lines, so a primary with several sub-threads stays readable.
 */
function InboundText({ text, collapsible }: { text: string; collapsible: boolean }) {
  const long = collapsible && (text.length > COLLAPSE_CHARS || text.split("\n").length > COLLAPSED_LINES);
  const [open, setOpen] = useState(false);
  if (!long) return <div className="inbound-text">{text}</div>;
  return (
    <>
      <div className={`inbound-text ${open ? "" : "collapsed"}`}>{text}</div>
      <button className="link inbound-toggle" onClick={() => setOpen((o) => !o)} aria-expanded={open}>
        {open ? "Show less" : "Show full reply"}
      </button>
    </>
  );
}

/**
 * A sub-thread's reply or question, shown in its orchestrator's chat as one
 * line: who, and the start of what they said. Click to read it all.
 */
function CompactInbound({
  label,
  role,
  link,
  kind,
  text,
}: {
  label: string;
  role?: string;
  link: ReactNode;
  kind: string;
  text: string;
}) {
  const [open, setOpen] = useState(false);
  const preview = text.replace(/\s+/g, " ").trim();
  return (
    <div className={`msg inbound compact ${kind} ${open ? "open" : ""}`}>
      <div
        className="compact-row"
        role="button"
        tabIndex={0}
        aria-expanded={open}
        title={open ? "Hide" : "Show the whole reply"}
        onClick={() => setOpen((o) => !o)}
        onKeyDown={(e) => {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            setOpen((o) => !o);
          }
        }}
      >
        <span className="chev" aria-hidden>
          ▸
        </span>
        <span className="compact-who" onClick={(e) => e.stopPropagation()}>
          {label} <RoleBadge role={role} />
          {link}
        </span>
        {!open && <span className="compact-preview">{preview}</span>}
      </div>
      {open && (
        <div className="compact-full">
          <Markdown text={text} />
        </div>
      )}
    </div>
  );
}

export function MessageView({ message, results, titles, roles, onOpenThread, onInspect, inspected }: MessageProps) {
  if (isToolResults(message)) return null;
  if (message.goal_note) return <GoalNoteView message={message} />;
  const from = message.from_thread;
  if (from && (from.kind === "subthread_result" || from.kind === "ask")) {
    return (
      <CompactInbound
        label={INBOUND_LABELS[from.kind]}
        role={roles?.get(from.id)}
        link={<ThreadLink id={from.id} title={titles.get(from.id) ?? from.title} onOpen={onOpenThread} />}
        kind={from.kind}
        text={message.parts.map((p) => (p.type === "text" ? p.text : "")).join("")}
      />
    );
  }
  if (from) {
    return (
      <div className={`msg inbound ${from.kind}`}>
        <div className="msg-meta">
          {INBOUND_LABELS[from.kind] ?? "From"} <RoleBadge role={roles?.get(from.id)} />
          <ThreadLink id={from.id} title={titles.get(from.id) ?? from.title} onOpen={onOpenThread} />
        </div>
        <InboundText
          text={message.parts.map((p) => (p.type === "text" ? p.text : "")).join("")}
          collapsible={from.kind === "subthread_result" || from.kind === "ask"}
        />
      </div>
    );
  }
  const isUser = message.role === "user";
  return (
    <div
      className={`msg ${message.role} ${message.error ? "failed" : ""} ${message.skill ? "has-skill" : ""} ${inspected ? "inspected" : ""}`}
    >
      {!isUser && (
        <div className="msg-meta">
          {message.model}
          {message.usage && (
            <span className="muted">
              {" "}
              · {message.usage.input_tokens.toLocaleString()} in / {message.usage.output_tokens.toLocaleString()} out
            </span>
          )}
          {message.stop_reason === "max_tokens" && <span className="muted"> · hit max tokens</span>}
          {message.trace && <span className="muted"> · {(message.trace.duration_ms / 1000).toFixed(1)} s</span>}
          {onInspect && (
            <button className="link inspect-link" onClick={() => onInspect(message.id)} title="Inspect this model call">
              Inspect
            </button>
          )}
        </div>
      )}
      {message.parts.map((p, i) =>
        p.type === "thinking" ? (
          <ThinkingBlock key={i} text={p.text} />
        ) : p.type === "tool_call" ? (
          <ToolCallView key={i} call={p} result={results.get(p.id)} titles={titles} onOpenThread={onOpenThread} />
        ) : p.type === "tool_result" ? null : isUser ? (
          <UserText key={i} text={p.text} skill={message.skill?.name} />
        ) : (
          <Markdown key={i} text={p.text} />
        ),
      )}
      {message.skill && <div className="skill-ran">Ran the {message.skill.name} skill</div>}
      {message.error && <div className="msg-error">{message.error}</div>}
    </div>
  );
}

/** A user message; the slash command that ran a skill is shown as a chip. */
function UserText({ text, skill }: { text: string; skill?: string }) {
  const cmd = skill ? parseCommand(text) : null;
  if (!cmd || cmd.name !== skill) return <div className="user-text">{text}</div>;
  return (
    <div className="user-text">
      <span className="skill-chip">/{cmd.name}</span>
      {cmd.rest}
    </div>
  );
}

const GOAL_NOTE_LABELS = {
  continue: "Goal check: not met yet",
  budget: "Goal check: out of turns",
  resume: "Goal resumed",
} as const;

/** A message the harness added to keep a goal going: one line, opens to the full text. */
function GoalNoteView({ message }: { message: Message }) {
  const [open, setOpen] = useState(false);
  const text = message.parts.map((p) => (p.type === "text" ? p.text : "")).join("");
  const kind = message.goal_note!.kind;
  // The evaluator's reason is the first paragraph, after the label.
  const reason = text.split("\n")[0].replace(/^Goal check[^:]*:\s*(not met yet\.)?\s*/, "");
  return (
    <div className={`goal-note ${kind}`}>
      <button className="goal-note-head" onClick={() => setOpen((o) => !o)} aria-expanded={open}>
        <span className="goal-mark" aria-hidden>
          ◎
        </span>
        <strong>{GOAL_NOTE_LABELS[kind]}</strong>
        {kind !== "resume" && <span className="goal-note-reason">{reason}</span>}
        <span className="muted small">{open ? "▾" : "▸"}</span>
      </button>
      {open && <div className="goal-note-body">{text}</div>}
    </div>
  );
}
