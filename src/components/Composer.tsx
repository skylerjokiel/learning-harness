import { Fragment, useEffect, useMemo, useRef, useState } from "react";
import type { SkillInfo } from "../types";

interface Props {
  busy: boolean;
  skills: SkillInfo[];
  onSend: (text: string) => Promise<boolean>;
  onStop: () => void;
}

/** `/name` or `\name` at the very start, as typed so far. */
const COMMAND = /^([/\\])([A-Za-z0-9_-]*)/;

/** Skills matching what was typed after the slash: prefix matches first. */
function matching(skills: SkillInfo[], query: string): SkillInfo[] {
  const q = query.toLowerCase();
  const starts = skills.filter((s) => s.name.startsWith(q));
  const contains = skills.filter((s) => !s.name.startsWith(q) && s.name.includes(q));
  return [...starts, ...contains];
}

export function Composer({ busy, skills, onSend, onStop }: Props) {
  const [text, setText] = useState("");
  const [caret, setCaret] = useState(0);
  const [sending, setSending] = useState(false);
  const [selected, setSelected] = useState(0);
  /** The text the menu was dismissed for (Escape); it reopens on any edit. */
  const [dismissed, setDismissed] = useState<string | null>(null);
  const ref = useRef<HTMLTextAreaElement>(null);
  const mirror = useRef<HTMLDivElement>(null);

  const command = COMMAND.exec(text);
  const known = command ? skills.some((s) => s.name === command[2]) : false;
  // The menu shows while the caret is still in the command word.
  const typing = !!command && caret <= command[0].length && dismissed !== text;
  const options = useMemo(() => (typing && command ? matching(skills, command[2]) : []), [typing, command?.[2], skills]);
  const menuOpen = typing && (options.length > 0 || !known);

  useEffect(() => setSelected(0), [command?.[2]]);

  const pick = (skill: SkillInfo) => {
    const rest = text.slice(command ? command[0].length : 0).replace(/^[ \t]*/, "");
    const next = `/${skill.name} ${rest}`;
    setText(next);
    const pos = skill.name.length + 2;
    setCaret(pos);
    requestAnimationFrame(() => {
      ref.current?.focus();
      ref.current?.setSelectionRange(pos, pos);
    });
  };

  const submit = async () => {
    const t = text.trim();
    if (!t || busy || sending) return;
    setSending(true);
    const ok = await onSend(t);
    setSending(false);
    if (ok) {
      setText("");
      setCaret(0);
    }
    ref.current?.focus();
  };

  const syncCaret = () => setCaret(ref.current?.selectionStart ?? 0);

  return (
    <div className="composer">
      {menuOpen && (
        <div className="skill-menu" role="listbox" aria-label="Skills">
          <div className="skill-menu-head">
            Skills <span className="muted">↑↓ to choose · Tab or Enter to pick · Esc to close</span>
          </div>
          {options.length === 0 && (
            <div className="skill-menu-empty muted">
              No skill matches “{command?.[2]}”. Run <code>/create-skill</code> to make one.
            </div>
          )}
          {options.map((s, i) => (
            <button
              key={s.name}
              role="option"
              aria-selected={i === selected}
              className={`skill-option ${i === selected ? "selected" : ""}`}
              onMouseDown={(e) => e.preventDefault()}
              onMouseEnter={() => setSelected(i)}
              onClick={() => pick(s)}
            >
              <span className="skill-option-name">
                /{s.name}
                {s.builtin && <span className="badge">built-in</span>}
              </span>
              <span className="skill-option-desc">{s.description}</span>
            </button>
          ))}
        </div>
      )}
      <div className="composer-input">
        {/* Draws the text behind the transparent textarea, so the command can be highlighted. */}
        <div ref={mirror} className="composer-mirror" aria-hidden>
          {command ? (
            <Fragment>
              <mark className={`skill-token ${known ? "known" : typing && options.length > 0 ? "pending" : "unknown"}`}>{command[0]}</mark>
              {text.slice(command[0].length)}
            </Fragment>
          ) : (
            text
          )}
          {"​"}
        </div>
        <textarea
          ref={ref}
          autoFocus
          rows={Math.min(8, Math.max(1, text.split("\n").length))}
          placeholder="Message the model…  (Enter to send, Shift+Enter for a new line, / for skills)"
          value={text}
          aria-autocomplete="list"
          aria-expanded={menuOpen}
          onChange={(e) => {
            setText(e.target.value);
            setCaret(e.target.selectionStart);
            setDismissed(null);
          }}
          onSelect={syncCaret}
          onClick={syncCaret}
          onScroll={(e) => {
            if (mirror.current) mirror.current.scrollTop = e.currentTarget.scrollTop;
          }}
          onKeyDown={(e) => {
            if (menuOpen && options.length > 0) {
              if (e.key === "ArrowDown" || e.key === "ArrowUp") {
                e.preventDefault();
                const d = e.key === "ArrowDown" ? 1 : -1;
                setSelected((s) => (s + d + options.length) % options.length);
                return;
              }
              // Enter picks a skill unless the command is already complete.
              const choice = options[selected];
              if ((e.key === "Tab" || (e.key === "Enter" && !e.shiftKey && command?.[2] !== choice.name)) && choice) {
                e.preventDefault();
                pick(choice);
                return;
              }
            }
            if (menuOpen && e.key === "Escape") {
              e.preventDefault();
              setDismissed(text);
              return;
            }
            if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
              e.preventDefault();
              submit();
            }
          }}
        />
      </div>
      {busy ? (
        <button className="stop" onClick={onStop}>
          Stop
        </button>
      ) : (
        <button className="primary" onClick={submit} disabled={!text.trim() || sending}>
          Send
        </button>
      )}
    </div>
  );
}
