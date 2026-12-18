import { useEffect, useState, type ReactNode } from "react";
import { api } from "../api";
import {
  isAllowed,
  type ApprovalMode,
  type Integration,
  type McpServerConfig,
  type McpServerStatus,
  type ProviderStatus,
  type Settings,
  type SkillInfo,
} from "../types";

interface Props {
  settings: Settings;
  providers: ProviderStatus[];
  skills: SkillInfo[];
  onSkillsChanged: () => void;
  onError: (e: unknown) => void;
  onClose: () => void;
  onSave: (s: Settings) => void;
}

export function SettingsDialog({ settings, providers, skills, onSkillsChanged, onError, onClose, onSave }: Props) {
  const [draft, setDraft] = useState<Settings>(structuredClone(settings));
  const restricted = draft.allowed_models.length > 0;
  const allModels = providers.flatMap((p) => p.models);
  const goal = draft.goal ?? { max_turns: 20, evaluator_model: "claude-haiku-5-5", max_wakeups_per_turn: 16 };

  const setAllowed = (allowed: string[]) =>
    setDraft((d) => ({
      ...d,
      allowed_models: allowed,
      // Keep the default pointing at an allowed model.
      default_model: isAllowed({ ...d, allowed_models: allowed }, d.default_model) ? d.default_model : allowed[0],
    }));

  const setProvider = (id: string, field: "api_key" | "base_url", value: string) =>
    setDraft((d) => ({
      ...d,
      providers: { ...d.providers, [id]: { ...d.providers[id], [field]: value || undefined } },
    }));

  // Escape closes the dialog without saving, like Cancel.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  const [section, setSection] = useState<SectionId>("models");

  // Models can only be picked from providers whose key works, so each key
  // (saved or just typed) is checked against the provider, after a pause in
  // typing.
  const [keys, setKeys] = useState<Record<string, KeyState>>({});
  const providerKeys = JSON.stringify(providers.map((p) => [p.id, draft.providers[p.id] ?? {}]));
  useEffect(() => {
    let stale = false;
    setKeys(Object.fromEntries(providers.map((p) => [p.id, { state: "checking" } as KeyState])));
    const timer = setTimeout(() => {
      for (const p of providers) {
        api
          .checkProviderKey(p.id, draft.providers[p.id] ?? {})
          .then((problem) => problem, (e) => `couldn't check the key: ${e}`)
          .then((problem) => {
            if (stale) return;
            setKeys((k) => ({ ...k, [p.id]: problem ? { state: "bad", problem } : { state: "ok" } }));
          });
      }
    }, 500);
    return () => {
      stale = true;
      clearTimeout(timer);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [providerKeys]);
  const keyOk = (providerId: string) => keys[providerId]?.state === "ok";
  const providerOf = (modelId: string) => providers.find((p) => p.models.some((m) => m.id === modelId))?.id ?? "";
  const anyKeyOk = providers.some((p) => keyOk(p.id));
  const canPick = (modelId: string) => keyOk(providerOf(modelId)) && isAllowed(draft, modelId);
  const optionNote = (modelId: string) =>
    !keyOk(providerOf(modelId)) ? " (needs a valid API key)" : isAllowed(draft, modelId) ? "" : " (not allowed)";

  // Says why models can't be picked, with a way to the API keys section.
  const keyNotice = () => {
    const blocked = providers.filter((p) => !keyOk(p.id));
    if (blocked.length === 0) return null;
    const checking = blocked.every((p) => keys[p.id]?.state !== "bad");
    return (
      <div className="notice key-notice" role="status">
        {checking ? (
          <span>Checking API keys…</span>
        ) : (
          <span>
            {blocked
              .filter((p) => keys[p.id]?.state === "bad")
              .map((p) => p.display_name)
              .join(", ")}{" "}
            models can&apos;t be chosen until the provider has a working API key.
          </span>
        )}{" "}
        {!checking && (
          <button className="link" onClick={() => setSection("keys")}>
            Add a key
          </button>
        )}
      </div>
    );
  };

  // Every pane stays mounted (only the active one is shown), so a half-filled
  // skill or server form survives a trip to another section.
  const pane = (id: SectionId, body: ReactNode) => (
    <section className="settings-pane" hidden={section !== id} aria-labelledby={`settings-tab-${id}`}>
      <div className="settings-pane-head">
        <h3>{SECTIONS.find((x) => x.id === id)!.title}</h3>
        <p className="muted small">{SECTIONS.find((x) => x.id === id)!.blurb}</p>
      </div>
      {body}
    </section>
  );

  return (
    <div className="overlay" onClick={onClose}>
      <div className="dialog settings-dialog" role="dialog" aria-label="Settings" onClick={(e) => e.stopPropagation()}>
        <nav className="settings-nav" role="tablist" aria-orientation="vertical">
          <h2>Settings</h2>
          {SECTIONS.map((x) => (
            <button
              key={x.id}
              id={`settings-tab-${x.id}`}
              role="tab"
              aria-selected={section === x.id}
              className={`settings-tab ${section === x.id ? "active" : ""}`}
              onClick={() => setSection(x.id)}
            >
              {x.title}
            </button>
          ))}
        </nav>

        <div className="settings-main">
          <div className="settings-body">
            {pane(
              "models",
              <>
                {keyNotice()}
                <label>
                  Default model for new threads
                  <select
                    disabled={!anyKeyOk}
                    value={`${draft.default_provider}::${draft.default_model}`}
                    onChange={(e) => {
                      const [p, m] = e.target.value.split("::");
                      setDraft({ ...draft, default_provider: p, default_model: m });
                    }}
                  >
                    {providers.map((p) => (
                      <optgroup key={p.id} label={p.display_name}>
                        {p.models.map((m) => (
                          <option key={m.id} value={`${p.id}::${m.id}`} disabled={!canPick(m.id)}>
                            {m.display_name}
                            {optionNote(m.id)}
                          </option>
                        ))}
                      </optgroup>
                    ))}
                  </select>
                </label>

                <fieldset>
                  <legend>Allowed models</legend>
                  <label className="check">
                    <input
                      type="checkbox"
                      checked={restricted}
                      disabled={!anyKeyOk}
                      onChange={(e) => setAllowed(e.target.checked ? [draft.default_model] : [])}
                    />
                    Only allow these models (keeps testing cheap)
                  </label>
                  {restricted && (
                    <div className="checks">
                      {allModels.map((m) => (
                        <label key={m.id} className="check">
                          <input
                            type="checkbox"
                            checked={draft.allowed_models.includes(m.id)}
                            disabled={
                              !keyOk(providerOf(m.id)) ||
                              (draft.allowed_models.length === 1 && draft.allowed_models[0] === m.id)
                            }
                            onChange={(e) =>
                              setAllowed(
                                e.target.checked
                                  ? [...draft.allowed_models, m.id]
                                  : draft.allowed_models.filter((x) => x !== m.id),
                              )
                            }
                          />
                          {m.display_name}
                          {keyOk(providerOf(m.id)) ? "" : " (needs a valid API key)"}
                        </label>
                      ))}
                    </div>
                  )}
                  <p className="muted small">
                    {restricted
                      ? "Other models stay visible but can't be picked or called."
                      : "Every model can be used."}
                  </p>
                </fieldset>

                <label>
                  Default system prompt
                  <textarea
                    rows={5}
                    value={draft.default_system_prompt ?? ""}
                    onChange={(e) => setDraft({ ...draft, default_system_prompt: e.target.value || undefined })}
                  />
                </label>
              </>,
            )}

            {pane(
              "threads",
              <>
                <label className="check">
                  <input
                    type="checkbox"
                    checked={draft.thread_tools}
                    onChange={(e) => setDraft({ ...draft, thread_tools: e.target.checked })}
                  />
                  Give threads the status board, sub-threads and the shared log
                </label>
                <label className="narrow">
                  Automatic wake-ups per message you send
                  <input
                    type="number"
                    min={0}
                    max={50}
                    value={draft.max_wakeups_per_chain}
                    disabled={!draft.thread_tools}
                    onChange={(e) =>
                      setDraft({ ...draft, max_wakeups_per_chain: Math.max(0, Math.floor(Number(e.target.value) || 0)) })
                    }
                  />
                </label>
                <p className="muted small">
                  Each time a thread starts a turn in another thread (a sub-thread&apos;s task, a report back, a message
                  between primaries) it uses one. When they run out, messages are still delivered but nothing else
                  starts.
                </p>
                <h4 className="settings-sub">Goals</h4>
                <p className="muted small">
                  <code>/goal</code> followed by a condition plans the work with sub-threads, then keeps going turn after
                  turn until a model judges the condition met. <code>/goal pause</code>, <code>/goal resume</code> and{" "}
                  <code>/goal clear</code> control it.
                </p>
                <label className="narrow">
                  Turns a goal may take
                  <input
                    type="number"
                    min={1}
                    max={200}
                    value={goal.max_turns}
                    onChange={(e) =>
                      setDraft({ ...draft, goal: { ...goal, max_turns: Math.max(1, Math.floor(Number(e.target.value) || 1)) } })
                    }
                  />
                </label>
                <label className="narrow">
                  Wake-ups per goal turn
                  <input
                    type="number"
                    min={0}
                    max={100}
                    value={goal.max_wakeups_per_turn}
                    onChange={(e) =>
                      setDraft({
                        ...draft,
                        goal: { ...goal, max_wakeups_per_turn: Math.max(0, Math.floor(Number(e.target.value) || 0)) },
                      })
                    }
                  />
                </label>
                {keyNotice()}
                <label>
                  Model that checks whether a goal is met
                  <select
                    disabled={!anyKeyOk}
                    value={goal.evaluator_model}
                    onChange={(e) => setDraft({ ...draft, goal: { ...goal, evaluator_model: e.target.value } })}
                  >
                    {providers.map((p) => (
                      <optgroup key={p.id} label={p.display_name}>
                        {p.models.map((m) => (
                          <option key={m.id} value={m.id} disabled={!canPick(m.id)}>
                            {m.display_name}
                            {optionNote(m.id)}
                          </option>
                        ))}
                      </optgroup>
                    ))}
                  </select>
                </label>
                <p className="muted small">
                  A small, fast model is enough: it reads the conversation and answers met, not met or impossible. If it
                  isn&apos;t allowed, the thread&apos;s own model checks. A plan step run in a sub-thread uses two
                  wake-ups (its task and its report).
                </p>
                <label className="check">
                  <input
                    type="checkbox"
                    checked={draft.inspect_tools ?? true}
                    onChange={(e) => setDraft({ ...draft, inspect_tools: e.target.checked })}
                  />
                  Let threads inspect run data and compare models
                </label>
                <p className="muted small">
                  Adds inspect_threads, inspect_thread and inspect_call, which read any thread&apos;s model calls,
                  tokens, cost, timing, reasoning and tool calls, so you can ask a thread to summarize or explain a
                  run. Orchestrators also get compare_models, which runs one prompt on several models in sub-threads
                  and returns the answers side by side. Applies to new threads.
                </p>
              </>,
            )}

            {pane("skills", <SkillsSection skills={skills} onChanged={onSkillsChanged} onError={onError} />)}

            {pane(
              "integrations",
              <McpSection
                servers={draft.mcp_servers ?? []}
                saved={settings.mcp_servers ?? []}
                onChange={(mcp_servers) => setDraft((d) => ({ ...d, mcp_servers }))}
                onError={onError}
              />,
            )}

            {pane(
              "keys",
              <>
                {providers.map((p) => (
                  <fieldset key={p.id}>
                    <legend>{p.display_name}</legend>
                    <label>
                      API key
                      <input
                        type="password"
                        autoComplete="off"
                        placeholder={p.api_key_env ? `Uses $${p.api_key_env} when empty` : ""}
                        value={draft.providers[p.id]?.api_key ?? ""}
                        onChange={(e) => setProvider(p.id, "api_key", e.target.value)}
                      />
                    </label>
                    <label>
                      Base URL (optional)
                      <input
                        placeholder="https://api.anthropic.com"
                        value={draft.providers[p.id]?.base_url ?? ""}
                        onChange={(e) => setProvider(p.id, "base_url", e.target.value)}
                      />
                    </label>
                    <p className={`muted small key-status ${keys[p.id]?.state ?? "checking"}`} role="status">
                      {keys[p.id]?.state === "ok"
                        ? "Key works."
                        : keys[p.id]?.state === "bad"
                          ? `Not ready: ${(keys[p.id] as { problem: string }).problem}.`
                          : "Checking the key…"}{" "}
                      Keys are stored in plain text in the app&apos;s data folder.
                    </p>
                  </fieldset>
                ))}
              </>,
            )}
          </div>

          <div className="settings-footer">
            <span className="muted small">Skills save as you go; everything else saves with Save.</span>
            <button className="ghost" onClick={onClose}>
              Cancel
            </button>
            <button className="primary" onClick={() => onSave(draft)}>
              Save
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}

type KeyState = { state: "checking" } | { state: "ok" } | { state: "bad"; problem: string };

type SectionId = "models" | "threads" | "skills" | "integrations" | "keys";

const SECTIONS: { id: SectionId; title: string; blurb: string }[] = [
  { id: "models", title: "Models", blurb: "Which model new threads use, which models can be called, and the default system prompt." },
  { id: "threads", title: "Threads", blurb: "How threads work together: sub-threads, the status board, the shared log and goals." },
  { id: "skills", title: "Skills", blurb: "Reusable instructions you run with a slash command." },
  { id: "integrations", title: "Integrations", blurb: "MCP servers that give models more tools." },
  { id: "keys", title: "API keys", blurb: "Credentials and endpoints for each model provider." },
];

interface SkillDraft {
  /** The skill being edited, or null for a new one. */
  original: string | null;
  name: string;
  description: string;
  instructions: string;
}

/** Skills: listed with their descriptions; user skills can be edited here. Saves at once. */
function SkillsSection({
  skills,
  onChanged,
  onError,
}: {
  skills: SkillInfo[];
  onChanged: () => void;
  onError: (e: unknown) => void;
}) {
  const [dir, setDir] = useState("");
  const [draft, setDraft] = useState<SkillDraft | null>(null);
  const [problem, setProblem] = useState<string | null>(null);

  useEffect(() => {
    api.skillsDir().then(setDir).catch(onError);
  }, [onError]);

  const edit = async (name: string) => {
    try {
      const s = await api.getSkill(name);
      setProblem(null);
      setDraft({
        original: s.builtin ? null : s.name,
        name: s.name,
        description: s.description,
        instructions: s.instructions,
      });
    } catch (e) {
      onError(e);
    }
  };

  const save = async () => {
    if (!draft) return;
    try {
      await api.saveSkill(draft.name.trim(), draft.description, draft.instructions);
      if (draft.original && draft.original !== draft.name.trim()) await api.deleteSkill(draft.original);
      setDraft(null);
      setProblem(null);
      onChanged();
    } catch (e) {
      setProblem(String(e));
    }
  };

  const remove = async (name: string) => {
    try {
      await api.deleteSkill(name);
      onChanged();
    } catch (e) {
      onError(e);
    }
  };

  return (
    <>
      <p className="muted small">
        Type <code>/</code> (or <code>{"\\"}</code>) at the start of a message to run a skill. Models also see each
        skill&apos;s description and can load one when it fits. Run <code>/create-skill</code> to have Claude write one
        with you.
      </p>
      <div className="skills-list">
        {skills.map((s) => (
          <div key={s.name} className="skill-row">
            <div className="skill-row-main">
              <span className="skill-row-name">
                /{s.name}
                {s.builtin && <span className="badge">built-in</span>}
              </span>
              <span className="skill-row-desc">{s.description}</span>
            </div>
            <div className="skill-row-actions">
              <button className="ghost" onClick={() => edit(s.name)}>
                {s.builtin ? "Customize" : "Edit"}
              </button>
              {!s.builtin && (
                <button className="ghost" onClick={() => remove(s.name)}>
                  Delete
                </button>
              )}
            </div>
          </div>
        ))}
      </div>
      {draft ? (
        <div className="skill-editor">
          <label>
            Name (what you type after the slash)
            <input
              placeholder="release-notes"
              value={draft.name}
              onChange={(e) => setDraft({ ...draft, name: e.target.value.toLowerCase().replace(/[^a-z0-9-]/g, "-") })}
            />
          </label>
          <label>
            Description (what it does, then &ldquo;Use when&hellip;&rdquo;)
            <textarea
              rows={3}
              value={draft.description}
              onChange={(e) => setDraft({ ...draft, description: e.target.value })}
            />
          </label>
          <label>
            Instructions (Markdown)
            <textarea
              rows={8}
              value={draft.instructions}
              onChange={(e) => setDraft({ ...draft, instructions: e.target.value })}
            />
          </label>
          {problem && <p className="small error-text">{problem}</p>}
          <div className="row end">
            <button className="ghost" onClick={() => setDraft(null)}>
              Cancel
            </button>
            <button className="primary" onClick={save} disabled={!draft.name.trim()}>
              Save skill
            </button>
          </div>
        </div>
      ) : (
        <div className="row">
          <button
            className="ghost"
            onClick={() => setDraft({ original: null, name: "", description: "", instructions: "" })}
          >
            New skill
          </button>
        </div>
      )}
      {dir && <p className="muted small">Saved in {dir}. Each skill is a folder with a SKILL.md.</p>}
    </>
  );
}

const APPROVAL_LABELS: Record<ApprovalMode, string> = {
  ask: "Ask before every tool",
  allow_read_only: "Ask unless the tool is read-only",
  allow_all: "Never ask",
};

/** The editable form of a server: list fields as text. */
interface McpDraft {
  /** The server being edited, or null for a new one. */
  original: string | null;
  name: string;
  kind: "stdio" | "http";
  command: string;
  args: string;
  env: string;
  url: string;
  headers: string;
  approval: ApprovalMode;
}

const toDraft = (s: McpServerConfig): McpDraft => ({
  original: s.name,
  name: s.name,
  kind: s.transport,
  command: s.transport === "stdio" ? s.command : "",
  args: s.transport === "stdio" ? (s.args ?? []).join("\n") : "",
  env:
    s.transport === "stdio"
      ? Object.entries(s.env ?? {})
          .map(([k, v]) => `${k}=${v}`)
          .join("\n")
      : "",
  url: s.transport === "http" ? s.url : "",
  headers:
    s.transport === "http"
      ? Object.entries(s.headers ?? {})
          .map(([k, v]) => `${k}: ${v}`)
          .join("\n")
      : "",
  approval: s.approval,
});

const lines = (t: string) =>
  t
    .split("\n")
    .map((l) => l.trim())
    .filter(Boolean);

function pairs(t: string, sep: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const l of lines(t)) {
    const i = l.indexOf(sep);
    if (i > 0) out[l.slice(0, i).trim()] = l.slice(i + 1).trim();
  }
  return out;
}

function fromDraft(d: McpDraft, old?: McpServerConfig): McpServerConfig {
  const base = { name: d.name.trim(), enabled: old?.enabled ?? true, approval: d.approval, always_allow: old?.always_allow };
  return d.kind === "stdio"
    ? { ...base, transport: "stdio", command: d.command.trim(), args: lines(d.args), env: pairs(d.env, "=") }
    : { ...base, transport: "http", url: d.url.trim(), headers: pairs(d.headers, ":") };
}

const summary = (s: McpServerConfig) =>
  s.transport === "stdio" ? [s.command, ...(s.args ?? [])].join(" ") : s.url;

function StateChip({ status }: { status?: McpServerStatus }) {
  const state = status?.state ?? "idle";
  const label = {
    connected: `Connected · ${status?.tools.length ?? 0} tools`,
    failed: "Failed",
    disabled: "Off",
    idle: "Not connected",
  }[state];
  return <span className={`mcp-state ${state}`}>{label}</span>;
}

function ToolList({ status }: { status: McpServerStatus }) {
  return (
    <div className="mcp-tools">
      {status.server_info && (
        <div className="muted small">
          {status.server_info.name} {status.server_info.version} · MCP {status.protocol_version}
        </div>
      )}
      {status.tools.map((t) => (
        <div key={t.name} className="tools-row" title={t.description}>
          <code>{t.name}</code>
          {t.read_only && <span className="badge">read-only</span>}
          <span className="muted">{t.description.split("\n")[0]}</span>
        </div>
      ))}
    </div>
  );
}

/** MCP servers: listed with their state and tools; edits are saved with the dialog. */
function McpSection({
  servers,
  saved,
  onChange,
  onError,
}: {
  servers: McpServerConfig[];
  saved: McpServerConfig[];
  onChange: (s: McpServerConfig[]) => void;
  onError: (e: unknown) => void;
}) {
  const [status, setStatus] = useState<McpServerStatus[]>([]);
  const [connecting, setConnecting] = useState(false);
  const [open, setOpen] = useState<string | null>(null);
  const [draft, setDraft] = useState<McpDraft | null>(null);
  const [tested, setTested] = useState<McpServerStatus | null>(null);
  const [testing, setTesting] = useState(false);
  const [integrations, setIntegrations] = useState<Integration[]>([]);

  useEffect(() => {
    api.mcpStatus(false).then(setStatus).catch(onError);
    api.listIntegrations().then(setIntegrations).catch(onError);
  }, [onError]);

  const connectAll = async () => {
    setConnecting(true);
    try {
      setStatus(await api.mcpStatus(true));
    } catch (e) {
      onError(e);
    } finally {
      setConnecting(false);
    }
  };

  const reconnect = async (name: string) => {
    try {
      setStatus(await api.reconnectMcp(name));
    } catch (e) {
      onError(e);
    }
  };

  const test = async () => {
    if (!draft) return;
    setTesting(true);
    setTested(null);
    try {
      setTested(await api.testMcpServer(fromDraft(draft)));
    } catch (e) {
      onError(e);
    } finally {
      setTesting(false);
    }
  };

  const apply = () => {
    if (!draft) return;
    const old = servers.find((s) => s.name === draft.original);
    const next = fromDraft(draft, old);
    onChange(draft.original ? servers.map((s) => (s.name === draft.original ? next : s)) : [...servers, next]);
    setDraft(null);
    setTested(null);
  };

  const update = (name: string, patch: Partial<McpServerConfig>) =>
    onChange(servers.map((s) => (s.name === name ? ({ ...s, ...patch } as McpServerConfig) : s)));

  const unsaved = JSON.stringify(servers) !== JSON.stringify(saved);
  const draftValid =
    !!draft &&
    /^[A-Za-z0-9_-]{1,32}$/.test(draft.name.trim()) &&
    (draft.kind === "stdio" ? !!draft.command.trim() : /^https?:\/\//.test(draft.url.trim())) &&
    !servers.some((s) => s.name === draft.name.trim() && s.name !== draft.original);

  return (
    <>
      <p className="muted small">
        Add one below, or any other MCP server as a program the app starts (stdio) or a URL (Streamable HTTP). A thread gets the tools of the integrations turned on when it
        starts; models see them as <code>mcp__server__tool</code>.
      </p>
      <IntegrationPicker
        integrations={integrations}
        servers={servers}
        onAdd={(c) => onChange([...servers, c])}
      />
      <div className="mcp-subhead">Your integrations</div>
      <div className="skills-list">
        {servers.length === 0 && <p className="muted small">No servers yet.</p>}
        {servers.map((s) => {
          const st = status.find((x) => x.name === s.name);
          return (
            <div key={s.name} className="mcp-row">
              <div className="mcp-row-head">
                <label className="check" title="Turn this server on or off">
                  <input type="checkbox" checked={s.enabled} onChange={(e) => update(s.name, { enabled: e.target.checked })} />
                  <strong>{s.name}</strong>
                </label>
                <span className="badge">{s.transport === "stdio" ? "stdio" : "HTTP"}</span>
                <StateChip status={s.enabled ? st : { name: s.name, state: "disabled", tools: [] }} />
                <div className="skill-row-actions">
                  {st?.state === "connected" && (
                    <button className="ghost" onClick={() => setOpen(open === s.name ? null : s.name)}>
                      {open === s.name ? "Hide tools" : "Tools"}
                    </button>
                  )}
                  {s.enabled && saved.some((x) => x.name === s.name) && (
                    <button className="ghost" onClick={() => reconnect(s.name)}>
                      Reconnect
                    </button>
                  )}
                  <button
                    className="ghost"
                    onClick={() => {
                      setDraft(toDraft(s));
                      setTested(null);
                    }}
                  >
                    Edit
                  </button>
                  <button className="ghost" onClick={() => onChange(servers.filter((x) => x.name !== s.name))}>
                    Remove
                  </button>
                </div>
              </div>
              <div className="mcp-row-sub">
                <code className="mcp-cmd">{summary(s)}</code>
              </div>
              <div className="mcp-row-sub">
                <select
                  value={s.approval}
                  onChange={(e) => update(s.name, { approval: e.target.value as ApprovalMode })}
                >
                  {Object.entries(APPROVAL_LABELS).map(([v, l]) => (
                    <option key={v} value={v}>
                      {l}
                    </option>
                  ))}
                </select>
                {(s.always_allow?.length ?? 0) > 0 && (
                  <span className="muted small">
                    Always allowed: {s.always_allow!.join(", ")}{" "}
                    <button className="link" onClick={() => update(s.name, { always_allow: [] })}>
                      Reset
                    </button>
                  </span>
                )}
              </div>
              {st?.state === "failed" && st.error && <pre className="mcp-error">{st.error}</pre>}
              {open === s.name && st && <ToolList status={st} />}
            </div>
          );
        })}
      </div>

      {draft ? (
        <div className="skill-editor">
          <label>
            Name (letters, digits, - and _)
            <input placeholder="github" value={draft.name} onChange={(e) => setDraft({ ...draft, name: e.target.value })} />
          </label>
          <div className="row">
            <label className="check">
              <input type="radio" checked={draft.kind === "stdio"} onChange={() => setDraft({ ...draft, kind: "stdio" })} />
              Start a program (stdio)
            </label>
            <label className="check">
              <input type="radio" checked={draft.kind === "http"} onChange={() => setDraft({ ...draft, kind: "http" })} />
              Connect to a URL (HTTP)
            </label>
          </div>
          {draft.kind === "stdio" ? (
            <>
              <label>
                Command
                <input placeholder="npx" value={draft.command} onChange={(e) => setDraft({ ...draft, command: e.target.value })} />
              </label>
              <label>
                Arguments, one per line
                <textarea
                  rows={3}
                  placeholder={"-y\n@modelcontextprotocol/server-everything"}
                  value={draft.args}
                  onChange={(e) => setDraft({ ...draft, args: e.target.value })}
                />
              </label>
              <label>
                Environment, one NAME=value per line
                <textarea rows={2} value={draft.env} onChange={(e) => setDraft({ ...draft, env: e.target.value })} />
              </label>
            </>
          ) : (
            <>
              <label>
                URL
                <input placeholder="https://example.com/mcp" value={draft.url} onChange={(e) => setDraft({ ...draft, url: e.target.value })} />
              </label>
              <label>
                Headers, one Name: value per line
                <textarea
                  rows={2}
                  placeholder="Authorization: Bearer …"
                  value={draft.headers}
                  onChange={(e) => setDraft({ ...draft, headers: e.target.value })}
                />
              </label>
            </>
          )}
          <label>
            Approval
            <select value={draft.approval} onChange={(e) => setDraft({ ...draft, approval: e.target.value as ApprovalMode })}>
              {Object.entries(APPROVAL_LABELS).map(([v, l]) => (
                <option key={v} value={v}>
                  {l}
                </option>
              ))}
            </select>
          </label>
          {tested &&
            (tested.state === "connected" ? (
              <div className="mcp-tested ok">
                Connected. {tested.tools.length} tools:
                <ToolList status={tested} />
              </div>
            ) : (
              <pre className="mcp-error">{tested.error}</pre>
            ))}
          <div className="row end">
            <button className="ghost" onClick={test} disabled={!draftValid || testing}>
              {testing ? "Testing…" : "Test connection"}
            </button>
            <button className="ghost" onClick={() => (setDraft(null), setTested(null))}>
              Cancel
            </button>
            <button className="primary" onClick={apply} disabled={!draftValid}>
              {draft.original ? "Update server" : "Add server"}
            </button>
          </div>
        </div>
      ) : (
        <div className="row">
          <button
            className="ghost"
            onClick={() =>
              setDraft({ original: null, name: "", kind: "stdio", command: "", args: "", env: "", url: "", headers: "", approval: "ask" })
            }
          >
            Add custom server
          </button>
          {servers.some((s) => s.enabled) && (
            <button className="ghost" onClick={connectAll} disabled={connecting || unsaved}>
              {connecting ? "Connecting…" : "Connect all"}
            </button>
          )}
        </div>
      )}
      <p className="muted small">
        {unsaved
          ? "Save to apply your changes. "
          : ""}
        New threads get the servers' tools; existing threads keep the tools they started with. Headers and environment
        values are stored in plain text, like API keys.
      </p>
    </>
  );
}

/** The built-in integrations: one click to add, after a folder or token if one is needed. */
function IntegrationPicker({
  integrations,
  servers,
  onAdd,
}: {
  integrations: Integration[];
  servers: McpServerConfig[];
  onAdd: (c: McpServerConfig) => void;
}) {
  const [open, setOpen] = useState<string | null>(null);
  const [values, setValues] = useState<Record<string, string>>({});
  const [problem, setProblem] = useState<string | null>(null);

  const add = async (i: Integration) => {
    try {
      onAdd(await api.integrationConfig(i.id, values));
      setOpen(null);
      setValues({});
      setProblem(null);
    } catch (e) {
      setProblem(String(e));
    }
  };

  return (
    <div className="integrations">
      {integrations.map((i) => {
        const added = servers.some((s) => s.name === i.id);
        const editing = open === i.id;
        return (
          <div key={i.id} className={`integration ${added ? "added" : ""} ${editing ? "editing" : ""}`}>
            <div className="integration-head">
              <strong>{i.title}</strong>
              {i.requires && <span className="badge">{i.requires}</span>}
              {added ? (
                <span className="integration-added">Added</span>
              ) : (
                <button
                  className="ghost"
                  onClick={() => {
                    setProblem(null);
                    setValues({});
                    if (i.fields.length) setOpen(editing ? null : i.id);
                    else add(i);
                  }}
                >
                  {editing ? "Cancel" : "Add"}
                </button>
              )}
            </div>
            <div className="integration-desc">{i.description}</div>
            {!i.available && i.install_hint && <div className="integration-warn">{i.install_hint}</div>}
            {editing && (
              <div className="integration-form">
                {i.fields.map((f) => (
                  <label key={f.key}>
                    {f.label}
                    <input
                      type={f.secret ? "password" : "text"}
                      autoComplete="off"
                      placeholder={f.placeholder}
                      value={values[f.key] ?? ""}
                      onChange={(e) => setValues((v) => ({ ...v, [f.key]: e.target.value }))}
                    />
                    {f.help && <span className="muted small">{f.help}</span>}
                  </label>
                ))}
                {problem && <p className="small error-text">{problem}</p>}
                <div className="row end">
                  <button className="primary" onClick={() => add(i)}>
                    Add {i.title}
                  </button>
                </div>
              </div>
            )}
          </div>
        );
      })}
    </div>
  );
}
