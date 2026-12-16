import { useState } from "react";
import {
  EFFORTS,
  TIERS,
  isAllowed,
  type DecisionBackend,
  type DecisionSettings,
  type Effort,
  type ProviderStatus,
  type Settings,
} from "../types";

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
    setDraft((d) => {
      const next = { ...d, allowed_models: allowed };
      return {
        ...next,
        // Keep the default and decision models pointing at allowed models.
        default_model: isAllowed(next, d.default_model) ? d.default_model : allowed[0],
        decision: { ...d.decision, model: isAllowed(next, d.decision.model) ? d.decision.model : allowed[0] },
      };
    });

  const setDecision = (patch: Partial<DecisionSettings>) =>
    setDraft((d) => ({ ...d, decision: { ...d.decision, ...patch } }));

  const modelOptions = (allowedOnly: boolean) =>
    allModels.map((m) => (
      <option key={m.id} value={m.id} disabled={allowedOnly && !isAllowed(draft, m.id)}>
        {m.display_name}
        {isAllowed(draft, m.id) ? "" : allowedOnly ? " (not allowed)" : " (not allowed)"}
      </option>
    ));
  const effortOptions = EFFORTS.map((e) => (
    <option key={e} value={e}>
      {e} effort
    </option>
  ));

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

        <fieldset>
          <legend>Decision model</legend>
          <p className="muted small">
            A small, fast model that makes quick calls so the expensive models only run when they're worth it. In an
            Auto thread it picks a tier for each turn. Agents can also ask it with the decide tool.
          </p>
          <label>
            Decides with
            <select
              value={draft.decision.backend}
              onChange={(e) => setDecision({ backend: e.target.value as DecisionBackend })}
            >
              <option value="model">A chat model, asked for JSON</option>
              <option value="decisions_api">A dedicated decision model (Decisions API)</option>
            </select>
          </label>
          {draft.decision.backend === "decisions_api" && (
            <>
              <label>
                Decision model id
                <input
                  value={draft.decision.decisions_model}
                  placeholder="typesafe/jev-1.14"
                  onChange={(e) => setDecision({ decisions_model: e.target.value })}
                />
              </label>
              <div className="row">
                <label className="grow">
                  API key
                  <input
                    type="password"
                    autoComplete="off"
                    placeholder="Uses $OPENROUTER_API_KEY when empty"
                    value={draft.decision.decisions_api.api_key ?? ""}
                    onChange={(e) =>
                      setDecision({
                        decisions_api: { ...draft.decision.decisions_api, api_key: e.target.value || undefined },
                      })
                    }
                  />
                </label>
                <label className="grow">
                  Endpoint (optional)
                  <input
                    placeholder="https://openrouter.ai/api/v1"
                    value={draft.decision.decisions_api.base_url ?? ""}
                    onChange={(e) =>
                      setDecision({
                        decisions_api: { ...draft.decision.decisions_api, base_url: e.target.value || undefined },
                      })
                    }
                  />
                </label>
              </div>
              <p className="muted small">
                Jev (TypeSafe, on OpenRouter) answers with probabilities instead of text. It routes Auto threads and
                answers quick decide calls that have options. If it fails, the chat model below decides instead.
              </p>
            </>
          )}
          <label>
            {draft.decision.backend === "decisions_api" ? "Fallback chat model" : "Decision model"}
            <div className="row">
              <select value={draft.decision.model} onChange={(e) => setDecision({ model: e.target.value })}>
                {modelOptions(true)}
              </select>
              <select
                value={draft.decision.effort}
                onChange={(e) => setDecision({ effort: e.target.value as Effort })}
              >
                {effortOptions}
              </select>
            </div>
          </label>
          <div className="tier-grid">
            {TIERS.map((t) => (
              <TierRow
                key={t}
                name={t}
                target={draft.decision[t]}
                modelOptions={modelOptions(false)}
                effortOptions={effortOptions}
                onChange={(target) => setDecision({ [t]: target })}
              />
            ))}
          </div>
          <label className="check">
            <input
              type="checkbox"
              checked={draft.decision.auto_route_new_threads}
              onChange={(e) => setDecision({ auto_route_new_threads: e.target.checked })}
            />
            Start new threads in Auto
          </label>
          <label className="check">
            <input
              type="checkbox"
              checked={draft.decision.decide_tool}
              onChange={(e) => setDecision({ decide_tool: e.target.checked })}
            />
            Give agents the decide tool (quick: decision model; careful: the Smart tier)
          </label>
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

const TIER_HINTS = {
  fast: "Fast: greetings, quick answers, routine tool use",
  balanced: "Balanced: everyday work",
  smart: "Smart: hard reasoning, design, high stakes",
} as const;

function TierRow({
  name,
  target,
  modelOptions,
  effortOptions,
  onChange,
}: {
  name: keyof typeof TIER_HINTS;
  target: { model: string; effort: Effort };
  modelOptions: React.ReactNode;
  effortOptions: React.ReactNode;
  onChange: (t: { model: string; effort: Effort }) => void;
}) {
  return (
    <>
      <span className="tier-name small" title={TIER_HINTS[name]}>
        {TIER_HINTS[name].split(":")[0]}
      </span>
      <select value={target.model} onChange={(e) => onChange({ ...target, model: e.target.value })}>
        {modelOptions}
      </select>
      <select value={target.effort} onChange={(e) => onChange({ ...target, effort: e.target.value as Effort })}>
        {effortOptions}
      </select>
    </>
  );
}
