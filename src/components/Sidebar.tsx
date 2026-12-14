import { useState } from "react";
import type { ThreadSummary } from "../types";

interface Props {
  threads: ThreadSummary[];
  activeId: string | null;
  busy: Set<string>;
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

  const commit = (id: string) => {
    p.onRename(id, draft);
    setEditing(null);
  };

  return (
    <aside className="sidebar">
      <div className="sidebar-head">
        <span className="brand">Simple Harness</span>
        <button className="primary" onClick={p.onNew} title="New thread">
          + New
        </button>
      </div>
      <nav className="thread-list">
        {p.threads.length === 0 && <p className="muted pad">No threads yet.</p>}
        {p.threads.map((t) => (
          <div
            key={t.id}
            className={`thread-item ${t.id === p.activeId ? "active" : ""}`}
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
                  {p.busy.has(t.id) && <span className="dot" title="Generating" />}
                  {t.title}
                </div>
                <div className="thread-meta">
                  {ago(t.updated_at)} · {t.message_count} msg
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
                      if (confirm(`Delete "${t.title}"?`)) p.onDelete(t.id);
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
