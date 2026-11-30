import { useEffect, useMemo, useState } from "react";
import { createPortal } from "react-dom";
import {
  AlertTriangle,
  CheckCircle2,
  Clock,
  Loader2,
  ShieldCheck,
  Terminal,
  Workflow,
  X,
  XCircle,
} from "lucide-react";
import type { VerificationResult } from "../api";
import CopyButton from "./CopyButton";
import { inline } from "./Markdown";

export interface LiveVerifyCommand {
  index: number;
  total: number;
  command: string;
  purpose: string;
}

type FilterKind = "all" | "passed" | "failed" | "skipped";

export function formatDuration(ms: number): string {
  if (ms < 1000) return `${Math.max(0, Math.round(ms))}ms`;
  const secs = ms / 1000;
  if (secs < 60) return `${secs.toFixed(1)}s`;
  const totalMins = Math.floor(secs / 60);
  if (totalMins < 60) {
    const s = Math.round(secs % 60);
    return `${totalMins}m ${s}s`;
  }
  const h = Math.floor(totalMins / 60);
  const m = totalMins % 60;
  return `${h}h ${m}m`;
}

interface Props {
  open: boolean;
  results: VerificationResult[];
  running?: LiveVerifyCommand | null;
  skippedCommands?: string[];
  daihonWatch?: string | null;
  onClose: () => void;
}

/**
 * Detailed verification log modal used both live during verification (from
 * RunStatusBar) and post-run (from ReportCard) so the user can inspect actual
 * stdout/stderr output, exit codes, durations, skipped commands and Daihon
 * watch outcomes.
 */
export default function VerificationLogModal({
  open,
  results,
  running = null,
  skippedCommands = [],
  daihonWatch = null,
  onClose,
}: Props) {
  const [filter, setFilter] = useState<FilterKind>("all");

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, onClose]);

  useEffect(() => {
    if (!open) setFilter("all");
  }, [open]);

  const counts = useMemo(() => {
    let passed = 0;
    let failed = 0;
    let totalMs = 0;
    for (const r of results) {
      if (r.success) passed += 1;
      else failed += 1;
      totalMs += r.duration_ms || 0;
    }
    return {
      all: results.length,
      passed,
      failed,
      skipped: skippedCommands.length,
      totalMs,
    };
  }, [results, skippedCommands]);

  const visibleResults = useMemo(() => {
    if (filter === "passed") return results.filter((r) => r.success);
    if (filter === "failed") return results.filter((r) => !r.success);
    if (filter === "skipped") return [];
    return results;
  }, [results, filter]);

  if (!open) return null;

  const showSkipped = (filter === "all" || filter === "skipped") && skippedCommands.length > 0;

  const modal = (
    <div
      className="modal-backdrop"
      data-testid="verify-log-backdrop"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        className="modal-panel activity-modal verify-modal"
        role="dialog"
        aria-modal="true"
        aria-labelledby="verify-modal-title"
        data-testid="verify-log-modal"
      >
        <header className="modal-head">
          <div className="modal-head-title">
            <ShieldCheck size={16} aria-hidden="true" />
            <h3 id="verify-modal-title">検証ログ</h3>
            {running && (
              <span className="status-pill pill-verifying verify-live-pill">
                <Loader2 size={11} className="spin" aria-hidden="true" /> 実行中 {running.index}/{running.total}
              </span>
            )}
            {counts.passed > 0 && <span className="status-pill pill-ok">通過 {counts.passed}</span>}
            {counts.failed > 0 && <span className="status-pill pill-fail">失敗 {counts.failed}</span>}
            {counts.totalMs > 0 && (
              <span className="chip">
                <Clock size={11} aria-hidden="true" /> {formatDuration(counts.totalMs)}
              </span>
            )}
          </div>
          <button type="button" className="icon-btn" onClick={onClose} aria-label="検証ログを閉じる">
            <X size={16} />
          </button>
        </header>

        <div className="activity-modal-filters" role="tablist" aria-label="検証ログの絞り込み">
          <button
            type="button"
            role="tab"
            aria-selected={filter === "all"}
            className={`activity-filter-chip ${filter === "all" ? "active" : ""}`}
            onClick={() => setFilter("all")}
          >
            すべて <span className="chip-count">{counts.all + counts.skipped}</span>
          </button>
          {counts.passed > 0 && (
            <button
              type="button"
              role="tab"
              aria-selected={filter === "passed"}
              className={`activity-filter-chip ${filter === "passed" ? "active" : ""}`}
              onClick={() => setFilter("passed")}
            >
              通過 <span className="chip-count">{counts.passed}</span>
            </button>
          )}
          {counts.failed > 0 && (
            <button
              type="button"
              role="tab"
              aria-selected={filter === "failed"}
              className={`activity-filter-chip ${filter === "failed" ? "active" : ""}`}
              onClick={() => setFilter("failed")}
            >
              失敗 <span className="chip-count">{counts.failed}</span>
            </button>
          )}
          {counts.skipped > 0 && (
            <button
              type="button"
              role="tab"
              aria-selected={filter === "skipped"}
              className={`activity-filter-chip ${filter === "skipped" ? "active" : ""}`}
              onClick={() => setFilter("skipped")}
            >
              未実行 <span className="chip-count">{counts.skipped}</span>
            </button>
          )}
        </div>

        <div className="modal-body activity-modal-body">
          {running && filter === "all" && (
            <div className="verify-card running" data-testid="verify-running-card">
              <div className="verify-card-head">
                <span className="activity-badge cat-info">
                  <Loader2 size={12} className="spin" aria-hidden="true" />
                  実行中 ({running.index}/{running.total})
                </span>
                <code className="verify-cmd">{running.command}</code>
              </div>
              {running.purpose && <p className="verify-purpose">{running.purpose}</p>}
            </div>
          )}

          {visibleResults.length === 0 && !running && !showSkipped && !daihonWatch ? (
            <p className="activity-modal-empty">表示できる検証ログはありません。</p>
          ) : (
            <ol className="activity-card-list">
              {visibleResults.map((r, i) => {
                const stdout = r.stdout_tail.trim();
                const stderr = r.stderr_tail.trim();
                const exitLabel =
                  r.exit_code === null ? "タイムアウト / 終了コードなし" : `exit ${r.exit_code}`;
                return (
                  <li key={`${r.command}-${i}`} className={`verify-card ${r.success ? "ok" : "ng"}`}>
                    <div className="verify-card-head">
                      <span className={`activity-badge ${r.success ? "cat-completed" : "cat-warning"}`}>
                        {r.success ? (
                          <CheckCircle2 size={12} aria-hidden="true" />
                        ) : (
                          <XCircle size={12} aria-hidden="true" />
                        )}
                        {r.success ? "通過" : "失敗"}
                      </span>
                      <code className="verify-cmd">{r.command}</code>
                      <div className="verify-card-meta">
                        <span className="verify-exit">{exitLabel}</span>
                        <span className="verify-dur">{formatDuration(r.duration_ms)}</span>
                        <CopyButton text={r.command} label={`${r.command} をコピー`} />
                      </div>
                    </div>
                    {r.purpose && <p className="verify-purpose">{r.purpose}</p>}

                    {stdout && (
                      <div className="verify-output-block">
                        <div className="verify-output-head">
                          <span>
                            <Terminal size={11} aria-hidden="true" /> 標準出力 (stdout)
                          </span>
                          <CopyButton text={stdout} label="標準出力をコピー" />
                        </div>
                        <pre className="verify-pre">
                          <code>{stdout}</code>
                        </pre>
                      </div>
                    )}

                    {stderr && (
                      <div className="verify-output-block stderr">
                        <div className="verify-output-head">
                          <span>
                            <AlertTriangle size={11} aria-hidden="true" /> 標準エラー (stderr)
                          </span>
                          <CopyButton text={stderr} label="標準エラーをコピー" />
                        </div>
                        <pre className="verify-pre">
                          <code>{stderr}</code>
                        </pre>
                      </div>
                    )}

                    {!stdout && !stderr && (
                      <p className="verify-no-output">標準出力・標準エラーの出力はありません。</p>
                    )}
                  </li>
                );
              })}
            </ol>
          )}

          {showSkipped && (
            <section className="verify-extra-section">
              <h4>自動実行しなかったコマンド（{skippedCommands.length} 件）</h4>
              <ul className="verify-skipped-list">
                {skippedCommands.map((s, i) => (
                  <li key={i}>{inline(s)}</li>
                ))}
              </ul>
            </section>
          )}

          {daihonWatch && filter === "all" && (
            <section className="verify-extra-section daihon">
              <h4>
                <Workflow size={13} aria-hidden="true" /> Daihon 見張り結果
              </h4>
              <p>{inline(daihonWatch)}</p>
            </section>
          )}
        </div>
      </div>
    </div>
  );

  return createPortal(modal, document.body);
}
