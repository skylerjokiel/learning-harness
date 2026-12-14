import { memo, useState } from "react";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import type { Message } from "../types";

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

export function MessageView({ message }: { message: Message }) {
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
        ) : isUser ? (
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
