import { useEffect, useMemo, useState } from "react";
import { createPortal } from "react-dom";
import {
  AlertTriangle,
  CheckCircle2,
  Compass,
  Info,
  RefreshCw,
  ScrollText,
  Workflow,
  X,
} from "lucide-react";
import type { Message } from "../api";
import AgentBadge from "./AgentBadge";
import Markdown from "./Markdown";
import { formatApproachMarkdown } from "./planFormat";

export type ActivityCategory = "completed" | "correction" | "warning" | "daihon" | "info";
type FilterKind = "all" | "completed" | "correction" | "other";

export interface ParsedActivity {
  id: string;
  category: ActivityCategory;
  badge: string;
  title: string;
  agent: string | null;
  body: string;
  time: string | null;
}

const MD_LINE = /^\s*(#{1,6}\s|[-*+]\s|\d+[.)]\s|>|```|\|)/;
const STEP_DONE_RE =
  /^(?:✔\uFE0F?|✅)\s*(Step\s+\d+\/\d+(?:「[^」]+」)?)\s*完了(?:[（(]([^）)]+)[）)])?(?:\s*[:：]\s*([\s\S]*))?$/;

/**
 * Split a long single-line Japanese prose block into digestible paragraphs at
 * `。` boundaries outside backticks, brackets and parentheses.
 */
function breakDenseJapaneseProse(line: string): string {
  const trimmed = line.trim();
  if (trimmed.length < 130 || !trimmed.includes("。")) return line;

  const sentences: string[] = [];
  let start = 0;
  let inCode = false;
  let parenDepth = 0;
  let quoteDepth = 0;

  for (let i = 0; i < trimmed.length; i += 1) {
    const ch = trimmed[i];
    if (ch === "`") {
      inCode = !inCode;
      continue;
    }
    if (inCode) continue;
    if (ch === "(" || ch === "（") parenDepth += 1;
    else if ((ch === ")" || ch === "）") && parenDepth > 0) parenDepth -= 1;
    else if (ch === "「" || ch === "『") quoteDepth += 1;
    else if ((ch === "」" || ch === "』") && quoteDepth > 0) quoteDepth -= 1;
    else if (ch === "。" && parenDepth === 0 && quoteDepth === 0) {
      const next = trimmed[i + 1];
      // Keep closing quotes attached to the sentence.
      if (next === "」" || next === "』" || next === ")" || next === "）") continue;
      sentences.push(trimmed.slice(start, i + 1).trim());
      start = i + 1;
    }
  }
  const tail = trimmed.slice(start).trim();
  if (tail) sentences.push(tail);
  if (sentences.length < 3) return line;

  const paragraphs: string[] = [];
  let buf: string[] = [];
  let bufLen = 0;
  for (const s of sentences) {
    buf.push(s);
    bufLen += s.length;
    if (buf.length >= 2 && bufLen >= 90) {
      paragraphs.push(buf.join(""));
      buf = [];
      bufLen = 0;
    }
  }
  if (buf.length) {
    if (paragraphs.length > 0 && bufLen < 32) {
      paragraphs[paragraphs.length - 1] += buf.join("");
    } else {
      paragraphs.push(buf.join(""));
    }
  }
  return paragraphs.join("\n\n");
}

/**
 * Format raw agent / overseer log body text into clean, readable Markdown:
 * - turns `【見出し】`, inline bullets and numbered sequences into headings/lists
 * - breaks diagnostic `エラー:` / `（脇道の変更: ...）` tails onto separate lines
 * - breaks dense Japanese walls of text into 2-sentence paragraphs
 */
export function formatActivityBody(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return "";

  const preprocessed = trimmed
    .replace(/\r\n?/g, "\n")
    .replace(/([^\n])[ \t　]*([（(]脇道の変更[:：][^）)]+[）)])/g, "$1\n\n- $2")
    .replace(/(exited with [^\n:]+:)[ \t]*(エラー[:：])/g, "$1\n\n$2");

  const structured = formatApproachMarkdown(preprocessed);
  const lines = structured.split("\n");
  const out: string[] = [];
  let inFence = false;

  for (const line of lines) {
    if (/^\s*```/.test(line)) {
      inFence = !inFence;
      out.push(line);
      continue;
    }
    if (inFence || !line.trim() || MD_LINE.test(line)) {
      out.push(line);
      continue;
    }
    out.push(breakDenseJapaneseProse(line));
  }

  return out.join("\n").replace(/\n{3,}/g, "\n\n").trim();
}

function formatTime(iso: string): string | null {
  if (!iso) return null;
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return null;
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  return `${hh}:${mm}`;
}

function splitLeadColon(text: string, maxLeadLen: number): [string, string] | null {
  const m = text.match(/^([^`:\n：]{2,80})[:：]\s*([\s\S]+)$/);
  if (!m) return null;
  const lead = m[1].trim();
  if (lead.length > maxLeadLen) return null;
  return [lead, m[2].trim()];
}

/** Parse one progress / course_correction message into a structured card model. */
export function parseActivityMessage(m: Message): ParsedActivity {
  const raw = m.content.trim();
  const time = formatTime(m.created_at);

  // 1. Step completed: "✔️ Step 1/6「...」完了（claude）: ..."
  const stepDone = raw.match(STEP_DONE_RE);
  if (stepDone) {
    return {
      id: m.id,
      category: "completed",
      badge: "完了",
      title: stepDone[1].trim(),
      agent: stepDone[2]?.trim() || null,
      body: formatActivityBody(stepDone[3] ?? ""),
      time,
    };
  }

  // 2. Course correction: "🧭 軌道修正: ..."
  if (m.kind === "course_correction" || raw.startsWith("🧭")) {
    const rest = raw.replace(/^🧭\s*/, "").replace(/^軌道修正\s*[:：]\s*/, "").trim();
    const stepRef = rest.match(/^(Step\s+\d+)/);
    const title = stepRef ? `${stepRef[1]} の軌道修正` : "軌道修正";
    return {
      id: m.id,
      category: "correction",
      badge: "軌道修正",
      title,
      agent: null,
      body: formatActivityBody(rest),
      time,
    };
  }

  // 3. Plan stopped: "⛔ 自律実行を停止しました: ..."
  if (raw.startsWith("⛔")) {
    const rest = raw.replace(/^⛔\s*/, "").trim();
    const split = splitLeadColon(rest, 40);
    return {
      id: m.id,
      category: "warning",
      badge: "停止",
      title: split ? split[0] : "自律実行を停止しました",
      agent: null,
      body: formatActivityBody(split ? split[1] : rest),
      time,
    };
  }

  // 4. Warning: "⚠️ ..."
  if (raw.startsWith("⚠")) {
    const rest = raw.replace(/^⚠\uFE0F?\s*/, "").trim();
    const split = splitLeadColon(rest, 60);
    return {
      id: m.id,
      category: "warning",
      badge: "警告",
      title: split ? split[0] : "注意",
      agent: null,
      body: formatActivityBody(split ? split[1] : rest),
      time,
    };
  }

  // 5. Resumed run: "🔄 ..."
  if (raw.startsWith("🔄")) {
    const rest = raw.replace(/^🔄\s*/, "").trim();
    const [first, ...others] = rest.split("\n");
    return {
      id: m.id,
      category: "info",
      badge: "再開",
      title: first.trim(),
      agent: null,
      body: formatActivityBody(others.join("\n")),
      time,
    };
  }

  // 6. Daihon sync notices
  if (raw.startsWith("Daihon") || raw.includes("Daihon 台本")) {
    const split = splitLeadColon(raw, 48);
    if (split) {
      return {
        id: m.id,
        category: "daihon",
        badge: "Daihon",
        title: split[0],
        agent: null,
        body: formatActivityBody(split[1]),
        time,
      };
    }
    return {
      id: m.id,
      category: "daihon",
      badge: "Daihon",
      title: "Daihon 台本との連携",
      agent: null,
      body: formatActivityBody(raw),
      time,
    };
  }

  // Fallback
  const lines = raw.split("\n");
  if (lines.length > 1) {
    return {
      id: m.id,
      category: "info",
      badge: "進捗",
      title: lines[0].trim(),
      agent: null,
      body: formatActivityBody(lines.slice(1).join("\n")),
      time,
    };
  }
  return {
    id: m.id,
    category: "info",
    badge: "進捗",
    title: "作業メモ",
    agent: null,
    body: formatActivityBody(raw),
    time,
  };
}

/** Short single-line preview for the collapsed trigger row in the chat timeline. */
export function activityPreviewLine(m: Message): string {
  const parsed = parseActivityMessage(m);
  const plain = parsed.title.replace(/`/g, "");
  if (parsed.agent) return `${plain}（${parsed.agent}）`;
  return plain;
}

function CategoryIcon({ category, badge }: { category: ActivityCategory; badge: string }) {
  if (category === "completed") return <CheckCircle2 size={13} aria-hidden="true" />;
  if (category === "correction") return <Compass size={13} aria-hidden="true" />;
  if (category === "warning") return <AlertTriangle size={13} aria-hidden="true" />;
  if (category === "daihon") return <Workflow size={13} aria-hidden="true" />;
  if (badge === "再開") return <RefreshCw size={13} aria-hidden="true" />;
  return <Info size={13} aria-hidden="true" />;
}

interface Props {
  open: boolean;
  messages: Message[];
  onClose: () => void;
}

/**
 * Readable modal window for overseer progress and course-correction logs.
 * Parses each entry into a card header + formatted Markdown body so dense
 * agent summaries are easy to scan without cluttering the chat timeline.
 */
export default function ActivityLogModal({ open, messages, onClose }: Props) {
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

  const entries = useMemo(() => messages.map(parseActivityMessage), [messages]);
  const counts = useMemo(() => {
    let completed = 0;
    let correction = 0;
    let other = 0;
    for (const e of entries) {
      if (e.category === "completed") completed += 1;
      else if (e.category === "correction") correction += 1;
      else other += 1;
    }
    return { all: entries.length, completed, correction, other };
  }, [entries]);

  const visible = useMemo(() => {
    if (filter === "all") return entries;
    if (filter === "completed") return entries.filter((e) => e.category === "completed");
    if (filter === "correction") return entries.filter((e) => e.category === "correction");
    return entries.filter((e) => e.category !== "completed" && e.category !== "correction");
  }, [entries, filter]);

  if (!open) return null;

  const modal = (
    <div
      className="modal-backdrop"
      data-testid="activity-log-backdrop"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        className="modal-panel activity-modal"
        role="dialog"
        aria-modal="true"
        aria-labelledby="activity-modal-title"
        data-testid="activity-log-modal"
      >
        <header className="modal-head">
          <div className="modal-head-title">
            <ScrollText size={16} aria-hidden="true" />
            <h3 id="activity-modal-title">作業ログ</h3>
            <span className="chip">{counts.all} 件</span>
          </div>
          <button type="button" className="icon-btn" onClick={onClose} aria-label="作業ログを閉じる">
            <X size={16} />
          </button>
        </header>

        <div className="activity-modal-filters" role="tablist" aria-label="作業ログの絞り込み">
          <button
            type="button"
            role="tab"
            aria-selected={filter === "all"}
            className={`activity-filter-chip ${filter === "all" ? "active" : ""}`}
            onClick={() => setFilter("all")}
          >
            すべて <span className="chip-count">{counts.all}</span>
          </button>
          {counts.completed > 0 && (
            <button
              type="button"
              role="tab"
              aria-selected={filter === "completed"}
              className={`activity-filter-chip ${filter === "completed" ? "active" : ""}`}
              onClick={() => setFilter("completed")}
            >
              ステップ完了 <span className="chip-count">{counts.completed}</span>
            </button>
          )}
          {counts.correction > 0 && (
            <button
              type="button"
              role="tab"
              aria-selected={filter === "correction"}
              className={`activity-filter-chip ${filter === "correction" ? "active" : ""}`}
              onClick={() => setFilter("correction")}
            >
              軌道修正 <span className="chip-count">{counts.correction}</span>
            </button>
          )}
          {counts.other > 0 && (
            <button
              type="button"
              role="tab"
              aria-selected={filter === "other"}
              className={`activity-filter-chip ${filter === "other" ? "active" : ""}`}
              onClick={() => setFilter("other")}
            >
              警告・その他 <span className="chip-count">{counts.other}</span>
            </button>
          )}
        </div>

        <div className="modal-body activity-modal-body">
          {visible.length === 0 ? (
            <p className="activity-modal-empty">該当する作業ログはありません。</p>
          ) : (
            <ol className="activity-card-list">
              {visible.map((entry, idx) => (
                <li key={entry.id} className={`activity-card cat-${entry.category}`}>
                  <div className="activity-card-head">
                    <span className={`activity-badge cat-${entry.category}`}>
                      <CategoryIcon category={entry.category} badge={entry.badge} />
                      {entry.badge}
                    </span>
                    <span className="activity-card-title">{entry.title}</span>
                    {entry.agent && <AgentBadge agent={entry.agent} />}
                    <span className="activity-card-meta">
                      {entry.time ? <time>{entry.time}</time> : <span>#{idx + 1}</span>}
                    </span>
                  </div>
                  {entry.body && (
                    <div className="activity-card-body">
                      <Markdown text={entry.body} />
                    </div>
                  )}
                </li>
              ))}
            </ol>
          )}
        </div>
      </div>
    </div>
  );

  return createPortal(modal, document.body);
}
