import { Compass, Loader2, ShieldCheck, Workflow } from "lucide-react";
import type { Plan } from "../api";
import AgentBadge from "./AgentBadge";
import { inline } from "./Markdown";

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

/** Split `"[P0] タイトル (`id`) — 停止: Step 1..."` into headline + stop detail. */
function splitDaihonHeadline(headline: string): { summary: string; stopDetail: string | null } {
  const m = headline.match(/^([\s\S]+?)\s+—\s+停止[:：]\s*([\s\S]+)$/);
  if (!m) return { summary: headline, stopDetail: null };
  return { summary: m[1].trim(), stopDetail: m[2].trim() };
}

/**
 * Quiet progress strip shown while a plan runs autonomously: which worker is
 * on which step, overall progress, and a structured card when Daihon or the
 * overseer course-corrected. Raw worker logs never go into the chat.
 */
export default function RunStatusBar({ plan, activity, correction, daihonHeadline }: Props) {
  const total = plan.steps.length || 1;
  const done = plan.steps.filter((s) => s.status === "completed").length;
  const verifying = plan.status === "verifying";
  const pct = Math.round((done / total) * 100);
  const daihon = daihonHeadline ? splitDaihonHeadline(daihonHeadline) : null;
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
      {(correction || daihon) && (
        <div className="run-status-notes">
          {correction && (
            <div className="run-note correction" data-testid="correction-badge">
              <span className="run-note-icon" aria-hidden="true">
                <Compass size={13} />
              </span>
              <div className="run-note-body">
                <span className="run-note-label">軌道修正:</span> {inline(correction)}
              </div>
            </div>
          )}
          {daihon && (
            <div className="run-note daihon" data-testid="daihon-note">
              <span className="run-note-icon" aria-hidden="true">
                <Workflow size={13} />
              </span>
              <div className="run-note-body">
                <div className="run-note-line">
                  <span className="run-note-label">Daihon:</span> {inline(daihon.summary)}
                </div>
                {daihon.stopDetail && (
                  <div className="run-note-stop">
                    <span className="run-stop-tag">停止</span>
                    <span className="run-stop-detail">{inline(daihon.stopDetail)}</span>
                  </div>
                )}
              </div>
            </div>
          )}
        </div>
      )}
    </div>
  );
}
