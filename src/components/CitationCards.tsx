import { useState } from "react";
import { BookOpen, ChevronDown, ChevronRight, FolderGit2 } from "lucide-react";
import type { Citation, QaAnswer } from "../api";

const KIND_LABEL: Record<string, string> = {
  term: "用語",
  decision: "設計判断",
  project: "プロジェクト",
  message: "会話",
};

/**
 * Collapsible source cards shown under a cross-project Q&A answer:
 * source project, record kind, reference and when it was recorded.
 */
export default function CitationCards({ qa }: { qa: QaAnswer }) {
  const [open, setOpen] = useState(true);
  if (!qa.citations.length) {
    if (qa.found) return null;
    return (
      <p className="citations-empty" role="note">
        記録に該当がないため、推測では答えていません。
        {qa.unknown_project && `（「${qa.unknown_project}」というプロジェクトは記憶にありません）`}
      </p>
    );
  }
  return (
    <div className="citations" aria-label="出典">
      <button type="button" className="citations-toggle" aria-expanded={open} onClick={() => setOpen((v) => !v)}>
        {open ? <ChevronDown size={14} aria-hidden="true" /> : <ChevronRight size={14} aria-hidden="true" />}
        <BookOpen size={14} aria-hidden="true" />
        出典 {qa.citations.length} 件
        <span className="citation-projects">
          {qa.projects.map((p) => (
            <span key={p} className="chip chip-project">
              {p}
            </span>
          ))}
        </span>
      </button>
      {open && (
        <ul className="citation-list">
          {qa.citations.map((c) => (
            <CitationCard key={`${c.kind}:${c.record_id}`} c={c} />
          ))}
        </ul>
      )}
    </div>
  );
}

function CitationCard({ c }: { c: Citation }) {
  return (
    <li className={`citation-card kind-${c.kind}`} data-testid="citation-card">
      <div className="citation-head">
        <span className={`chip chip-kind kind-${c.kind}`}>{KIND_LABEL[c.kind] ?? c.kind}</span>
        <strong>{c.title}</strong>
      </div>
      <dl className="citation-meta">
        <div>
          <dt>
            <FolderGit2 size={12} aria-hidden="true" /> 出典プロジェクト
          </dt>
          <dd>{c.project_name}</dd>
        </div>
        <div>
          <dt>参照元</dt>
          <dd>
            <code>{c.source_ref}</code>
          </dd>
        </div>
        <div>
          <dt>記録日時</dt>
          <dd>{formatDate(c.recorded_at)}</dd>
        </div>
      </dl>
    </li>
  );
}

export function formatDate(s: string | null | undefined): string {
  if (!s) return "-";
  const d = new Date(s);
  if (Number.isNaN(d.getTime())) return s;
  return d.toLocaleString("ja-JP", { year: "numeric", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit" });
}
