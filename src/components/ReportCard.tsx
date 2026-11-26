import { AlertTriangle, CheckCircle2, FolderOpen, PackageCheck, Route, XCircle } from "lucide-react";
import type { FinalReport } from "../api";
import AgentBadge from "./AgentBadge";
import CopyButton from "./CopyButton";
import { inline } from "./Markdown";

const STATUS: Record<string, { label: string; cls: string }> = {
  verified: { label: "検証済み", cls: "ok" },
  unverified: { label: "自動検証なし", cls: "neutral" },
  needs_attention: { label: "要確認あり", cls: "warn" },
};

/** Final deliverable report: overview, verified commands (copyable), usage. */
export default function ReportCard({ report }: { report: FinalReport }) {
  const st = STATUS[report.status] ?? { label: report.status, cls: "neutral" };
  return (
    <section className={`report-card report-${st.cls}`} aria-label="完了レポート" data-report-status={report.status}>
      <header className="report-head">
        <PackageCheck size={20} aria-hidden="true" />
        <div>
          <p className="eyebrow">完了レポート</p>
          <h3>{report.goal}</h3>
        </div>
        <span className={`status-pill pill-${st.cls}`}>{st.label}</span>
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
            {report.verified_commands.map((v) => (
              <li key={v.command} className="command-row">
                <CheckCircle2 size={14} className="ok-icon" aria-hidden="true" />
                <code>{v.command}</code>
                <span className="command-purpose">{v.purpose}</span>
                <CopyButton text={v.command} label={`${v.command} をコピー`} />
              </li>
            ))}
          </ul>
        </div>
      )}

      {report.failed_commands.length > 0 && (
        <div className="report-section">
          <h4>
            <AlertTriangle size={14} aria-hidden="true" /> 要確認（失敗したコマンド）
          </h4>
          <ul className="command-list">
            {report.failed_commands.map((v) => (
              <li key={v.command} className="command-row failed">
                <XCircle size={14} aria-hidden="true" />
                <code>{v.command}</code>
                <span className="command-purpose">exit {v.exit_code ?? "なし"}</span>
              </li>
            ))}
          </ul>
        </div>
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
    </section>
  );
}
