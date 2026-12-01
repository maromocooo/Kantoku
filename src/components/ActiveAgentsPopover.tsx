import { useEffect, useRef, useState } from "react";
import { Activity, Bot, ChevronDown, ScrollText, Search, Server, ShieldCheck, Sparkles, Workflow } from "lucide-react";
import type { ActiveAgent, AgentRole } from "../api";
import AgentBadge from "./AgentBadge";
import { formatElapsed } from "./RuntimeLogDrawer";

const ROLE_META: Record<AgentRole, { label: string; cls: string }> = {
  overseer: { label: "俯瞰", cls: "role-overseer" },
  worker: { label: "作業", cls: "role-worker" },
  subagent: { label: "裏調査", cls: "role-subagent" },
  verify: { label: "検証", cls: "role-verify" },
  daihon: { label: "Daihon", cls: "role-daihon" },
};

function RoleIcon({ role }: { role: AgentRole }) {
  if (role === "overseer") return <Sparkles size={11} aria-hidden="true" />;
  if (role === "subagent") return <Search size={11} aria-hidden="true" />;
  if (role === "verify") return <ShieldCheck size={11} aria-hidden="true" />;
  if (role === "daihon") return <Workflow size={11} aria-hidden="true" />;
  return <Bot size={11} aria-hidden="true" />;
}

function isNamedWorker(agent: string): boolean {
  return agent === "claude" || agent === "codex" || agent === "agy";
}

function elapsedSince(startedAt: string, nowMs: number): string {
  const t = Date.parse(startedAt);
  if (Number.isNaN(t)) return "0s";
  return formatElapsed((nowMs - t) / 1000);
}

function quietSeconds(iso: string | null | undefined, nowMs: number): number | null {
  if (!iso) return null;
  const t = Date.parse(iso);
  if (Number.isNaN(t)) return null;
  return Math.max(0, Math.floor((nowMs - t) / 1000));
}

interface Props {
  agents: ActiveAgent[];
  onInspectLogs: (agent: ActiveAgent) => void;
}

/**
 * Always-visible header indicator showing how many real agent / tool
 * processes are currently running under Kantoku. Hover shows a concise
 * summary tooltip; clicking opens a detail popover with per-agent tasks,
 * elapsed timers and one-click jump to that agent's runtime log tab.
 */
export default function ActiveAgentsPopover({ agents, onInspectLogs }: Props) {
  const [open, setOpen] = useState(false);
  const [now, setNow] = useState(() => Date.now());
  const wrapRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open && agents.length === 0) return;
    setNow(Date.now());
    const id = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(id);
  }, [open, agents.length]);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpen(false);
    };
    const onPointerDown = (e: MouseEvent) => {
      if (wrapRef.current && !wrapRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    };
    window.addEventListener("keydown", onKey);
    document.addEventListener("mousedown", onPointerDown);
    return () => {
      window.removeEventListener("keydown", onKey);
      document.removeEventListener("mousedown", onPointerDown);
    };
  }, [open]);

  const count = agents.length;
  const hoverSummary =
    count === 0
      ? "現在稼働中のエージェントはありません（クリックして確認）"
      : agents
          .map((a) => `[${ROLE_META[a.role]?.label ?? a.role}/${a.agent}] ${a.project_name ? `${a.project_name}: ` : ""}${a.task}`)
          .join("\n");

  const previewAgents = Array.from(new Set(agents.map((a) => a.agent))).slice(0, 2);

  return (
    <div className="active-agents-wrap" ref={wrapRef}>
      <button
        type="button"
        className={`active-agents-pill${count > 0 ? " busy" : ""}${open ? " open" : ""}`}
        data-testid="active-agents-trigger"
        aria-expanded={open}
        aria-haspopup="dialog"
        title={hoverSummary}
        onClick={() => setOpen((v) => !v)}
      >
        <span className="active-agents-dot" aria-hidden="true" />
        <Activity size={12} aria-hidden="true" />
        <span className="active-agents-label">{count > 0 ? `稼働中 ${count}台` : "稼働中 0"}</span>
        {previewAgents.length > 0 && (
          <span className="active-agents-preview">
            {previewAgents.join("・")}
            {count > previewAgents.length ? "…" : ""}
          </span>
        )}
        <ChevronDown size={12} className="active-agents-caret" aria-hidden="true" />
      </button>

      {open && (
        <div
          className="active-agents-popover"
          role="dialog"
          aria-label="稼働中のエージェント"
          data-testid="active-agents-popover"
        >
          <header className="active-agents-pop-head">
            <span className="active-agents-pop-title">稼働中のエージェント</span>
            <span className="chip">{count} 台</span>
          </header>

          {count === 0 ? (
            <p className="active-agents-empty">
              現在 Kantoku の配下で動いているエージェント・サブプロセスはありません。
            </p>
          ) : (
            <ul className="active-agents-list">
              {agents.map((a) => {
                const role = ROLE_META[a.role] ?? { label: a.role, cls: "role-worker" };
                const idleSec = quietSeconds(a.last_activity_at, now);
                const isQuiet = idleSec !== null && idleSec >= 180;
                return (
                  <li key={a.id} className="active-agent-row">
                    <div className="active-agent-top">
                      <span className={`active-role-badge ${role.cls}`}>
                        <RoleIcon role={a.role} />
                        {role.label}
                      </span>
                      {isNamedWorker(a.agent) ? (
                        <AgentBadge agent={a.agent} />
                      ) : (
                        <code className="active-agent-tool">{a.agent}</code>
                      )}
                      {a.runner_mode === "daemon" && (
                        <span className="active-mode-tag" title="バックグラウンドデーモンで実行中">
                          <Server size={10} aria-hidden="true" /> デーモン
                        </span>
                      )}
                      <span className="active-agent-elapsed">{elapsedSince(a.started_at, now)}</span>
                    </div>
                    <p className="active-agent-task">
                      {a.project_name && <span className="active-agent-project">{a.project_name}</span>}
                      <span>{a.task}</span>
                    </p>
                    {(a.last_activity || idleSec !== null) && (
                      <p
                        className={`active-agent-activity${isQuiet ? " is-quiet" : ""}`}
                        data-testid="active-agent-activity"
                      >
                        {idleSec !== null && (
                          <span className="active-agent-last-time">
                            {isQuiet
                              ? `無出力 ${formatElapsed(idleSec)}`
                              : `最終活動 ${formatElapsed(idleSec)}前`}
                          </span>
                        )}
                        {a.last_activity && <span className="active-agent-last-msg">{a.last_activity}</span>}
                      </p>
                    )}
                    <div className="active-agent-actions">
                      <button
                        type="button"
                        className="active-agent-log-btn"
                        onClick={() => {
                          setOpen(false);
                          onInspectLogs(a);
                        }}
                      >
                        <ScrollText size={11} aria-hidden="true" />
                        このエージェントのログを見る
                      </button>
                    </div>
                  </li>
                );
              })}
            </ul>
          )}
        </div>
      )}
    </div>
  );
}
