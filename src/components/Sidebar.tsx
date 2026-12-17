import { useState } from "react";
import type { ThreadSummary } from "../types";
import { RoleBadge } from "./RoleBadge";

interface Props {
  threads: ThreadSummary[];
  activeId: string | null;
  busy: Set<string>;
  /** Threads with a tool call waiting for the user. */
  waiting: Set<string>;
  isMock: boolean;
  onSelect: (id: string) => void;
  onNew: () => void;
  onDelete: (id: string) => void;
  onRename: (id: string, title: string) => void;
  onSettings: () => void;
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

  // Primaries in order, each followed by its sub-threads.
  const subCount = new Map<string, number>();
  for (const t of p.threads) if (t.parent_id) subCount.set(t.parent_id, (subCount.get(t.parent_id) ?? 0) + 1);
  const ordered = p.threads
    .filter((t) => !t.parent_id)
    .flatMap((t) => [
      { t, sub: false },
      ...p.threads.filter((s) => s.parent_id === t.id).map((s) => ({ t: s, sub: true })),
    ]);

  const commit = (id: string) => {
    p.onRename(id, draft);
    setEditing(null);
  };

  return (
    <aside className="sidebar">
      <div className="sidebar-head">
        <span className="brand">Learning Harness</span>
        <button className="primary" onClick={p.onNew} title="New thread">
          + New
        </button>
      </div>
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
                  {t.status ? (
                    <span className="thread-status" title={t.status}>
                      {t.status}
                    </span>
                  ) : (
                    <span>
                      {ago(t.updated_at)} · {t.message_count} msg
                      {!sub && subCount.get(t.id) ? ` · ${subCount.get(t.id)} sub` : ""}
                    </span>
                  )}
                </div>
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
