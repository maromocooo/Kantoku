const AGENT_LABEL: Record<string, string> = {
  claude: "claude",
  codex: "codex",
  agy: "agy",
};

/**
 * Colour-coded badge for a worker agent (claude / codex / agy). With `role`
 * (e.g. `担当`) it reads `担当: claude`, making the division of labour explicit.
 */
export default function AgentBadge({ agent, role }: { agent: string | null | undefined; role?: string }) {
  const key = agent && AGENT_LABEL[agent] ? agent : "none";
  const name = agent ?? "未割当";
  return (
    <span
      className={`agent-badge agent-${key}${role ? " with-role" : ""}`}
      data-agent={key}
      title={role ? `${role}エージェント: ${name}` : undefined}
    >
      <span className="agent-dot" aria-hidden="true" />
      {role ? `${role}: ${name}` : name}
    </span>
  );
}
