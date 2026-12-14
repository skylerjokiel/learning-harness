import { useEffect, useRef, useState } from "react";
import { isAllowed, type ProviderStatus, type Settings, type Thread } from "../types";
import { MessageView, Markdown, ThinkingBlock } from "./MessageView";
import { Composer } from "./Composer";

/** A reply that is still streaming. */
export interface LiveReply {
  messageId: string;
  model: string;
  text: string;
  thinking: string;
  notices: string[];
}

interface Props {
  thread: Thread | null;
  providers: ProviderStatus[];
  settings: Settings | null;
  live?: LiveReply;
  onSend: (text: string) => Promise<boolean>;
  onStop: () => void;
  onModelChange: (provider: string, model: string) => void;
  onSystemPrompt: (prompt: string | null) => void;
}

export function ChatView({ thread, providers, settings, live, onSend, onStop, onModelChange, onSystemPrompt }: Props) {
  const scroller = useRef<HTMLDivElement>(null);
  const [showSystem, setShowSystem] = useState(false);
  const [systemDraft, setSystemDraft] = useState("");

  useEffect(() => {
    setSystemDraft(thread?.system_prompt ?? "");
    setShowSystem(false);
  }, [thread?.id]);

  // Keep pinned to the bottom while content grows, unless the user scrolled up.
  const pinned = useRef(true);
  useEffect(() => {
    const el = scroller.current;
    if (el && pinned.current) el.scrollTop = el.scrollHeight;
  });

  if (!thread) {
    return (
      <div className="chat empty">
        <div className="welcome">
          <h1>Simple AI Harness</h1>
          <p className="muted">Start a thread to chat with Claude.</p>
        </div>
        <Composer busy={false} onSend={onSend} onStop={onStop} />
      </div>
    );
  }

  const modelValue = `${thread.provider}::${thread.model}`;

  return (
    <div className="chat">
      <header className="chat-head">
        <h2 title={thread.title}>{thread.title}</h2>
        <div className="chat-controls">
          <select
            value={modelValue}
            disabled={!!live}
            onChange={(e) => {
              const [p, m] = e.target.value.split("::");
              onModelChange(p, m);
            }}
          >
            {providers.map((p) => (
              <optgroup key={p.id} label={p.display_name}>
                {p.models.map((m) => (
                  <option key={m.id} value={`${p.id}::${m.id}`} disabled={!isAllowed(settings, m.id)}>
                    {m.display_name}
                    {isAllowed(settings, m.id) ? "" : " (not allowed)"}
                  </option>
                ))}
              </optgroup>
            ))}
            {!providers.some((p) => p.id === thread.provider && p.models.some((m) => m.id === thread.model)) && (
              <option value={modelValue}>{thread.model}</option>
            )}
          </select>
          <button
            className={`ghost ${thread.system_prompt ? "on" : ""}`}
            onClick={() => setShowSystem((s) => !s)}
            title="System prompt for this thread"
          >
            System prompt
          </button>
        </div>
      </header>

      {!isAllowed(settings, thread.model) && (
        <div className="banner warn">
          <span>
            This thread uses {thread.model}, which isn't in the allowed models. Pick an allowed model above to keep
            chatting.
          </span>
        </div>
      )}

      {showSystem && (
        <div className="system-editor">
          <textarea
            rows={4}
            placeholder="Instructions Claude should follow for this whole thread…"
            value={systemDraft}
            onChange={(e) => setSystemDraft(e.target.value)}
          />
          <div className="row end">
            <button className="ghost" onClick={() => setShowSystem(false)}>
              Cancel
            </button>
            <button
              className="primary"
              onClick={() => {
                onSystemPrompt(systemDraft.trim() || null);
                setShowSystem(false);
              }}
            >
              Save
            </button>
          </div>
        </div>
      )}

      <div
        className="messages"
        ref={scroller}
        onScroll={(e) => {
          const el = e.currentTarget;
          pinned.current = el.scrollHeight - el.scrollTop - el.clientHeight < 40;
        }}
      >
        {thread.messages.length === 0 && !live && <p className="muted center">Send a message to begin.</p>}
        {thread.messages.map((m) => (
          <MessageView key={m.id} message={m} />
        ))}
        {live && (
          <div className="msg assistant">
            <div className="msg-meta">{live.model}</div>
            {live.notices.map((n, i) => (
              <div key={i} className="notice">
                {n}
              </div>
            ))}
            {live.thinking && <ThinkingBlock text={live.thinking} live={!live.text} />}
            {live.text ? <Markdown text={live.text} /> : !live.thinking && <div className="typing">●●●</div>}
          </div>
        )}
      </div>

      <Composer busy={!!live} onSend={onSend} onStop={onStop} />
    </div>
  );
}
