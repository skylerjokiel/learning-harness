import { useEffect, useMemo, useRef, useState } from "react";
import { api } from "../api";
import type { SearchHit, ThreadSummary } from "../types";
import { RoleBadge } from "./RoleBadge";

interface Props {
  threads: ThreadSummary[];
  /** Open a thread; with a message id, jump to that message and find `query` in it. */
  onPick: (threadId: string, query: string, messageId?: string) => void;
  onClose: () => void;
}

/** Marks every case-insensitive occurrence of `query` in `text`. */
export function Highlighted({ text, query }: { text: string; query: string }) {
  const q = query.trim().toLowerCase();
  if (!q) return <>{text}</>;
  const out: React.ReactNode[] = [];
  const lower = text.toLowerCase();
  let i = 0;
  while (i < text.length) {
    const at = lower.indexOf(q, i);
    if (at < 0) break;
    if (at > i) out.push(text.slice(i, at));
    out.push(<mark key={at}>{text.slice(at, at + q.length)}</mark>);
    i = at + q.length;
  }
  out.push(text.slice(i));
  return <>{out}</>;
}

/** Global search (Cmd/Ctrl+K): thread titles and message text in every thread. */
export function SearchPalette({ threads, onPick, onClose }: Props) {
  const [query, setQuery] = useState("");
  const [hits, setHits] = useState<SearchHit[] | null>(null);
  const [sel, setSel] = useState(0);
  const list = useRef<HTMLDivElement>(null);

  // Search as the user types, a moment after they stop.
  useEffect(() => {
    if (!query.trim()) {
      setHits(null);
      return;
    }
    let stale = false;
    const t = setTimeout(() => {
      api
        .searchThreads(query, 50)
        .then((h) => !stale && setHits(h))
        .catch(() => !stale && setHits([]));
    }, 120);
    return () => {
      stale = true;
      clearTimeout(t);
    };
  }, [query]);

  // With no query, list recent threads so the palette doubles as a switcher.
  type Row = { threadId: string; title: string; role: string; snippet?: string; messageId?: string; who?: string };
  const rows: Row[] = useMemo(
    () =>
      hits
        ? hits.map((h) => ({
            threadId: h.thread_id,
            title: h.thread_title,
            role: h.role,
            snippet: h.message_id ? h.snippet : undefined,
            messageId: h.message_id,
            who: h.message_role === "user" ? "You" : h.message_role === "assistant" ? "Claude" : undefined,
          }))
        : threads.slice(0, 8).map((t) => ({ threadId: t.id, title: t.title, role: t.role })),
    [hits, threads],
  );
  useEffect(() => setSel(0), [rows]);
  useEffect(() => {
    list.current?.querySelector(".search-row.sel")?.scrollIntoView({ block: "nearest" });
  }, [sel]);

  const pick = (r: Row | undefined) => r && onPick(r.threadId, query.trim(), r.messageId);

  return (
    <div className="overlay palette-overlay" onMouseDown={onClose}>
      <div className="palette" role="dialog" aria-label="Search threads" onMouseDown={(e) => e.stopPropagation()}>
        <input
          autoFocus
          className="palette-input"
          placeholder="Search every thread…"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "ArrowDown") {
              e.preventDefault();
              setSel((s) => Math.min(s + 1, rows.length - 1));
            } else if (e.key === "ArrowUp") {
              e.preventDefault();
              setSel((s) => Math.max(s - 1, 0));
            } else if (e.key === "Enter") {
              e.preventDefault();
              pick(rows[sel]);
            } else if (e.key === "Escape") {
              e.preventDefault();
              onClose();
            }
          }}
        />
        <div className="palette-list" ref={list}>
          {!hits && rows.length > 0 && <div className="palette-section">Recent threads</div>}
          {hits && hits.length === 0 && <p className="muted pad">Nothing matches “{query.trim()}”.</p>}
          {rows.map((r, i) => (
            <div
              key={`${r.threadId}:${r.messageId ?? "title"}`}
              className={`search-row ${i === sel ? "sel" : ""}`}
              onMouseMove={() => setSel(i)}
              onClick={() => pick(r)}
            >
              <div className="search-row-title">
                <RoleBadge role={r.role} />
                <span className="search-title-text">
                  <Highlighted text={r.title} query={hits ? query : ""} />
                </span>
              </div>
              {r.snippet && (
                <div className="search-snippet">
                  {r.who && <span className="search-who">{r.who}:</span>} <Highlighted text={r.snippet} query={query} />
                </div>
              )}
            </div>
          ))}
        </div>
        <div className="palette-foot muted small">
          <span>
            <kbd>↑</kbd> <kbd>↓</kbd> to move
          </span>
          <span>
            <kbd>Enter</kbd> to open
          </span>
          <span>
            <kbd>Esc</kbd> to close
          </span>
        </div>
      </div>
    </div>
  );
}
