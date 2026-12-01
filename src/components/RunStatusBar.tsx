import { useState } from "react";
import { CheckCircle2, Compass, Eye, Layers, ListChecks, Loader2, ShieldCheck, Terminal, Workflow, XCircle } from "lucide-react";
import { planDetails, type Plan, type VerificationResult } from "../api";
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
  onOpenPartsBoard?: () => void;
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
export default function RunStatusBar({
  plan,
  activity,
  verification = null,
  correction,
  daihonHeadline,
  onOpenPartsBoard,
}: Props) {
  const [verifyModalOpen, setVerifyModalOpen] = useState(false);
  const details = planDetails(plan);
  const parts = details.execution_strategy === "parallel_parts" ? (details.parts ?? []) : [];
  const capabilities = details.capabilities ?? [];
  const capPassed = capabilities.filter((c) => c.status === "passed").length;
  const capVerifyPending = capabilities.filter((c) => c.status === "verify_pending").length;
  const isParallel = parts.length > 0;
  const activeParts = parts.filter((p) =>
    ["running", "verifying", "merging", "revising", "approved"].includes(p.status),
  );
  const mergedParts = parts.filter((p) => p.status === "merged");
  const reviewParts = parts.filter((p) => p.status === "review_pending");
  const configuredWorkers = details.max_parallel_workers ?? 3;
  const maxWorkers = details.effective_parallel_workers ?? configuredWorkers;

  const total = isParallel ? parts.length : plan.steps.length || 1;
  const done = isParallel ? mergedParts.length : plan.steps.filter((s) => s.status === "completed").length;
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
                : isParallel
                  ? "全パーツ統合完了 — 結合検証＆シナリオテストを実行中…"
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
        ) : isParallel ? (
          <>
            {reviewParts.length > 0 && activeParts.length === 0 ? (
              <Eye size={14} className="review-icon" aria-hidden="true" />
            ) : (
              <Loader2 size={14} className="spin" aria-hidden="true" />
            )}
            <span className="run-step" title={details.parallel_fallback_reason ?? undefined}>
              パーツ並列開発（稼働 {activeParts.length}/{maxWorkers}
              {maxWorkers < configuredWorkers ? `・設定 ${configuredWorkers}` : ""}
              {reviewParts.length > 0 ? ` ・ 確認待ち ${reviewParts.length} 件` : ""}）
            </span>
            {onOpenPartsBoard && (
              <button
                type="button"
                className={`run-parts-open-btn${reviewParts.length > 0 ? " review-urgent" : ""}`}
                onClick={onOpenPartsBoard}
              >
                <Layers size={11} aria-hidden="true" />
                {reviewParts.length > 0 ? `確認待ち ${reviewParts.length} 件を確認` : "パーツボードを開く"}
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

      {capabilities.length > 0 && (
        <div className="run-capability-summary" data-testid="run-capability-summary">
          <ListChecks size={12} aria-hidden="true" />
          <span>
            できること: 通過 <strong>{capPassed}</strong> / 検証待ち <strong>{capVerifyPending}</strong> / 全{" "}
            {capabilities.length}
          </span>
        </div>
      )}

      {isParallel && !verifying && (
        <ul className="run-parts-strip" aria-label="パーツ別進捗" data-testid="run-parts-strip">
          {parts.map((pt) => (
            <li key={pt.part_key}>
              <button
                type="button"
                className={`run-part-chip st-${pt.status}`}
                onClick={onOpenPartsBoard}
                title={`${pt.title}（${pt.part_key} / ${pt.status}）`}
              >
                {pt.status === "merged" ? (
                  <CheckCircle2 size={11} aria-hidden="true" />
                ) : pt.status === "review_pending" ? (
                  <Eye size={11} aria-hidden="true" />
                ) : pt.status === "failed" ? (
                  <XCircle size={11} aria-hidden="true" />
                ) : ["running", "verifying", "merging", "revising"].includes(pt.status) ? (
                  <Loader2 size={11} className="spin" aria-hidden="true" />
                ) : (
                  <span className="part-dot" aria-hidden="true" />
                )}
                <span className="truncate">{pt.title}</span>
              </button>
            </li>
          ))}
        </ul>
      )}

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
