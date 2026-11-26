const AGENT_LABEL: Record<string, string> = {
  claude: "claude",
  codex: "codex",
  agy: "agy",
};

/** Colour-coded badge for a worker agent (claude / codex / agy). */
export default function AgentBadge({ agent }: { agent: string | null | undefined }) {
  const key = agent && AGENT_LABEL[agent] ? agent : "none";
  return (
    <span className={`agent-badge agent-${key}`} data-agent={key}>
      <span className="agent-dot" aria-hidden="true" />
      {agent ?? "未割当"}
    </span>
  );
}
