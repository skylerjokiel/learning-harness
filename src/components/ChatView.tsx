import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { RoleBadge } from "./RoleBadge";
import {
  isAllowed,
  mcpName,
  type ApprovalDecision,
  type ApprovalRequest,
  type GoalAction,
  type LogEntry,
  type Part,
  type ProviderStatus,
  type Settings,
  type SkillInfo,
  type Thread,
  type ThreadSummary,
} from "../types";
import { MessageView, Markdown, ThinkingBlock } from "./MessageView";
import { Composer } from "./Composer";
import { Inspector, type InspectorTab } from "./Inspector";
import { FindBar, type FindRequest } from "./FindBar";
import { GoalPanel } from "./GoalPanel";

/** A reply that is still streaming. */
export interface LiveReply {
  messageId: string;
  model: string;
  text: string;
  thinking: string;
  notices: string[];
  /** The tool running right now, if any. */
  runningTool?: string;
}

interface Props {
  thread: Thread | null;
  threads: ThreadSummary[];
  /** The shared log of this thread's family. */
  log: LogEntry[];
  onOpenThread: (id: string) => void;
  providers: ProviderStatus[];
  settings: Settings | null;
  /** Skills the composer offers after a slash. */
  skills: SkillInfo[];
  live?: LiveReply;
  /** Tool calls in this thread waiting for the user. */
  approvals: ApprovalRequest[];
  onResolveApproval: (callId: string, decision: ApprovalDecision) => void;
  onSend: (text: string) => Promise<boolean>;
  onStop: () => void;
  onModelChange: (provider: string, model: string) => void;
  onSystemPrompt: (prompt: string | null) => void;
  /** Pause, resume or clear the thread's goal. */
  onGoalAction: (action: GoalAction) => void;
  /** Find in this thread (Cmd/Ctrl+F); null when the find bar is closed. */
  find: FindRequest | null;
  onCloseFind: () => void;
}

export function ChatView({
  thread,
  threads,
  log,
  onOpenThread,
  providers,
  settings,
  skills,
  live,
  approvals,
  onResolveApproval,
  onSend,
  onStop,
  onModelChange,
  onSystemPrompt,
  onGoalAction,
  find,
  onCloseFind,
}: Props) {
  const scroller = useRef<HTMLDivElement>(null);

  // Tool results are shown with the call they answer, not as messages.
  const results = useMemo(() => {
    const map = new Map<string, Extract<Part, { type: "tool_result" }>>();
    for (const m of thread?.messages ?? [])
      for (const p of m.parts) if (p.type === "tool_result") map.set(p.tool_call_id, p);
    return map;
  }, [thread?.messages]);
  const titles = useMemo(() => new Map(threads.map((t) => [t.id, t.title])), [threads]);
  const roles = useMemo(() => new Map(threads.map((t) => [t.id, t.role])), [threads]);
  const subCount = threads.filter((t) => t.parent_id === thread?.id).length;
  const status = threads.find((t) => t.id === thread?.id)?.status;
  const [showSystem, setShowSystem] = useState(false);
  const [showTools, setShowTools] = useState(false);
  const [inspect, setInspect] = useState<InspectorTab | null>(null);
  const [focusId, setFocusId] = useState<string | null>(null);
  const [systemDraft, setSystemDraft] = useState("");

  useEffect(() => {
    setSystemDraft(thread?.system_prompt ?? "");
    setShowSystem(false);
    setFocusId(null);
  }, [thread?.id]);

  // Keep pinned to the bottom while content grows, unless the user scrolled up.
  const pinned = useRef(true);
  const unpin = useCallback(() => {
    pinned.current = false;
  }, []);
  useEffect(() => {
    const el = scroller.current;
    if (el && pinned.current) el.scrollTop = el.scrollHeight;
  });

  if (!thread) {
    return (
      <div className="chat empty">
        <div className="welcome">
          <h1>Learning Harness</h1>
          <p className="muted">Start a thread to chat with Claude.</p>
        </div>
        <Composer busy={false} skills={skills} onSend={onSend} onStop={onStop} />
      </div>
    );
  }

  const modelValue = `${thread.provider}::${thread.model}`;
  const talkLink = log.length > 0 && (
    <>
      <button
        className="link"
        onClick={() => setInspect("threads")}
        title="Open what this thread's orchestrator and sub-threads say to each other"
      >
        {log.length} message{log.length > 1 ? "s" : ""} between threads
      </button>
      {" · "}
    </>
  );

  const inspectMessage = (id: string) => {
    setFocusId(id);
    setInspect("request");
  };

  return (
    <div className="chat-wrap">
      <div className="chat">
        <header className="chat-head">
          <div className="chat-title">
            <div className="chat-title-row">
              <RoleBadge role={roles.get(thread.id)} />
              <h2 title={thread.title}>{thread.title}</h2>
            </div>
            {thread.parent_id ? (
              <div className="chat-sub">
                {talkLink}
                Works for the orchestrator{" "}
                <button className="link thread-link" onClick={() => onOpenThread(thread.parent_id!)}>
                  {titles.get(thread.parent_id) ?? "a deleted thread"}
                </button>
                {status && ` · ${status}`}
              </div>
            ) : (
              (status || subCount > 0 || log.length > 0) && (
                <div className="chat-sub">
                  {talkLink}
                  {[subCount > 0 && `Runs ${subCount} sub-thread${subCount > 1 ? "s" : ""}`, status]
                    .filter(Boolean)
                    .join(" · ")}
                </div>
              )
            )}
          </div>
          <div className="chat-controls">
            <button
              className={`ghost ${inspect ? "on" : ""}`}
              onClick={() => setInspect((s) => (s ? null : "thread"))}
              title="See how the harness and the model worked through this thread"
            >
              Inspect
            </button>
            <button
              className={`ghost ${showTools ? "on" : ""}`}
              onClick={() => setShowTools((s) => !s)}
              title="The tools this thread offers its model"
            >
              Tools{thread.tool_set ? ` (${thread.tool_set.tools.length})` : ""}
            </button>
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

        {thread.goal && (
          <GoalPanel
            goal={thread.goal}
            titles={titles}
            roles={roles}
            onOpenThread={onOpenThread}
            onAction={onGoalAction}
          />
        )}

        {showTools && <ToolsPanel thread={thread} />}

        {find && (
          <FindBar
            container={scroller}
            request={find}
            onClose={onCloseFind}
            onScrollAway={unpin}
          />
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
            <div key={m.id} data-msg-id={m.id} className="msg-anchor">
            <MessageView
              message={m}
              results={results}
              titles={titles}
              roles={roles}
              onOpenThread={onOpenThread}
              onInspect={inspectMessage}
              inspected={!!inspect && m.id === focusId}
            />
            </div>
          ))}
          {live && (
            <div className="msg assistant">
              <div className="msg-meta">{live.model}</div>
              {live.notices.map((n, i) => (
                <div key={i} className="notice">
                  {n}
                </div>
              ))}
              {live.thinking && (
                <ThinkingBlock text={live.thinking} live={!live.text && !live.runningTool && !approvals.length} />
              )}
              {live.text ? (
                <Markdown text={live.text} />
              ) : (
                !live.thinking && !live.runningTool && !approvals.length && <div className="typing">●●●</div>
              )}
              {live.runningTool && !approvals.length && (
                <div className="tool-running">
                  <span className="dot" /> Running <ToolName name={live.runningTool} />…
                </div>
              )}
            </div>
          )}
          {approvals.map((a) => (
            <ApprovalCard key={a.call_id} request={a} onResolve={onResolveApproval} />
          ))}
        </div>

        <Composer busy={!!live} skills={skills} onSend={onSend} onStop={onStop} />
      </div>
      {inspect && (
        <Inspector
          thread={thread}
          providers={providers}
          live={live}
          tab={inspect}
          onTab={setInspect}
          threads={threads}
          log={log}
          onOpenThread={onOpenThread}
          focusId={focusId}
          onFocus={setFocusId}
          onClose={() => setInspect(null)}
        />
      )}
    </div>
  );
}

/** A tool's name for people: "server · tool" for MCP tools. */
export function ToolName({ name }: { name: string }) {
  const m = mcpName(name);
  if (!m) return <strong>{name}</strong>;
  return (
    <strong>
      <span className="mcp-badge">MCP</span>
      {m.server} · {m.tool}
    </strong>
  );
}

/** A tool call that waits for the user's go-ahead. */
function ApprovalCard({
  request,
  onResolve,
}: {
  request: ApprovalRequest;
  onResolve: (callId: string, decision: ApprovalDecision) => void;
}) {
  const args = Object.entries(request.input);
  return (
    <div className="approval" role="group" aria-label="Allow this tool call?">
      <div className="approval-head">
        Allow <ToolName name={request.tool} />?
        {request.read_only && <span className="badge">read-only</span>}
      </div>
      <p className="muted small">
        The model wants to run <code>{request.server_tool}</code> on the MCP server <code>{request.server}</code>
        {args.length ? " with:" : " with no arguments."}
      </p>
      {args.length > 0 && <pre className="approval-input">{JSON.stringify(request.input, null, 2)}</pre>}
      <div className="row">
        <button className="primary" onClick={() => onResolve(request.call_id, "allow_once")}>
          Allow once
        </button>
        <button className="ghost" onClick={() => onResolve(request.call_id, "always_allow")}>
          Always allow {request.server_tool}
        </button>
        <button className="ghost danger" onClick={() => onResolve(request.call_id, "deny")}>
          Deny
        </button>
      </div>
    </div>
  );
}

/** The tools this thread offers its model, fixed at its first request. */
function ToolsPanel({ thread }: { thread: Thread }) {
  const set = thread.tool_set;
  if (!set)
    return (
      <div className="tools-panel">
        <p className="muted small">
          This thread picks its tools when you send the first message: the built-in tools plus the tools of every MCP
          server turned on in Settings. They then stay the same for the whole thread.
        </p>
      </div>
    );
  const mcp = new Map((set.mcp ?? []).map((t) => [t.name, t]));
  const builtin = set.tools.filter((t) => !mcp.has(t.name));
  const servers = [...new Set((set.mcp ?? []).map((t) => t.server))];
  return (
    <div className="tools-panel">
      <p className="muted small">
        Fixed when this thread started, so every request sends the same list. Changes in Settings apply to new
        threads.
      </p>
      <div className="tools-group">
        <div className="tools-group-name">Built in</div>
        {builtin.map((t) => (
          <div key={t.name} className="tools-row" title={t.description}>
            <code>{t.name}</code>
            <span className="muted">{t.description.split(". ")[0]}</span>
          </div>
        ))}
      </div>
      {servers.map((server) => (
        <div key={server} className="tools-group">
          <div className="tools-group-name">
            <span className="mcp-badge">MCP</span>
            {server}
          </div>
          {(set.mcp ?? [])
            .filter((t) => t.server === server)
            .map((t) => {
              const spec = set.tools.find((x) => x.name === t.name);
              return (
                <div key={t.name} className="tools-row" title={spec?.description}>
                  <code>{t.tool}</code>
                  {t.read_only && <span className="badge">read-only</span>}
                  <span className="muted">{spec?.description.replace(/^\[MCP server "[^"]*"\] /, "").split(". ")[0]}</span>
                </div>
              );
            })}
        </div>
      ))}
    </div>
  );
}
