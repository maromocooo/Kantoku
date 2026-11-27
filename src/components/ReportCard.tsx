import { useState } from "react";
import {
  AlertTriangle,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  FolderOpen,
  Loader2,
  PackageCheck,
  Route,
  Sparkles,
  Terminal,
  Workflow,
  XCircle,
} from "lucide-react";
import type { FinalReport, VerificationResult } from "../api";
import AgentBadge from "./AgentBadge";
import CopyButton from "./CopyButton";
import { inline } from "./Markdown";
import VerificationLogModal, { formatDuration } from "./VerificationLogModal";

const STATUS: Record<string, { label: string; cls: string }> = {
  verified: { label: "検証済み", cls: "ok" },
  unverified: { label: "自動検証なし", cls: "neutral" },
  needs_attention: { label: "要確認あり", cls: "warn" },
};

function lastNonEmptyLine(text: string): string {
  const lines = text
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter(Boolean);
  return lines.length > 0 ? lines[lines.length - 1] : "";
}

interface Props {
  report: FinalReport;
  onContinue?: () => void;
  continuing?: boolean;
}

/** Final deliverable report: overview, verified commands with inspectable outputs, usage & Daihon watch. */
export default function ReportCard({ report, onContinue, continuing = false }: Props) {
  const [logOpen, setLogOpen] = useState(false);
  const [expanded, setExpanded] = useState<Record<string, boolean>>({});
  const st = STATUS[report.status] ?? { label: report.status, cls: "neutral" };
  const allResults: VerificationResult[] = [...report.verified_commands, ...report.failed_commands];
  const skipped = report.skipped_commands ?? [];
  const hasInspectableLogs = allResults.length > 0 || skipped.length > 0 || Boolean(report.daihon_watch);
  const daihonUnpassed = Boolean(report.daihon_watch && !report.daihon_watch.includes("→ passed"));
  const canAutoContinue = Boolean(onContinue && (report.status === "needs_attention" || daihonUnpassed));

  function toggleOutput(key: string) {
    setExpanded((prev) => ({ ...prev, [key]: !prev[key] }));
  }

  return (
    <section className={`report-card report-${st.cls}`} aria-label="完了レポート" data-report-status={report.status}>
      <header className="report-head">
        <PackageCheck size={20} aria-hidden="true" />
        <div>
          <p className="eyebrow">完了レポート</p>
          <h3>{report.goal}</h3>
        </div>
        <div className="report-head-actions">
          {hasInspectableLogs && (
            <button type="button" className="btn ghost verify-log-btn" onClick={() => setLogOpen(true)}>
              <Terminal size={13} aria-hidden="true" />
              検証ログを見る
            </button>
          )}
          <span className={`status-pill pill-${st.cls}`}>{st.label}</span>
        </div>
      </header>
      <p className="report-overview">{report.overview}</p>
      {report.workdir && (
        <p className="report-workdir">
          <FolderOpen size={13} aria-hidden="true" /> <code>{report.workdir}</code>
        </p>
      )}

      {report.verified_commands.length > 0 && (
        <div className="report-section">
          <h4>実行確認済みのコマンド</h4>
          <ul className="command-list">
            {report.verified_commands.map((v, i) => {
              const key = `ok-${i}-${v.command}`;
              const hasOutput = Boolean(v.stdout_tail.trim() || v.stderr_tail.trim());
              const isOpen = Boolean(expanded[key]);
              return (
                <li key={key} className="command-item">
                  <div className="command-row">
                    <CheckCircle2 size={14} className="ok-icon" aria-hidden="true" />
                    <code>{v.command}</code>
                    <span className="command-purpose">{v.purpose}</span>
                    {v.duration_ms > 0 && <span className="command-dur">{formatDuration(v.duration_ms)}</span>}
                    {hasOutput && (
                      <button
                        type="button"
                        className="output-toggle-btn"
                        aria-expanded={isOpen}
                        onClick={() => toggleOutput(key)}
                      >
                        {isOpen ? <ChevronDown size={12} aria-hidden="true" /> : <ChevronRight size={12} aria-hidden="true" />}
                        出力
                      </button>
                    )}
                    <CopyButton text={v.command} label={`${v.command} をコピー`} />
                  </div>
                  {isOpen && hasOutput && (
                    <div className="command-output-drawer">
                      {v.stdout_tail.trim() && (
                        <pre className="command-output-pre">
                          <code>{v.stdout_tail.trim()}</code>
                        </pre>
                      )}
                      {v.stderr_tail.trim() && (
                        <pre className="command-output-pre stderr">
                          <code>{v.stderr_tail.trim()}</code>
                        </pre>
                      )}
                    </div>
                  )}
                </li>
              );
            })}
          </ul>
        </div>
      )}

      {report.failed_commands.length > 0 && (
        <div className="report-section">
          <h4>
            <AlertTriangle size={14} aria-hidden="true" /> 要確認（失敗したコマンド）
          </h4>
          <ul className="command-list">
            {report.failed_commands.map((v, i) => {
              const key = `ng-${i}-${v.command}`;
              const hasOutput = Boolean(v.stdout_tail.trim() || v.stderr_tail.trim());
              const isOpen = Boolean(expanded[key]);
              const preview = lastNonEmptyLine(v.stderr_tail) || lastNonEmptyLine(v.stdout_tail);
              return (
                <li key={key} className="command-item">
                  <div className="command-row failed">
                    <XCircle size={14} aria-hidden="true" />
                    <code>{v.command}</code>
                    <span className="command-purpose">
                      exit {v.exit_code ?? "なし"}
                      {v.duration_ms > 0 ? `（${formatDuration(v.duration_ms)}）` : ""}
                    </span>
                    {hasOutput && (
                      <button
                        type="button"
                        className="output-toggle-btn failed"
                        aria-expanded={isOpen}
                        onClick={() => toggleOutput(key)}
                      >
                        {isOpen ? <ChevronDown size={12} aria-hidden="true" /> : <ChevronRight size={12} aria-hidden="true" />}
                        詳細
                      </button>
                    )}
                    <CopyButton text={v.command} label={`${v.command} をコピー`} />
                  </div>
                  {!isOpen && preview && <p className="command-error-preview">{preview}</p>}
                  {isOpen && hasOutput && (
                    <div className="command-output-drawer">
                      {v.stderr_tail.trim() && (
                        <pre className="command-output-pre stderr">
                          <code>{v.stderr_tail.trim()}</code>
                        </pre>
                      )}
                      {v.stdout_tail.trim() && (
                        <pre className="command-output-pre">
                          <code>{v.stdout_tail.trim()}</code>
                        </pre>
                      )}
                    </div>
                  )}
                </li>
              );
            })}
          </ul>
        </div>
      )}

      {report.daihon_watch && (
        <div className="report-section">
          <div className="run-note daihon report-daihon-watch" data-testid="report-daihon-watch">
            <span className="run-note-icon" aria-hidden="true">
              <Workflow size={13} />
            </span>
            <div className="run-note-body">
              <span className="run-note-label">Daihon 見張り:</span> {inline(report.daihon_watch)}
            </div>
          </div>
        </div>
      )}

      {skipped.length > 0 && (
        <details className="report-section report-skipped">
          <summary>自動実行しなかったコマンド（{skipped.length}）</summary>
          <ul>
            {skipped.map((s, i) => (
              <li key={i}>{inline(s)}</li>
            ))}
          </ul>
        </details>
      )}

      {(report.usage_steps.length > 0 || report.usage_commands.length > 0) && (
        <div className="report-section">
          <h4>使い方</h4>
          {report.usage_steps.length > 0 && (
            <ol className="usage-steps">
              {report.usage_steps.map((s, i) => (
                <li key={i}>{inline(s)}</li>
              ))}
            </ol>
          )}
          {report.usage_commands.length > 0 && (
            <ul className="command-list">
              {report.usage_commands.map((c) => (
                <li key={c} className="command-row">
                  <code>{c}</code>
                  <CopyButton text={c} label={`${c} をコピー`} />
                </li>
              ))}
            </ul>
          )}
        </div>
      )}

      {report.steps.length > 0 && (
        <details className="report-section report-steps">
          <summary>
            <Route size={13} aria-hidden="true" /> 実行したステップ（{report.steps.length}）
          </summary>
          <ol>
            {report.steps.map((s) => (
              <li key={s.position}>
                <span className="step-title">{s.title}</span> <AgentBadge agent={s.worker} />
                {s.summary && <p>{s.summary}</p>}
              </li>
            ))}
          </ol>
        </details>
      )}
      {report.course_corrections.length > 0 && (
        <details className="report-section">
          <summary>軌道修正の記録（{report.course_corrections.length}）</summary>
          <ul>
            {report.course_corrections.map((c, i) => (
              <li key={i}>{c}</li>
            ))}
          </ul>
        </details>
      )}

      {canAutoContinue && onContinue && (
        <footer className="plan-card-foot report-continue-foot" data-testid="report-continue-bar">
          <p className="hint">
            失敗した検証や Daihon の未通過チェックを自動で読み取り、不足分の実装・修正プランを作成します。
          </p>
          <button type="button" className="btn primary" onClick={onContinue} disabled={continuing}>
            {continuing ? <Loader2 size={14} className="spin" aria-hidden="true" /> : <Sparkles size={14} aria-hidden="true" />}
            {continuing ? "次プランを準備中…" : "不足分を自動で仕上げる"}
          </button>
        </footer>
      )}

      <VerificationLogModal
        open={logOpen}
        results={allResults}
        skippedCommands={skipped}
        daihonWatch={report.daihon_watch}
        onClose={() => setLogOpen(false)}
      />
    </section>
  );
}
