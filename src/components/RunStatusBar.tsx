import { useState } from "react";
import { CheckCircle2, Compass, Loader2, ShieldCheck, Terminal, Workflow, XCircle } from "lucide-react";
import type { Plan, VerificationResult } from "../api";
import AgentBadge from "./AgentBadge";
import { inline } from "./Markdown";
import VerificationLogModal, { formatDuration, type LiveVerifyCommand } from "./VerificationLogModal";

export interface RunActivity {
  planId: string;
  position: number;
  title: string;
  worker: string;
  attempt: number;
}

export interface VerificationProgress {
  planId: string;
  total: number;
  current: LiveVerifyCommand | null;
  results: VerificationResult[];
}

interface Props {
  plan: Plan;
  activity: RunActivity | null;
  verification?: VerificationProgress | null;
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
 * on which step, live per-command verification progress, and a structured card
 * when Daihon or the overseer course-corrected.
 */
export default function RunStatusBar({ plan, activity, verification = null, correction, daihonHeadline }: Props) {
  const [verifyModalOpen, setVerifyModalOpen] = useState(false);
  const total = plan.steps.length || 1;
  const done = plan.steps.filter((s) => s.status === "completed").length;
  const verifying = plan.status === "verifying";
  const activeVerify = verifying && verification && verification.planId === plan.id ? verification : null;
  const pct =
    activeVerify && activeVerify.total > 0
      ? Math.round((activeVerify.results.length / activeVerify.total) * 100)
      : Math.round((done / total) * 100);
  const daihon = daihonHeadline ? splitDaihonHeadline(daihonHeadline) : null;
  const passedCount = activeVerify ? activeVerify.results.filter((r) => r.success).length : 0;
  const failedCount = activeVerify ? activeVerify.results.length - passedCount : 0;
  const hasVerifyDetails = Boolean(activeVerify && (activeVerify.current || activeVerify.results.length > 0));

  return (
    <div className="run-status" role="status" aria-label="自律実行の状況" data-testid="run-status">
      <div className="run-status-main">
        {verifying ? (
          <>
            <ShieldCheck size={14} aria-hidden="true" />
            <span>
              {activeVerify && activeVerify.total > 0
                ? `成果物を検証しています（${activeVerify.results.length}/${activeVerify.total}）`
                : "成果物を検証しています…"}
            </span>
            {hasVerifyDetails && (
              <button
                type="button"
                className="run-verify-open-btn"
                onClick={() => setVerifyModalOpen(true)}
              >
                <Terminal size={11} aria-hidden="true" />
                検証ログを見る
                {passedCount > 0 && <span className="ok-num">✓{passedCount}</span>}
                {failedCount > 0 && <span className="ng-num">×{failedCount}</span>}
              </button>
            )}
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

      {hasVerifyDetails && activeVerify && (
        <div className="run-verify-live" data-testid="run-verify-live">
          {activeVerify.current && (
            <div className="run-verify-current">
              <Loader2 size={12} className="spin" aria-hidden="true" />
              <span className="run-verify-idx">
                {activeVerify.current.index}/{activeVerify.current.total}
              </span>
              <code className="truncate">{activeVerify.current.command}</code>
            </div>
          )}
          {activeVerify.results.length > 0 && (
            <ul className="run-verify-chips">
              {activeVerify.results.map((r, i) => (
                <li key={`${r.command}-${i}`}>
                  <button
                    type="button"
                    className={`run-verify-chip ${r.success ? "ok" : "ng"}`}
                    onClick={() => setVerifyModalOpen(true)}
                    title={`${r.command}（クリックして出力を表示）`}
                  >
                    {r.success ? (
                      <CheckCircle2 size={11} aria-hidden="true" />
                    ) : (
                      <XCircle size={11} aria-hidden="true" />
                    )}
                    <code className="truncate">{r.command}</code>
                    <span className="run-verify-dur">{formatDuration(r.duration_ms)}</span>
                  </button>
                </li>
              ))}
            </ul>
          )}
        </div>
      )}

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

      {activeVerify && (
        <VerificationLogModal
          open={verifyModalOpen}
          results={activeVerify.results}
          running={activeVerify.current}
          onClose={() => setVerifyModalOpen(false)}
        />
      )}
    </div>
  );
}
