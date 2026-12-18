import { useEffect, useState } from "react";
import type { GoalStatus, ThreadSummary } from "../types";
import { RoleBadge } from "./RoleBadge";
import { keyLabel } from "../shortcuts";

interface Props {
  threads: ThreadSummary[];
  activeId: string | null;
  busy: Set<string>;
  /** Threads with a tool call waiting for the user. */
  waiting: Set<string>;
  isMock: boolean;
  onSelect: (id: string) => void;
  onNew: () => void;
  onSearch: () => void;
  onDelete: (id: string) => void;
  onRename: (id: string, title: string) => void;
  onSettings: () => void;
}

const EXPANDED_KEY = "sidebar.expanded";

/** "▸ 2 sub-threads": shows or hides an orchestrator's sub-threads. */
function SubToggle({
  open,
  subs,
  busy,
  waiting,
  onToggle,
}: {
  open: boolean;
  subs: ThreadSummary[];
  busy: Set<string>;
  waiting: Set<string>;
  onToggle: () => void;
}) {
  const n = subs.length;
  const working = subs.filter((s) => busy.has(s.id)).length;
  const asking = subs.some((s) => waiting.has(s.id));
  return (
    <button
      className={`sub-toggle ${open ? "open" : ""}`}
      aria-expanded={open}
      title={open ? "Hide sub-threads" : "Show sub-threads"}
      onClick={(e) => {
        e.stopPropagation();
        onToggle();
      }}
    >
      <span className="chev" aria-hidden>
        ▸
      </span>
      {n} sub-thread{n > 1 ? "s" : ""}
      {!open && asking && <span className="dot waiting" title="A sub-thread is waiting for you" />}
      {!open && !asking && working > 0 && <span className="dot" title={`${working} working`} />}
    </button>
  );
}

function ago(iso: string): string {
  const s = (Date.now() - new Date(iso).getTime()) / 1000;
  if (s < 60) return "just now";
  if (s < 3600) return `${Math.floor(s / 60)}m ago`;
  if (s < 86400) return `${Math.floor(s / 3600)}h ago`;
  return new Date(iso).toLocaleDateString();
}

export function Sidebar(p: Props) {
  const [editing, setEditing] = useState<string | null>(null);
  const [draft, setDraft] = useState("");

  // Orchestrators whose sub-threads are shown. Collapsed by default;
  // remembered across launches.
  const [expanded, setExpanded] = useState<Set<string>>(() => {
    try {
      return new Set(JSON.parse(localStorage.getItem(EXPANDED_KEY) ?? "[]"));
    } catch {
      return new Set();
    }
  });
  const toggle = (id: string) =>
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      localStorage.setItem(EXPANDED_KEY, JSON.stringify([...next]));
      return next;
    });

  // Opening a sub-thread (from a link, say) expands its orchestrator.
  const activeParent = p.threads.find((t) => t.id === p.activeId)?.parent_id;
  useEffect(() => {
    if (activeParent && !expanded.has(activeParent)) toggle(activeParent);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activeParent]);

  // Orchestrators in order, each followed by its sub-threads when expanded.
  const subsOf = new Map<string, ThreadSummary[]>();
  for (const t of p.threads)
    if (t.parent_id) subsOf.set(t.parent_id, [...(subsOf.get(t.parent_id) ?? []), t]);
  for (const list of subsOf.values()) list.sort((a, b) => (a.sub_number ?? 0) - (b.sub_number ?? 0));
  const subCount = new Map([...subsOf].map(([id, list]) => [id, list.length]));
  const ordered = p.threads
    .filter((t) => !t.parent_id)
    .flatMap((t) => [
      { t, sub: false },
      ...(expanded.has(t.id) ? (subsOf.get(t.id) ?? []) : []).map((s) => ({ t: s, sub: true })),
    ]);

  const commit = (id: string) => {
    p.onRename(id, draft);
    setEditing(null);
  };

  return (
    <aside className="sidebar">
      <div className="sidebar-head">
        <span className="brand">Learning Harness</span>
        <button className="primary" onClick={p.onNew} title={`New orchestrator thread (${keyLabel("n")})`}>
          + New
        </button>
      </div>
      <button className="search-launch" onClick={p.onSearch} title="Search every thread">
        <span>Search</span>
        <kbd>{keyLabel("k")}</kbd>
      </button>
      <nav className="thread-list">
        {p.threads.length === 0 && <p className="muted pad">No threads yet.</p>}
        {ordered.map(({ t, sub }) => (
          <div
            key={t.id}
            className={`thread-item ${sub ? "sub" : ""} ${t.id === p.activeId ? "active" : ""}`}
            onClick={() => p.onSelect(t.id)}
          >
            {editing === t.id ? (
              <input
                autoFocus
                className="rename"
                value={draft}
                onChange={(e) => setDraft(e.target.value)}
                onClick={(e) => e.stopPropagation()}
                onBlur={() => commit(t.id)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") commit(t.id);
                  if (e.key === "Escape") setEditing(null);
                }}
              />
            ) : (
              <>
                <div className="thread-title">
                  {p.waiting.has(t.id) ? (
                    <span className="dot waiting" title="Waiting for you to allow a tool" />
                  ) : (
                    p.busy.has(t.id) && <span className="dot" title="Working" />
                  )}
                  {sub && (
                    <span className="sub-mark" aria-hidden>
                      ↳
                    </span>
                  )}
                  {t.title}
                </div>
                <div className="thread-meta">
                  <RoleBadge role={t.role} />
                  {t.goal_status && (
                    <span
                      className={`goal-mark sidebar ${t.goal_status}`}
                      title={GOAL_TITLES[t.goal_status]}
                      aria-label={GOAL_TITLES[t.goal_status]}
                    >
                      {t.goal_status === "met" ? "✓ Goal" : "◎ Goal"}
                    </span>
                  )}
                  {t.status ? (
                    <span className="thread-status" title={t.status}>
                      {t.status}
                    </span>
                  ) : (
                    <span>
                      {ago(t.updated_at)} · {t.message_count} msg
                    </span>
                  )}
                </div>
                {!sub && subCount.get(t.id) ? (
                  <SubToggle
                    open={expanded.has(t.id)}
                    subs={subsOf.get(t.id)!}
                    busy={p.busy}
                    waiting={p.waiting}
                    onToggle={() => toggle(t.id)}
                  />
                ) : null}
                <div className="thread-actions">
                  <button
                    className="icon"
                    title="Rename"
                    onClick={(e) => {
                      e.stopPropagation();
                      setDraft(t.title);
                      setEditing(t.id);
                    }}
                  >
                    ✎
                  </button>
                  <button
                    className="icon"
                    title="Delete"
                    onClick={(e) => {
                      e.stopPropagation();
                      const n = subCount.get(t.id) ?? 0;
                      const extra = n ? ` and its ${n} sub-thread${n > 1 ? "s" : ""}` : "";
                      if (confirm(`Delete "${t.title}"${extra}?`)) p.onDelete(t.id);
                    }}
                  >
                    ✕
                  </button>
                </div>
              </>
            )}
          </div>
        ))}
      </nav>
      <div className="sidebar-foot">
        {p.isMock && <span className="tag">browser mock</span>}
        <button className="link" onClick={p.onSettings}>
          Settings
        </button>
      </div>
    </aside>
  );
}

const GOAL_TITLES: Record<GoalStatus, string> = {
  active: "Working toward a goal",
  paused: "Goal paused",
  met: "Goal met",
  impossible: "Goal can't be met",
  budget_limited: "Goal ran out of turns",
};
