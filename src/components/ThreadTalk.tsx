import { useEffect, useRef, useState } from "react";
import type { LogEntry, Thread, ThreadSummary } from "../types";
import { RoleBadge } from "./RoleBadge";

const VERBS: Record<LogEntry["kind"], string> = {
  post: "posted",
  spawned: "started a sub-thread",
  result: "reported back",
  ask: "asked the orchestrator",
  status: "set its status",
};

/**
 * The Inspector's "Between threads" tab: the shared log of this thread's
 * family, the orchestrator and its sub-threads. It is the agents talking to
 * each other, not the user's chat with Claude.
 */
export function ThreadTalk({
  thread,
  threads,
  log,
  onOpenThread,
}: {
  thread: Thread;
  threads: ThreadSummary[];
  log: LogEntry[];
  onOpenThread: (id: string) => void;
}) {
  const primaryId = thread.parent_id ?? thread.id;
  const family = [
    ...threads.filter((t) => t.id === primaryId),
    ...threads
      .filter((t) => t.parent_id === primaryId)
      .sort((a, b) => (a.sub_number ?? 0) - (b.sub_number ?? 0)),
  ];
  const roles = new Map(threads.map((t) => [t.id, t.role]));
  // Follow new messages as they arrive, but open at the top so the
  // explanation is the first thing seen.
  const end = useRef<HTMLDivElement>(null);
  const seen = useRef(log.length);
  useEffect(() => {
    if (log.length > seen.current) end.current?.scrollIntoView({ block: "nearest" });
    seen.current = log.length;
  }, [log.length]);

  return (
    <div className="talk">
      <p className="talk-intro">
        <strong>Agent-to-agent conversation.</strong> What the threads in this family say to each other while they
        work: the orchestrator hands out tasks, sub-threads post progress, ask questions and report back. You don't
        see this in the chat; each thread reads it with its <code>read_log</code> tool.
      </p>

      {family.length > 1 && (
        <section className="insp-section">
          <h3>Who's talking</h3>
          <ul className="talk-family">
            {family.map((t) => (
              <li key={t.id} className={t.id === thread.id ? "here" : ""}>
                <RoleBadge role={t.role} />
                <button className="link thread-link" onClick={() => onOpenThread(t.id)}>
                  {t.title}
                </button>
                {t.id === thread.id && <span className="muted small"> (this thread)</span>}
              </li>
            ))}
          </ul>
        </section>
      )}

      <section className="insp-section">
        <h3>Messages{log.length ? ` (${log.length})` : ""}</h3>
        {log.length === 0 && (
          <p className="insp-hint">
            Nothing yet. When this thread starts sub-threads, they and the orchestrator write here as they work.
          </p>
        )}
        {log.map((e) => (
          <TalkEntry
            key={e.seq}
            entry={e}
            role={e.thread_role || roles.get(e.thread_id)}
            mine={e.thread_id === thread.id}
            onOpenThread={onOpenThread}
          />
        ))}
        <div ref={end} />
      </section>
    </div>
  );
}

function TalkEntry({
  entry: e,
  role,
  mine,
  onOpenThread,
}: {
  entry: LogEntry;
  role?: string;
  mine: boolean;
  onOpenThread: (id: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const long = e.text.length > 220;
  return (
    <div className={`talk-entry ${e.kind} ${mine ? "mine" : ""}`}>
      <div className="talk-head">
        <RoleBadge role={role} />
        <button className="link thread-link" onClick={() => onOpenThread(e.thread_id)} title={e.thread_title}>
          {e.thread_title}
        </button>
        <span className="talk-verb">{VERBS[e.kind]}</span>
        <span className="talk-time" title={new Date(e.at).toLocaleString()}>
          #{e.seq} · {new Date(e.at).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" })}
        </span>
      </div>
      <div className={`talk-text ${long && !open ? "collapsed" : ""}`}>{e.text}</div>
      {long && (
        <button className="link small" onClick={() => setOpen((o) => !o)}>
          {open ? "Show less" : "Show all"}
        </button>
      )}
    </div>
  );
}
