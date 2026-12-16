import { memo, useState } from "react";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { isToolResults, type InboundKind, type Message, type Part, type RouteDecision } from "../types";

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

/** "claude-opus-5-5" -> "Opus 5.5". */
export const shortModel = (id: string) => {
  const m = /^claude-([a-z]+)-(\d+)(?:-(\d+))?$/.exec(id);
  if (!m) return id;
  return `${m[1][0].toUpperCase()}${m[1].slice(1)} ${m[2]}${m[3] ? `.${m[3]}` : ""}`;
};

const TIER_LABELS = { fast: "Fast", balanced: "Balanced", smart: "Smart" } as const;

/** What the decision model picked for a reply in an Auto thread, and why. */
export function RouteInfo({ route }: { route: RouteDecision }) {
  return (
    <div className="route-info">
      <span className={`route-chip tier-${route.tier}`} title={route.decided_by ? `Decided by ${route.decided_by}` : ""}>
        Auto → {TIER_LABELS[route.tier]} · {shortModel(route.model)} · {route.effort} effort
      </span>
      <span className="route-reason">
        {route.decided_by && route.decided_by !== route.model && !route.decided_by.startsWith("claude-") && (
          <>{route.decided_by.replace(/-\d{8}$/, "")} · </>
        )}
        {route.reason}
        {route.confidence !== undefined && <> Confidence {Math.round(route.confidence * 100)}%.</>}
        {route.wanted_model && (
          <>
            {" "}
            ({shortModel(route.wanted_model)} isn't allowed, so {shortModel(route.model)} ran.)
          </>
        )}
      </span>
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
  onOpenThread: (id: string) => void;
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
  decide: "Asked the decision model",
};

/** The decide tool's answer, if the result parses. */
const decision = (result?: ToolResult) => {
  if (!result || result.is_error) return null;
  try {
    const v = JSON.parse(result.content);
    return typeof v.choice === "string"
      ? (v as { choice: string; confidence?: string | number; reason?: string; model?: string; depth?: string })
      : null;
  } catch {
    return null;
  }
};

const INBOUND_LABELS: Record<InboundKind, string> = {
  message: "Message from",
  task: "Task from",
  subthread_result: "Result from sub-thread",
  ask: "Question from sub-thread",
};

/** The free-text argument worth showing for each tool. */
const shownText = (call: Extract<Part, { type: "tool_call" }>) => {
  const i = call.input;
  const v = i.message ?? i.task ?? i.text ?? i.status ?? i.question;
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
  const status = !result ? "running" : result.is_error ? "error" : "ok";
  const answer = call.name === "decide" ? decision(result) : null;
  return (
    <div className={`tool ${status}`}>
      <div className="tool-head">
        <span className="tool-icon" aria-hidden>
          {status === "running" ? "…" : status === "error" ? "!" : "✓"}
        </span>
        <span>{TOOL_LABELS[call.name] ?? call.name}</span>
        {target && (
          <ThreadLink id={target} title={titles.get(target) ?? "a deleted thread"} onOpen={onOpenThread} />
        )}
        {spawnedTitle && <strong>{spawnedTitle}</strong>}
        {call.name === "decide" && (
          <span className="muted">({call.input.depth === "careful" ? "careful" : "quick"})</span>
        )}
        <button className="link tool-toggle" onClick={() => setOpen((o) => !o)}>
          {open ? "Hide details" : "Details"}
        </button>
      </div>
      {message && <div className="tool-message">{message}</div>}
      {answer && (
        <div className="tool-result decision">
          <strong>{answer.choice}</strong>
          {answer.confidence !== undefined && answer.confidence !== null && (
            <span className="muted">
              {" "}
              ·{" "}
              {typeof answer.confidence === "number"
                ? `${Math.round(answer.confidence * 100)}% confident`
                : `${answer.confidence} confidence`}
            </span>
          )}
          {answer.model && <span className="muted"> · {shortModel(answer.model)}</span>}
          {answer.reason && <div>{answer.reason}</div>}
        </div>
      )}
      {result && (result.is_error || ["send_to_primary", "spawn_subthread", "ask_primary"].includes(call.name)) && (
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

export function MessageView({ message, results, titles, onOpenThread }: MessageProps) {
  if (isToolResults(message)) return null;
  const from = message.from_thread;
  if (from) {
    return (
      <div className={`msg inbound ${from.kind}`}>
        <div className="msg-meta">
          {INBOUND_LABELS[from.kind] ?? "From"}{" "}
          <ThreadLink id={from.id} title={titles.get(from.id) ?? from.title} onOpen={onOpenThread} />
        </div>
        <div className="inbound-text">{message.parts.map((p) => (p.type === "text" ? p.text : "")).join("")}</div>
      </div>
    );
  }
  const isUser = message.role === "user";
  return (
    <div className={`msg ${message.role} ${message.error ? "failed" : ""}`}>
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
        </div>
      )}
      {!isUser && message.route && <RouteInfo route={message.route} />}
      {message.parts.map((p, i) =>
        p.type === "thinking" ? (
          <ThinkingBlock key={i} text={p.text} />
        ) : p.type === "tool_call" ? (
          <ToolCallView key={i} call={p} result={results.get(p.id)} titles={titles} onOpenThread={onOpenThread} />
        ) : p.type === "tool_result" ? null : isUser ? (
          <div key={i} className="user-text">
            {p.text}
          </div>
        ) : (
          <Markdown key={i} text={p.text} />
        ),
      )}
      {message.error && <div className="msg-error">{message.error}</div>}
    </div>
  );
}
