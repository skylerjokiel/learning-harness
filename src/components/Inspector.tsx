// The inspector: how the harness and the model worked through a thread.
//
// "Thread" sums up every model call in the thread: calls, turns, tokens, how
// full the context window got, where the time went, which tools ran.
// "Request" takes one model call apart: what was sent, how long each part
// took, what came back, and the exact HTTP request (rebuilt by the core).

import { useEffect, useMemo, useState } from "react";
import { api } from "../api";
import {
  isToolResults,
  type InspectedRequest,
  type LogEntry,
  type ThreadSummary,
  type Message,
  type ModelInfo,
  type Part,
  type ProviderStatus,
  type Thread,
} from "../types";
import type { LiveReply } from "./ChatView";
import { ThreadTalk } from "./ThreadTalk";

export type InspectorTab = "thread" | "request" | "threads";

interface Props {
  thread: Thread;
  providers: ProviderStatus[];
  live?: LiveReply;
  tab: InspectorTab;
  onTab: (tab: InspectorTab) => void;
  /** The assistant message the Request tab shows; the latest when null. */
  focusId: string | null;
  onFocus: (id: string) => void;
  onClose: () => void;
  /** Every thread, for the family in the "Between threads" tab. */
  threads: ThreadSummary[];
  /** The shared log of this thread's family. */
  log: LogEntry[];
  onOpenThread: (id: string) => void;
}

// ----- derived data ------------------------------------------------------------

/** One model call: an assistant message and where it sits in the thread. */
interface Call {
  message: Message;
  /** Index into thread.messages. */
  index: number;
  /** 1-based, in thread order. */
  n: number;
  turn: number;
  round: number;
}

interface Turn {
  n: number;
  /** The message that started the turn (from the user or another thread). */
  trigger?: Message;
  calls: Call[];
}

const fmt = (n: number) => n.toLocaleString();
const pct = (x: number) => (x >= 0.1 ? `${(x * 100).toFixed(0)}%` : x >= 0.001 ? `${(x * 100).toFixed(1)}%` : "<0.1%");
const textOf = (m: Message) => m.parts.map((p) => (p.type === "text" ? p.text : "")).join("");
const excerpt = (s: string, max = 80) => {
  const flat = s.replace(/\s+/g, " ").trim();
  return flat.length > max ? `${flat.slice(0, max).trimEnd()}…` : flat;
};

export function ms(n?: number) {
  if (n == null) return "–";
  if (n < 1000) return `${Math.round(n)} ms`;
  if (n < 60_000) return `${(n / 1000).toFixed(n < 10_000 ? 2 : 1)} s`;
  return `${Math.floor(n / 60_000)}m ${Math.round((n % 60_000) / 1000)}s`;
}

function money(usd: number) {
  if (usd === 0) return "$0";
  if (usd < 0.01) return `$${usd.toFixed(4)}`;
  return `$${usd.toFixed(2)}`;
}

function bytes(n?: number) {
  if (n == null) return "–";
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1024 / 1024).toFixed(2)} MB`;
}

/** Splits usage into the parts that are priced differently. */
function tokens(m: Message) {
  const u = m.usage;
  const write = u?.cache_creation_input_tokens ?? 0;
  const read = u?.cache_read_input_tokens ?? 0;
  const input = u?.input_tokens ?? 0;
  return { input, uncached: Math.max(0, input - write - read), write, read, output: u?.output_tokens ?? 0 };
}

function modelInfo(providers: ProviderStatus[], provider?: string, model?: string): ModelInfo | undefined {
  const p = providers.find((x) => x.id === provider) ?? providers[0];
  return p?.models.find((x) => x.id === model);
}

function cost(m: Message, info?: ModelInfo): number | null {
  const p = info?.pricing;
  if (!p || !m.usage) return null;
  const t = tokens(m);
  return (t.uncached * p.input + t.write * p.cache_write + t.read * p.cache_read + t.output * p.output) / 1e6;
}

/** The thread's model calls, grouped into turns. */
function analyse(thread: Thread): { calls: Call[]; turns: Turn[] } {
  const calls: Call[] = [];
  const turns: Turn[] = [];
  let current: Turn | null = null;
  let lastTurnId: string | undefined;
  let trigger: Message | undefined;
  thread.messages.forEach((m, index) => {
    if (m.role === "user") {
      if (!isToolResults(m)) trigger = m;
      return;
    }
    const turnId = m.trace?.turn_id;
    // A new turn: a new trace turn id, or (for replies saved before traces)
    // a new message from outside since the last call.
    const newTurn = !current || (turnId ? turnId !== lastTurnId : trigger !== current.trigger);
    if (newTurn) {
      current = { n: turns.length + 1, trigger, calls: [] };
      turns.push(current);
    }
    lastTurnId = turnId;
    const call: Call = {
      message: m,
      index,
      n: calls.length + 1,
      turn: current!.n,
      round: m.trace?.round ?? current!.calls.length + 1,
    };
    current!.calls.push(call);
    calls.push(call);
  });
  return { calls, turns };
}

// ----- shared pieces -----------------------------------------------------------

function Section({ title, hint, children }: { title: string; hint?: string; children: React.ReactNode }) {
  return (
    <section className="insp-section">
      <h3>{title}</h3>
      {hint && <p className="insp-hint">{hint}</p>}
      {children}
    </section>
  );
}

function Tile({ label, value, sub }: { label: string; value: string; sub?: string }) {
  return (
    <div className="insp-tile">
      <div className="insp-tile-value">{value}</div>
      <div className="insp-tile-label">{label}</div>
      {sub && <div className="insp-tile-sub">{sub}</div>}
    </div>
  );
}

function Rows({ rows }: { rows: [string, React.ReactNode, string?][] }) {
  return (
    <dl className="insp-rows">
      {rows.map(([k, v, title]) => (
        <div key={k} title={title}>
          <dt>{k}</dt>
          <dd>{v}</dd>
        </div>
      ))}
    </dl>
  );
}

/** How full the context window was. */
function ContextMeter({ used, window }: { used: number; window?: number }) {
  if (!window) return <p className="insp-hint">{fmt(used)} tokens (this model's window size is unknown).</p>;
  const f = used / window;
  return (
    <div className="ctx-meter" title={`${fmt(used)} of ${fmt(window)} tokens`}>
      <div className="ctx-bar">
        <div className={`ctx-fill ${f > 0.8 ? "high" : ""}`} style={{ width: `${Math.max(0.5, Math.min(100, f * 100))}%` }} />
      </div>
      <div className="ctx-label">
        <strong>{fmt(used)}</strong> of {fmt(window)} tokens · {pct(f)}
      </div>
    </div>
  );
}

const SERIES = [
  { key: "uncached", label: "Input, not cached", cls: "s1" },
  { key: "write", label: "Input, written to cache", cls: "s2" },
  { key: "read", label: "Input, read from cache", cls: "s3" },
  { key: "output", label: "Output", cls: "s4" },
] as const;

/** Stacked bars: what each call read and wrote, in tokens. */
function ContextChart({ calls, focusId, onPick }: { calls: Call[]; focusId?: string; onPick: (id: string) => void }) {
  const [hover, setHover] = useState<number | null>(null);
  const data = calls.filter((c) => c.message.usage);
  if (data.length === 0) return <p className="insp-hint">No token counts yet.</p>;
  const max = Math.max(...data.map((c) => tokens(c.message).input + tokens(c.message).output));
  const used = SERIES.filter((s) => data.some((c) => tokens(c.message)[s.key] > 0));
  const h = hover != null ? data[hover] : null;
  return (
    <div className="ctx-chart">
      <div className="legend">
        {used.map((s) => (
          <span key={s.key}>
            <i className={`swatch ${s.cls}`} />
            {s.label}
          </span>
        ))}
      </div>
      <div className="bars" onMouseLeave={() => setHover(null)}>
        <div className="bars-axis">
          <span>{fmt(max)}</span>
          <span>0</span>
        </div>
        <div className="bars-plot">
          {data.map((c, i) => {
            const t = tokens(c.message);
            return (
              <button
                key={c.message.id}
                className={`bar-col ${c.message.id === focusId ? "focus" : ""}`}
                onMouseEnter={() => setHover(i)}
                onFocus={() => setHover(i)}
                onClick={() => onPick(c.message.id)}
                aria-label={`Call ${c.n}: ${fmt(t.input)} in, ${fmt(t.output)} out`}
              >
                <div className="bar-stack" style={{ height: `${((t.input + t.output) / max) * 100}%` }}>
                  {[...used].reverse().map((s) =>
                    t[s.key] > 0 ? (
                      <div key={s.key} className={`seg ${s.cls}`} style={{ flexGrow: t[s.key] }} />
                    ) : null,
                  )}
                </div>
              </button>
            );
          })}
        </div>
      </div>
      <div className="bars-x">
        <span>call 1</span>
        <span>call {data[data.length - 1].n}</span>
      </div>
      <div className="chart-tip" aria-live="polite">
        {h ? (
          <>
            <strong>Call {h.n}</strong> (turn {h.turn}, round {h.round}) ·{" "}
            {used.map((s) => `${s.label.toLowerCase()} ${fmt(tokens(h.message)[s.key])}`).join(" · ")}
          </>
        ) : (
          <span className="muted">Hover a bar for its numbers; click it to inspect that call.</span>
        )}
      </div>
    </div>
  );
}

/** A horizontal timeline of every call and the tools it ran. */
function Waterfall({ calls, focusId, onPick }: { calls: Call[]; focusId?: string; onPick: (id: string) => void }) {
  const traced = calls.filter((c) => c.message.trace);
  if (traced.length === 0) return <p className="insp-hint">No timings recorded yet.</p>;
  const t0 = Date.parse(traced[0].message.trace!.started_at);
  const end = Math.max(
    ...traced.map((c) => {
      const t = c.message.trace!;
      return Date.parse(t.started_at) + t.duration_ms + (t.tool_runs ?? []).reduce((a, r) => a + r.duration_ms, 0);
    }),
  );
  const span = Math.max(1, end - t0);
  const x = (v: number) => `${(v / span) * 100}%`;
  return (
    <div className="waterfall">
      <div className="legend">
        <span>
          <i className="swatch s1" />
          Waiting for the first token
        </span>
        <span>
          <i className="swatch s2" />
          Streaming the reply
        </span>
        <span>
          <i className="swatch s3" />
          Running tools
        </span>
      </div>
      {traced.map((c) => {
        const t = c.message.trace!;
        const start = Date.parse(t.started_at) - t0;
        const wait = t.first_token_ms ?? t.duration_ms;
        const tools = (t.tool_runs ?? []).reduce((a, r) => a + r.duration_ms, 0);
        return (
          <button
            key={c.message.id}
            className={`wf-row ${c.message.id === focusId ? "focus" : ""}`}
            onClick={() => onPick(c.message.id)}
            title={`Call ${c.n}: waited ${ms(wait)}, streamed ${ms(t.duration_ms - wait)}${tools ? `, tools ${ms(tools)}` : ""}`}
          >
            <span className="wf-label">#{c.n}</span>
            <span className="wf-track">
              <span className="wf-seg s1" style={{ left: x(start), width: x(wait) }} />
              <span className="wf-seg s2" style={{ left: x(start + wait), width: x(t.duration_ms - wait) }} />
              {tools > 0 && <span className="wf-seg s3" style={{ left: x(start + t.duration_ms), width: x(tools) }} />}
            </span>
            <span className="wf-time">{ms(t.duration_ms + tools)}</span>
          </button>
        );
      })}
      <div className="bars-x wf-axis">
        <span>0</span>
        <span>{ms(span)}</span>
      </div>
    </div>
  );
}

// ----- thread tab --------------------------------------------------------------

function ThreadTab({
  thread,
  providers,
  live,
  calls,
  turns,
  focusId,
  onPick,
}: {
  thread: Thread;
  providers: ProviderStatus[];
  live?: LiveReply;
  calls: Call[];
  turns: Turn[];
  focusId?: string;
  onPick: (id: string) => void;
}) {
  const totals = useMemo(() => {
    let input = 0, output = 0, read = 0, write = 0, model = 0, tool = 0, usd = 0, priced = true;
    const toolStats = new Map<string, { n: number; errors: number; ms: number; notRun: number }>();
    let ttft = 0, ttftN = 0, errors = 0, retries = 0, thinkingChars = 0;
    for (const c of calls) {
      const t = tokens(c.message);
      input += t.input;
      output += t.output;
      read += t.read;
      write += t.write;
      const cst = cost(c.message, modelInfo(providers, c.message.provider, c.message.model));
      if (cst == null) priced = priced && !c.message.usage;
      else usd += cst;
      if (c.message.error) errors++;
      const tr = c.message.trace;
      if (!tr) continue;
      model += tr.duration_ms;
      if (tr.first_token_ms != null) {
        ttft += tr.first_token_ms;
        ttftN++;
      }
      if (tr.attempts > 1) retries++;
      thinkingChars += tr.stream.thinking_chars;
      for (const r of tr.tool_runs ?? []) {
        tool += r.duration_ms;
        const s = toolStats.get(r.name) ?? { n: 0, errors: 0, ms: 0, notRun: 0 };
        s.n++;
        s.ms += r.duration_ms;
        if (r.is_error) s.errors++;
        if (r.not_run) s.notRun++;
        toolStats.set(r.name, s);
      }
    }
    // Tool calls in replies saved before traces.
    for (const c of calls)
      if (!c.message.trace)
        for (const p of c.message.parts)
          if (p.type === "tool_call") {
            const s = toolStats.get(p.name) ?? { n: 0, errors: 0, ms: 0, notRun: 0 };
            s.n++;
            toolStats.set(p.name, s);
          }
    return { input, output, read, write, model, tool, usd, priced, toolStats, ttft: ttftN ? ttft / ttftN : undefined, errors, retries, thinkingChars };
  }, [calls, providers]);

  const last = [...calls].reverse().find((c) => c.message.usage);
  const lastInfo = modelInfo(providers, thread.provider, last?.message.model ?? thread.model);
  const toolCalls = [...totals.toolStats.values()].reduce((a, s) => a + s.n, 0);
  const latestShape = [...calls].reverse().find((c) => c.message.trace)?.message.trace?.request;

  if (calls.length === 0)
    return (
      <p className="insp-empty">
        No model calls yet. Send a message and this tab fills in: every call the harness makes, the tokens it used, and
        where the time went.
      </p>
    );

  return (
    <>
      {live && <div className="insp-live">A call is streaming now ({live.model}). It shows up here when it ends.</div>}
      <div className="insp-tiles">
        <Tile label="Model calls" value={fmt(calls.length)} sub={`in ${turns.length} turn${turns.length === 1 ? "" : "s"}`} />
        <Tile label="Tool calls" value={fmt(toolCalls)} sub={`${totals.toolStats.size} different tool${totals.toolStats.size === 1 ? "" : "s"}`} />
        <Tile label="Tokens in" value={fmt(totals.input)} sub={totals.read ? `${pct(totals.read / totals.input)} from cache` : "none from cache"} />
        <Tile label="Tokens out" value={fmt(totals.output)} sub="reasoning + text + tool calls" />
        <Tile label="Model time" value={ms(totals.model)} sub={`first token in ${ms(totals.ttft)} on average`} />
        <Tile label="Est. cost" value={totals.priced ? money(totals.usd) : "–"} sub="at list prices" />
      </div>

      <Section
        title="Context window"
        hint="Each call sends the whole thread again, so what the model reads grows every call. This is the latest call against the model's limit."
      >
        <ContextMeter used={last ? tokens(last.message).input : 0} window={lastInfo?.context_window} />
        <ContextChart calls={calls} focusId={focusId} onPick={onPick} />
      </Section>

      <Section
        title="Where the time went"
        hint="Each row is one call. The model thinks before its first token arrives; tools run in the harness between calls."
      >
        <Waterfall calls={calls} focusId={focusId} onPick={onPick} />
      </Section>

      <Section title="Turns and calls" hint="A turn starts with a message and loops (call → tools → call) until a reply asks for no tools.">
        <div className="turns">
          {turns.map((t) => (
            <div key={t.n} className="turn">
              <div className="turn-head">
                <strong>Turn {t.n}</strong>
                <span className="muted">
                  {t.trigger?.from_thread ? `from “${t.trigger.from_thread.title}”: ` : ""}
                  {t.trigger ? excerpt(textOf(t.trigger), 60) : ""}
                </span>
              </div>
              {t.calls.map((c) => {
                const tk = tokens(c.message);
                const tr = c.message.trace;
                const names = c.message.parts.filter((p): p is Extract<Part, { type: "tool_call" }> => p.type === "tool_call").map((p) => p.name);
                return (
                  <button key={c.message.id} className={`call-row ${c.message.id === focusId ? "focus" : ""} ${c.message.error ? "failed" : ""}`} onClick={() => onPick(c.message.id)}>
                    <span className="call-n">#{c.n}</span>
                    <span className="call-main">
                      <span>
                        {fmt(tk.input)} in · {fmt(tk.output)} out{tr ? ` · ${ms(tr.duration_ms)}` : ""}
                      </span>
                      <span className="muted">
                        {c.message.error ? `failed: ${excerpt(c.message.error, 40)}` : stopLabel(c.message.stop_reason)}
                        {names.length > 0 && ` → ${names.join(", ")}`}
                      </span>
                    </span>
                  </button>
                );
              })}
            </div>
          ))}
        </div>
      </Section>

      {totals.toolStats.size > 0 && (
        <Section title="Tools">
          <table className="insp-table">
            <thead>
              <tr>
                <th>Tool</th>
                <th>Calls</th>
                <th>Errors</th>
                <th>Avg time</th>
              </tr>
            </thead>
            <tbody>
              {[...totals.toolStats.entries()]
                .sort((a, b) => b[1].n - a[1].n)
                .map(([name, s]) => (
                  <tr key={name}>
                    <td>
                      <code>{name}</code>
                    </td>
                    <td>{s.n}</td>
                    <td>{s.errors ? `${s.errors}${s.notRun ? ` (${s.notRun} not run)` : ""}` : "0"}</td>
                    <td>{s.n > s.notRun ? ms(s.ms / (s.n - s.notRun)) : "–"}</td>
                  </tr>
                ))}
            </tbody>
          </table>
        </Section>
      )}

      <Section title="Setup" hint="What every call in this thread starts from.">
        <Rows
          rows={[
            ["Model", thread.model],
            ["Context window", lastInfo?.context_window ? `${fmt(lastInfo.context_window)} tokens` : "–"],
            ["System prompt", thread.system_prompt ? `${fmt(thread.system_prompt.length)} characters` : "none"],
            ["Tools offered", latestShape ? `${latestShape.tools.length}` : "–", latestShape?.tools.join(", ")],
            ["Thread kind", thread.parent_id ? "sub-thread" : "primary"],
            ["Reasoning summarised", totals.thinkingChars ? `${fmt(totals.thinkingChars)} characters` : "–"],
            ["Failed or stopped calls", fmt(totals.errors)],
            ["Retried calls", fmt(totals.retries), "Calls the harness sent twice, e.g. after the API refused earlier reasoning"],
            ...(thread.drop_mismatched_thinking
              ? ([["Old reasoning", "dropped when it no longer matches", "The API once refused this thread's earlier reasoning"]] as [string, string, string][])
              : []),
          ]}
        />
      </Section>
    </>
  );
}

// ----- request tab -------------------------------------------------------------

const STOP_REASONS: Record<string, string> = {
  end_turn: "The model finished its answer. The turn is over.",
  tool_use: "The model wants tools run. The harness runs them and calls the model again with the results.",
  max_tokens: "The reply hit the output limit and was cut off.",
  refusal: "The model declined the request.",
  pause_turn: "The model paused a long turn; the harness would resume it.",
  stop_sequence: "The reply reached a stop sequence.",
  // OpenAI (Responses API status) and Gemini (finishReason) spellings.
  completed: "The model finished its answer. The turn is over.",
  stop: "The model finished its answer. The turn is over.",
  max_output_tokens: "The reply hit the output limit and was cut off.",
};

function stopLabel(r?: string) {
  if (!r) return "no stop reason";
  return (
    {
      end_turn: "finished",
      completed: "finished",
      stop: "finished",
      tool_use: "asked for tools",
      max_tokens: "hit max tokens",
      max_output_tokens: "hit max tokens",
      refusal: "refused",
    }[r] ?? r
  );
}

/**
 * Reasoning settings in a few words. Each provider spells them its own way:
 * Claude `{type: "adaptive", display: "summarized"}` → "adaptive, summarized";
 * OpenAI `{effort: "medium", summary: "auto"}` → "effort medium, summary auto";
 * Gemini `{includeThoughts: true}` → "thought summaries on".
 */
function thinkingLabel(t: Record<string, unknown>) {
  if (typeof t.type === "string") return [t.type, t.display].filter((v) => typeof v === "string").join(", ");
  const bits: string[] = [];
  if (typeof t.effort === "string") bits.push(`effort ${t.effort}`);
  if (typeof t.summary === "string") bits.push(`summary ${t.summary}`);
  if (typeof t.thinkingLevel === "string") bits.push(`level ${t.thinkingLevel}`);
  if (typeof t.thinkingBudget === "number") bits.push(`budget ${t.thinkingBudget}`);
  if (t.includeThoughts === true) bits.push("thought summaries on");
  return bits.join(", ") || JSON.stringify(t);
}

function plural(n: number, one: string, many = `${one}s`) {
  return `${fmt(n)} ${n === 1 ? one : many}`;
}

/** Plain-language account of a call, for learning. */
function story(c: Call, calls: Call[], info?: ModelInfo): string[] {
  const m = c.message;
  const t = m.trace;
  const tk = tokens(m);
  const lines: string[] = [];
  if (t) {
    const sent = t.request;
    lines.push(
      `The harness sent ${m.model ?? t.requested_model} ${plural(sent.messages, "message")}` +
        (sent.tool_results ? ` (with ${plural(sent.tool_results, "tool result")})` : "") +
        `, ${sent.system_chars ? "a system prompt" : "no system prompt"} and ${plural(sent.tools.length, "tool")} it may call.` +
        (m.usage ? ` That came to ${fmt(tk.input)} input tokens${info?.context_window ? `, ${pct(tk.input / info.context_window)} of its context window` : ""}.` : ""),
    );
    if (tk.read || tk.write)
      lines.push(
        `${fmt(tk.read)} of those tokens were read from the prompt cache and ${fmt(tk.write)} were written to it, so they cost less (or less next time).`,
      );
    if (t.first_token_ms != null)
      lines.push(
        `It waited ${ms(t.first_token_ms)} for the first token${t.stream.thinking_chars ? `, then the model reasoned (${fmt(t.stream.thinking_chars)} characters of summary)` : ""}` +
          (t.first_text_ms != null ? ` and started writing visible text at ${ms(t.first_text_ms)}.` : "."),
      );
    if (t.requested_model !== m.model && m.model) lines.push(`It asked for ${t.requested_model}, but ${m.model} answered (a fallback).`);
    if (t.attempts > 1) lines.push(`The request was sent ${t.attempts} times; see the notices below.`);
  }
  if (m.error) lines.push(`The call failed: ${m.error}`);
  else {
    const callsMade = m.parts.filter((p) => p.type === "tool_call").length;
    if (callsMade) {
      const next = calls.find((x) => x.n === c.n + 1 && x.turn === c.turn);
      lines.push(
        `The reply called ${plural(callsMade, "tool")} and stopped (${m.stop_reason ?? "unknown"}). The harness ran ${callsMade === 1 ? "it" : "them"}` +
          (t?.tool_runs?.length ? ` in ${ms(t.tool_runs.reduce((a, r) => a + r.duration_ms, 0))}` : "") +
          (next ? ` and sent the results back in call #${next.n}.` : "."),
      );
    } else if (m.stop_reason) lines.push(STOP_REASONS[m.stop_reason] ?? `It stopped with “${m.stop_reason}”.`);
    if (t && m.usage && t.first_token_ms != null && t.duration_ms > t.first_token_ms)
      lines.push(`It wrote ${fmt(tk.output)} tokens at about ${fmt(Math.round(tk.output / ((t.duration_ms - t.first_token_ms) / 1000)))} tokens per second.`);
  }
  return lines;
}

function Json({ value }: { value: unknown }) {
  return <pre className="insp-json">{JSON.stringify(value, null, 2)}</pre>;
}

function Disclose({ label, children, onOpen }: { label: string; children: React.ReactNode; onOpen?: () => void }) {
  const [open, setOpen] = useState(false);
  return (
    <div className="insp-disclose">
      <button
        className="link"
        aria-expanded={open}
        onClick={() => {
          if (!open) onOpen?.();
          setOpen(!open);
        }}
      >
        {open ? "▾" : "▸"} {label}
      </button>
      {open && children}
    </div>
  );
}

function RequestTab({ thread, providers, calls, call, onPick }: { thread: Thread; providers: ProviderStatus[]; calls: Call[]; call?: Call; onPick: (id: string) => void }) {
  const [raw, setRaw] = useState<InspectedRequest | null>(null);
  const [rawError, setRawError] = useState<string | null>(null);
  useEffect(() => {
    setRaw(null);
    setRawError(null);
  }, [call?.message.id]);

  if (!call) return <p className="insp-empty">No model calls yet.</p>;
  const m = call.message;
  const t = m.trace;
  const tk = tokens(m);
  const info = modelInfo(providers, m.provider, m.model);
  const usd = cost(m, info);
  const prev = calls[call.n - 2];
  const next = calls[call.n];
  const toolCalls = m.parts.filter((p): p is Extract<Part, { type: "tool_call" }> => p.type === "tool_call");
  const results = new Map<string, Extract<Part, { type: "tool_result" }>>();
  for (const p of thread.messages[call.index + 1]?.parts ?? []) if (p.type === "tool_result") results.set(p.tool_call_id, p);
  const thinking = m.parts.filter((p) => p.type === "thinking").map((p) => (p as { text: string }).text).join("\n\n");
  const blocks = Array.isArray(m.raw?.content) ? (m.raw!.content as { type?: string }[]) : [];
  const loadRaw = () => {
    if (raw) return;
    api.inspectRequest(thread.id, m.id).then(setRaw).catch((e) => setRawError(String(e)));
  };

  return (
    <>
      <div className="req-nav">
        <button className="ghost small" disabled={!prev} onClick={() => prev && onPick(prev.message.id)}>
          ← Prev
        </button>
        <div className="req-title">
          <strong>Call {call.n}</strong> of {calls.length}
          <div className="muted">
            Turn {call.turn}, round {call.round} · {m.model}
          </div>
        </div>
        <button className="ghost small" disabled={!next} onClick={() => next && onPick(next.message.id)}>
          Next →
        </button>
      </div>

      <Section title="What happened">
        <div className="story">
          {story(call, calls, info).map((l, i) => (
            <p key={i}>{l}</p>
          ))}
          {!t && <p className="muted">This reply was saved before the harness recorded timings, so only its tokens and content are known.</p>}
        </div>
      </Section>

      {t && (
        <Section title="Timing" hint="Measured by the harness, from sending the request to the end of the stream.">
          <div className="timing-bar" aria-hidden>
            <span className="wf-seg s1" style={{ width: `${((t.first_token_ms ?? t.duration_ms) / Math.max(1, t.duration_ms)) * 100}%` }} />
            <span className="wf-seg s2" style={{ flex: 1 }} />
          </div>
          <Rows
            rows={[
              ["Sent", new Date(t.started_at).toLocaleTimeString()],
              ["First token", ms(t.first_token_ms), "Time to first token: the model's reasoning or text starts arriving"],
              ["First visible text", ms(t.first_text_ms)],
              ["Total", ms(t.duration_ms)],
              ["Streamed chunks", `${fmt(t.stream.thinking_deltas)} reasoning · ${fmt(t.stream.text_deltas)} text`],
              ...(t.attempts > 1 ? ([["Attempts", String(t.attempts)]] as [string, string][]) : []),
            ]}
          />
        </Section>
      )}

      <Section title="Tokens" hint="Input is everything the model read this call: the whole history, system prompt and tool definitions.">
        {m.usage ? (
          <>
            <ContextMeter used={tk.input} window={info?.context_window} />
            <Rows
              rows={[
                ["Input", fmt(tk.input)],
                ["  not cached", fmt(tk.uncached)],
                ["  written to cache", fmt(tk.write)],
                ["  read from cache", fmt(tk.read)],
                ["Output", fmt(tk.output), "Reasoning, text and tool calls together"],
                ["Est. cost", usd == null ? "–" : money(usd), info?.pricing ? `$${info.pricing.input}/M in, $${info.pricing.output}/M out` : undefined],
              ]}
            />
          </>
        ) : (
          <p className="insp-hint">No usage was reported (the call failed or was stopped before the end).</p>
        )}
      </Section>

      {t && (
        <Section title="What was sent">
          <Rows
            rows={[
              ["Messages", `${fmt(t.request.messages)} (${fmt(t.request.user_messages)} user, ${fmt(t.request.assistant_messages)} assistant)`],
              ["Tool results", fmt(t.request.tool_results)],
              ["Earlier reasoning replayed", fmt(t.request.thinking_blocks), "Reasoning blocks from earlier replies, sent back so the model keeps its train of thought"],
              ["System prompt", t.request.system_chars ? `${fmt(t.request.system_chars)} characters` : "none"],
              ["Max output tokens", t.request.max_tokens ? fmt(t.request.max_tokens) : "–"],
              [
                "Reasoning settings",
                t.request.thinking ? thinkingLabel(t.request.thinking) : "–",
                t.request.thinking ? JSON.stringify(t.request.thinking) : undefined,
              ],
              ["Body size", bytes(t.request.body_bytes)],
            ]}
          />
          <div className="chips">
            {t.request.tools.map((n) => (
              <code key={n} className={`chip ${toolCalls.some((c) => c.name === n) ? "used" : ""}`}>
                {n}
              </code>
            ))}
          </div>
          <Disclose label="Show the full HTTP request" onOpen={loadRaw}>
            {rawError && <div className="msg-error">{rawError}</div>}
            {!raw && !rawError && <p className="muted">Rebuilding…</p>}
            {raw && (
              <>
                <p className="insp-hint">Rebuilt from the thread exactly as the harness builds it; the API key is hidden.</p>
                {raw.notes.map((n, i) => (
                  <p key={i} className="insp-note">
                    {n}
                  </p>
                ))}
                <Json value={raw.request} />
              </>
            )}
          </Disclose>
        </Section>
      )}

      <Section title="What came back">
        <Rows
          rows={[
            ["Stop reason", m.stop_reason ? <code>{m.stop_reason}</code> : "–", m.stop_reason ? STOP_REASONS[m.stop_reason] : undefined],
            ["Answered by", m.model ?? "–"],
            ["Content blocks", blocks.length ? blocks.map((b) => b.type).join(" → ") : m.parts.map((p) => p.type).join(" → ")],
            ...(t ? ([["Visible text", `${fmt(t.stream.text_chars)} characters`]] as [string, string][]) : []),
          ]}
        />
        {m.stop_reason && STOP_REASONS[m.stop_reason] && <p className="insp-hint">{STOP_REASONS[m.stop_reason]}</p>}
        {(t?.notices ?? []).map((n, i) => (
          <div key={i} className="notice">
            {n}
          </div>
        ))}
        {m.error && <div className="msg-error">{m.error}</div>}
        {thinking && (
          <Disclose label={`Reasoning summary (${fmt(thinking.length)} characters)`}>
            <div className="thinking-body">{thinking}</div>
          </Disclose>
        )}
        {m.raw && (
          <Disclose label="Show the raw response blocks">
            <Json value={m.raw.content} />
          </Disclose>
        )}
      </Section>

      {toolCalls.length > 0 && (
        <Section title="Tools run" hint="The model only asks; the harness runs each tool and sends back what it returned.">
          {toolCalls.map((c) => {
            const run = t?.tool_runs?.find((r) => r.tool_call_id === c.id);
            const res = results.get(c.id);
            return (
              <div key={c.id} className={`insp-tool ${run?.is_error || res?.is_error ? "error" : ""}`}>
                <div className="insp-tool-head">
                  <code>{c.name}</code>
                  <span className="muted">
                    {run ? (run.not_run ? "not run" : ms(run.duration_ms)) : ""}
                    {run || res ? ` · ${fmt(run?.result_chars ?? res!.content.length)} chars back` : ""}
                    {run?.is_error || res?.is_error ? " · error" : ""}
                  </span>
                </div>
                <Disclose label="Input and result">
                  <Json value={c.input} />
                  {res && <pre className="insp-json">{res.content}</pre>}
                </Disclose>
              </div>
            );
          })}
        </Section>
      )}
    </>
  );
}

// ----- panel -------------------------------------------------------------------

export function Inspector({
  thread,
  providers,
  live,
  tab,
  onTab,
  focusId,
  onFocus,
  onClose,
  threads,
  log,
  onOpenThread,
}: Props) {
  const { calls, turns } = useMemo(() => analyse(thread), [thread]);
  const call = calls.find((c) => c.message.id === focusId) ?? calls[calls.length - 1];
  const pick = (id: string) => {
    onFocus(id);
    onTab("request");
  };
  return (
    <aside className="inspector" aria-label="Inspector">
      <div className="insp-head">
        <div className="insp-title-row">
          <span className="insp-title">Inspect</span>
          <button className="icon" onClick={onClose} title="Close the inspector" aria-label="Close the inspector">
            ✕
          </button>
        </div>
        <div className="insp-tabs" role="tablist" aria-label="Inspector views">
          {(
            [
              { id: "thread", label: "Thread", hint: "All calls" },
              { id: "request", label: `Request${call ? ` #${call.n}` : ""}`, hint: "One call" },
              {
                id: "threads",
                label: "Between threads",
                hint: log.length ? `Agent chat · ${log.length}` : "Agent chat",
              },
            ] as { id: InspectorTab; label: string; hint: string }[]
          ).map((t) => (
            <button
              key={t.id}
              role="tab"
              aria-selected={tab === t.id}
              className={tab === t.id ? "on" : ""}
              onClick={() => onTab(t.id)}
            >
              <span className="insp-tab-label">{t.label}</span>
              <span className="insp-tab-hint">{t.hint}</span>
            </button>
          ))}
        </div>
      </div>
      <div className="insp-body">
        {tab === "threads" ? (
          <ThreadTalk thread={thread} threads={threads} log={log} onOpenThread={onOpenThread} />
        ) : tab === "thread" ? (
          <ThreadTab thread={thread} providers={providers} live={live} calls={calls} turns={turns} focusId={call?.message.id} onPick={pick} />
        ) : (
          <RequestTab thread={thread} providers={providers} calls={calls} call={call} onPick={onFocus} />
        )}
      </div>
    </aside>
  );
}
