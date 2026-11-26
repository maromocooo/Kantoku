import { Compass, Loader2, ShieldCheck } from "lucide-react";
import type { Plan } from "../api";
import AgentBadge from "./AgentBadge";

export interface RunActivity {
  planId: string;
  position: number;
  title: string;
  worker: string;
  attempt: number;
}

interface Props {
  plan: Plan;
  activity: RunActivity | null;
  correction: string | null;
  daihonHeadline: string | null;
}

/**
 * Quiet progress strip shown while a plan runs autonomously: which worker is
 * on which step, overall progress, and a short badge when Daihon or the
 * overseer course-corrected. Raw worker logs never go into the chat.
 */
export default function RunStatusBar({ plan, activity, correction, daihonHeadline }: Props) {
  const total = plan.steps.length || 1;
  const done = plan.steps.filter((s) => s.status === "completed").length;
  const verifying = plan.status === "verifying";
  const pct = Math.round((done / total) * 100);
  return (
    <div className="run-status" role="status" aria-label="自律実行の状況" data-testid="run-status">
      <div className="run-status-main">
        {verifying ? (
          <>
            <ShieldCheck size={14} aria-hidden="true" />
            <span>成果物を検証しています…</span>
          </>
        ) : activity ? (
          <>
            <Loader2 size={14} className="spin" aria-hidden="true" />
            <AgentBadge agent={activity.worker} />
            <span className="run-step">
              Step {activity.position}/{total}「{activity.title}」
              {activity.attempt > 1 && <span className="muted">（再試行 {activity.attempt}）</span>}
            </span>
          </>
        ) : (
          <>
            <Loader2 size={14} className="spin" aria-hidden="true" />
            <span>次のステップを準備しています…</span>
          </>
        )}
        <span className="run-count">
          {done}/{total}
        </span>
      </div>
      <div className="progress" aria-hidden="true">
        <div className="progress-fill" style={{ width: `${pct}%` }} />
      </div>
      {(correction || daihonHeadline) && (
        <div className="run-status-notes">
          {correction && (
            <span className="note-badge correction" data-testid="correction-badge">
              <Compass size={12} aria-hidden="true" /> 軌道修正: {correction}
            </span>
          )}
          {daihonHeadline && <span className="note-badge daihon">Daihon: {daihonHeadline}</span>}
        </div>
      )}
    </div>
  );
}
