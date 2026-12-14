import { useState } from "react";
import { isAllowed, type ProviderStatus, type Settings } from "../types";

interface Props {
  settings: Settings;
  providers: ProviderStatus[];
  onClose: () => void;
  onSave: (s: Settings) => void;
}

export function SettingsDialog({ settings, providers, onClose, onSave }: Props) {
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
