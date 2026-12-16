import { memo, useState } from "react";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { isToolResults, type InboundKind, type Message, type Part } from "../types";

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
  const status = !result ? "running" : result.is_error ? "error" : "ok";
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
        <button className="link tool-toggle" onClick={() => setOpen((o) => !o)}>
          {open ? "Hide details" : "Details"}
        </button>
      </div>
      {message && <div className="tool-message">{message}</div>}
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
        <InboundText
          text={message.parts.map((p) => (p.type === "text" ? p.text : "")).join("")}
          collapsible={from.kind === "subthread_result" || from.kind === "ask"}
        />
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
