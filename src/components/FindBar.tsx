import { useEffect, useLayoutEffect, useRef, useState, type RefObject } from "react";
import { keyLabel } from "../shortcuts";

/** What to find when the bar opens. A new `nonce` re-applies it. */
export interface FindRequest {
  query: string;
  /** Jump to the first match inside this message. */
  messageId?: string;
  nonce: number;
}

interface Props {
  /** The element whose text is searched (the thread's messages). */
  container: RefObject<HTMLElement | null>;
  request: FindRequest;
  onClose: () => void;
  /** Called before scrolling to a match, so the view stops following new text. */
  onScrollAway: () => void;
}

// The CSS Custom Highlight API paints matches without touching the DOM that
// React owns. Where it's missing, only the current match is shown, by
// outlining the block around it.
type HighlightRegistry = Map<string, unknown>;
const highlights: HighlightRegistry | undefined = (globalThis as { CSS?: { highlights?: HighlightRegistry } }).CSS
  ?.highlights;
const HighlightCtor = (globalThis as { Highlight?: new (...r: Range[]) => unknown }).Highlight;

function clearHighlights() {
  highlights?.delete("find");
  highlights?.delete("find-current");
}

/** Every case-insensitive match of `query` in the visible text under `root`. */
function findRanges(root: HTMLElement, query: string): Range[] {
  const q = query.toLowerCase();
  if (!q) return [];
  const ranges: Range[] = [];
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const text = node.textContent!.toLowerCase();
    for (let at = text.indexOf(q); at >= 0; at = text.indexOf(q, at + q.length)) {
      const r = document.createRange();
      r.setStart(node, at);
      r.setEnd(node, at + q.length);
      ranges.push(r);
    }
  }
  return ranges;
}

/** Find in the current thread (Cmd/Ctrl+F). */
export function FindBar({ container, request, onClose, onScrollAway }: Props) {
  const [query, setQuery] = useState(request.query);
  const [ranges, setRanges] = useState<Range[]>([]);
  const [index, setIndex] = useState(0);
  const input = useRef<HTMLInputElement>(null);
  /** A message to jump to once its text is on screen. */
  const target = useRef<string | undefined>(request.messageId);
  const outlined = useRef<Element | null>(null);
  /** The match last scrolled to. */
  const lastShown = useRef<{ query: string; index: number } | null>(null);

  // A new request (Cmd+F again, or a pick in global search).
  useEffect(() => {
    setQuery(request.query);
    target.current = request.messageId;
    lastShown.current = null;
    input.current?.focus();
    input.current?.select();
  }, [request.nonce]); // eslint-disable-line react-hooks/exhaustive-deps

  // Find matches now and whenever the thread's text changes (streaming replies).
  useEffect(() => {
    const root = container.current;
    if (!root) return;
    let frame = 0;
    const run = () => {
      frame = 0;
      setRanges(findRanges(root, query.trim()));
    };
    run();
    const obs = new MutationObserver(() => {
      if (!frame) frame = requestAnimationFrame(run);
    });
    obs.observe(root, { subtree: true, childList: true, characterData: true });
    return () => {
      obs.disconnect();
      if (frame) cancelAnimationFrame(frame);
    };
  }, [container, query]);

  // A new query starts from the newest match: the bottom of the thread.
  useEffect(() => {
    setIndex(-1);
  }, [query]);

  // Keep the index in range, honour a pending jump, then paint and scroll.
  useLayoutEffect(() => {
    if (!ranges.length) {
      clearHighlights();
      return;
    }
    let i = index;
    if (target.current) {
      const msg = container.current?.querySelector(`[data-msg-id="${CSS.escape(target.current)}"]`);
      const hit = msg ? ranges.findIndex((r) => msg.contains(r.startContainer)) : -1;
      if (hit >= 0) {
        target.current = undefined;
        i = hit;
      }
    }
    if (i < 0 || i >= ranges.length) i = ranges.length - 1;
    if (i !== index) {
      setIndex(i);
      return;
    }
    if (highlights && HighlightCtor) {
      highlights.set("find", new HighlightCtor(...ranges));
      highlights.set("find-current", new HighlightCtor(ranges[i]));
    }
    outlined.current?.classList.remove("find-current-block");
    const el = ranges[i].startContainer.parentElement;
    if (el && !highlights) {
      el.classList.add("find-current-block");
      outlined.current = el;
    }
  }, [ranges, index, container]);

  // Scroll only when the user moves between matches or the query changes,
  // not on every streamed token.
  useEffect(() => {
    const r = ranges[index];
    if (!r) return;
    const prev = lastShown.current;
    if (prev && prev.query === query && prev.index === index) return;
    lastShown.current = { query, index };
    const scroller = container.current;
    if (!scroller) return;
    onScrollAway();
    const box = r.getBoundingClientRect();
    const view = scroller.getBoundingClientRect();
    if (box.top < view.top + 40 || box.bottom > view.bottom - 40)
      scroller.scrollTop += box.top - view.top - view.height / 3;
  }, [ranges, index, query, container, onScrollAway]);

  useEffect(
    () => () => {
      clearHighlights();
      outlined.current?.classList.remove("find-current-block");
    },
    [],
  );

  const step = (d: number) => ranges.length && setIndex((i) => (i + d + ranges.length) % ranges.length);

  return (
    <div className="find-bar" role="search">
      <input
        ref={input}
        autoFocus
        placeholder="Find in thread"
        value={query}
        onChange={(e) => setQuery(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter") {
            e.preventDefault();
            step(e.shiftKey ? -1 : 1);
          } else if (e.key === "Escape") {
            e.preventDefault();
            onClose();
          }
        }}
      />
      <span className="find-count muted small">
        {query.trim() ? (ranges.length ? `${index + 1} of ${ranges.length}` : "No matches") : ""}
      </span>
      <button className="icon" title="Previous match (Shift+Enter)" disabled={!ranges.length} onClick={() => step(-1)}>
        ↑
      </button>
      <button className="icon" title="Next match (Enter)" disabled={!ranges.length} onClick={() => step(1)}>
        ↓
      </button>
      <button className="icon" title={`Close (Esc) · ${keyLabel("f")} to find again`} onClick={onClose}>
        ✕
      </button>
    </div>
  );
}
