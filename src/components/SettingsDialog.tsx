import { useEffect, useState } from "react";
import { api } from "../api";
import { isAllowed, type ProviderStatus, type Settings, type SkillInfo } from "../types";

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

  return (
    <div className="overlay" onClick={onClose}>
      <div className="dialog" onClick={(e) => e.stopPropagation()}>
        <h2>Settings</h2>

        <label>
          Default model for new threads
          <select
            value={`${draft.default_provider}::${draft.default_model}`}
            onChange={(e) => {
              const [p, m] = e.target.value.split("::");
              setDraft({ ...draft, default_provider: p, default_model: m });
            }}
          >
            {providers.map((p) => (
              <optgroup key={p.id} label={p.display_name}>
                {p.models.map((m) => (
                  <option key={m.id} value={`${p.id}::${m.id}`} disabled={!isAllowed(draft, m.id)}>
                    {m.display_name}
                    {isAllowed(draft, m.id) ? "" : " (not allowed)"}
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
                    disabled={draft.allowed_models.length === 1 && draft.allowed_models[0] === m.id}
                    onChange={(e) =>
                      setAllowed(
                        e.target.checked
                          ? [...draft.allowed_models, m.id]
                          : draft.allowed_models.filter((x) => x !== m.id),
                      )
                    }
                  />
                  {m.display_name}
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

        <fieldset>
          <legend>Threads working together</legend>
          <label className="check">
            <input
              type="checkbox"
              checked={draft.thread_tools}
              onChange={(e) => setDraft({ ...draft, thread_tools: e.target.checked })}
            />
            Give threads the status board, sub-threads and the shared log
          </label>
          <label>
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
            Each time a thread starts a turn in another thread (a sub-thread's task, a report back, a message between
            primaries) it uses one. When they run out, messages are still delivered but nothing else starts.
          </p>
        </fieldset>

        <SkillsSection skills={skills} onChanged={onSkillsChanged} onError={onError} />

        <label>
          Default system prompt
          <textarea
            rows={3}
            value={draft.default_system_prompt ?? ""}
            onChange={(e) => setDraft({ ...draft, default_system_prompt: e.target.value || undefined })}
          />
        </label>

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
            <p className="muted small">
              {p.problem ? `Not ready: ${p.problem}.` : "Ready."} Keys are stored in plain text in the app's data
              folder.
            </p>
          </fieldset>
        ))}

        <div className="row end">
          <button className="ghost" onClick={onClose}>
            Cancel
          </button>
          <button className="primary" onClick={() => onSave(draft)}>
            Save
          </button>
        </div>
      </div>
    </div>
  );
}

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
    <fieldset>
      <legend>Skills</legend>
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
    </fieldset>
  );
}
