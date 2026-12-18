import { useEffect, useState } from "react";
import type { Goal, GoalAction, GoalCheck, PlanStep, Verdict } from "../types";

const STATUS_LABEL: Record<Goal["status"], string> = {
  active: "Working",
  paused: "Paused",
  met: "Goal met",
  impossible: "Can't be met",
  budget_limited: "Out of turns",
};

const STEP_ICON: Record<PlanStep["status"], string> = {
  pending: "○",
  in_progress: "◐",
  done: "✓",
  blocked: "!",
};

export const VERDICT_LABEL: Record<Verdict, string> = {
  met: "Met",
  not_met: "Not met yet",
  impossible: "Impossible",
};

/** "4m", "1h 12m": how long the goal has run. */
function elapsed(from: string, to?: string) {
  const ms = (to ? Date.parse(to) : Date.now()) - Date.parse(from);
  const m = Math.max(0, Math.round(ms / 60000));
  if (m < 1) return "under a minute";
  if (m < 60) return `${m}m`;
  return `${Math.floor(m / 60)}h ${m % 60}m`;
}

/**
 * The thread's goal, above the conversation: its condition, the plan the
 * model recorded, the evaluator's latest check and the controls.
 */
export function GoalPanel({
  goal,
  titles,
  roles,
  onOpenThread,
  onAction,
}: {
  goal: Goal;
  titles: Map<string, string>;
  roles: Map<string, string>;
  onOpenThread: (id: string) => void;
  onAction: (action: GoalAction) => void;
}) {
  const [open, setOpen] = useState(true);
  const [showChecks, setShowChecks] = useState(false);
  // Re-render each minute so the running time stays current.
  const [, tick] = useState(0);
  useEffect(() => {
    if (goal.status !== "active") return;
    const id = setInterval(() => tick((n) => n + 1), 60000);
    return () => clearInterval(id);
  }, [goal.status]);

  const done = goal.plan.filter((s) => s.status === "done").length;
  const last: GoalCheck | undefined = goal.checks[goal.checks.length - 1];
  const ended = goal.status === "met" || goal.status === "impossible" || goal.status === "budget_limited";

  return (
    <section className={`goal-panel ${goal.status}`} aria-label="Goal">
      <div className="goal-head">
        <button className="goal-toggle" onClick={() => setOpen((o) => !o)} aria-expanded={open}>
          <span className="goal-mark" aria-hidden>
            ◎
          </span>
          Goal
        </button>
        <span className={`goal-status ${goal.status}`}>{STATUS_LABEL[goal.status]}</span>
        <span className="muted small goal-meta">
          {goal.checks.length > 0 ? `Turn ${goal.turns} of ${goal.max_turns}` : `Up to ${goal.max_turns} turns`}
          {goal.plan.length > 0 && ` · ${done} of ${goal.plan.length} steps done`}
          {` · ${elapsed(goal.started_at, goal.ended_at)}`}
        </span>
        <div className="goal-actions">
          {goal.status === "active" && (
            <button className="ghost small" onClick={() => onAction("pause")} title="Finish the current turn, then stop">
              Pause
            </button>
          )}
          {(goal.status === "paused" || goal.status === "budget_limited") && (
            <button className="ghost small" onClick={() => onAction("resume")} title="Start working on it again">
              Resume
            </button>
          )}
          <button
            className="ghost small"
            onClick={() => onAction("clear")}
            title={ended ? "Remove the goal from this thread" : "Stop and remove the goal"}
          >
            {ended ? "Dismiss" : "Clear"}
          </button>
        </div>
      </div>
      {open && (
        <div className="goal-body">
          <p className="goal-condition">{goal.condition}</p>
          {goal.status_reason && <p className="goal-reason small">{goal.status_reason}</p>}
          {goal.plan.length > 0 ? (
            <ol className="goal-plan">
              {goal.plan.map((s, i) => (
                <li key={i} className={`goal-step ${s.status}`}>
                  <span className="goal-step-icon" aria-label={s.status.replace("_", " ")}>
                    {STEP_ICON[s.status]}
                  </span>
                  <div className="goal-step-text">
                    <span className="goal-step-title">{s.title}</span>
                    {s.thread_id && (
                      <button className="link thread-link small" onClick={() => onOpenThread(s.thread_id!)}>
                        {roles.get(s.thread_id) ?? titles.get(s.thread_id) ?? "sub-thread"}
                      </button>
                    )}
                    {s.note && <div className="muted small goal-step-note">{s.note}</div>}
                  </div>
                </li>
              ))}
            </ol>
          ) : (
            goal.status === "active" && <p className="muted small">Planning: the plan shows here once it is recorded.</p>
          )}
          {last && (
            <div className="goal-check-line small">
              <span className={`verdict ${last.verdict}`}>{VERDICT_LABEL[last.verdict]}</span>
              <span>{last.reason || "No reason given."}</span>
              <button className="link small" onClick={() => setShowChecks((s) => !s)}>
                {showChecks ? "Hide checks" : `All ${goal.checks.length} check${goal.checks.length > 1 ? "s" : ""}`}
              </button>
            </div>
          )}
          {showChecks && (
            <ol className="goal-checks small">
              {goal.checks.map((c) => (
                <li key={c.turn}>
                  <span className="muted">Turn {c.turn}</span>{" "}
                  <span className={`verdict ${c.verdict}`}>{VERDICT_LABEL[c.verdict]}</span> {c.reason}
                  <span className="muted"> · judged by {c.model}</span>
                </li>
              ))}
            </ol>
          )}
        </div>
      )}
    </section>
  );
}
