/**
 * A thread's role in its family: "Orchestrator" for a primary thread,
 * "Sub-thread N" for the sub-threads it started. Shown next to thread names
 * so it's easy to follow who said what.
 */
export function RoleBadge({ role }: { role?: string }) {
  if (!role) return null;
  const kind = role === "Orchestrator" ? "orch" : "sub";
  return <span className={`role-badge ${kind}`}>{role}</span>;
}
