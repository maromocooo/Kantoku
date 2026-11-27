import { useEffect, useRef, useState } from "react";
import { Loader2, ScrollText, Trash2, X } from "lucide-react";
import type { RuntimeLogEntry } from "../api";
import CopyButton from "./CopyButton";

const LEVEL_LABEL: Record<string, string> = { info: "INFO", warn: "WARN", error: "ERROR" };

/** `HH:MM:SS` in local time (falls back to the raw value). */
export function formatLogTime(ts: string): string {
  const d = new Date(ts);
  if (Number.isNaN(d.getTime())) return ts;
  return [d.getHours(), d.getMinutes(), d.getSeconds()].map((n) => String(n).padStart(2, "0")).join(":");
}

/** One plain-text line per entry (what the copy button puts on the clipboard). */
export function formatLogLine(e: RuntimeLogEntry): string {
  const elapsed = e.elapsed_secs != null ? ` (+${e.elapsed_secs}s)` : "";
  return `${e.timestamp} ${(LEVEL_LABEL[e.level] ?? e.level).padEnd(5)} [${e.source}] ${e.message}${elapsed}`;
}

/** `18s` / `1m 05s`. */
export function formatElapsed(totalSecs: number): string {
  const s = Math.max(0, Math.floor(totalSecs));
  if (s < 60) return `${s}s`;
  return `${Math.floor(s / 60)}m ${String(s % 60).padStart(2, "0")}s`;
}

/**
 * Quiet toggle for the runtime log (next to the composer). A red dot with a
 * count appears only when the log contains errors.
 */
export function RuntimeLogToggle({
  open,
  errorCount,
  onToggle,
}: {
  open: boolean;
  errorCount: number;
  onToggle: () => void;
}) {
  return (
    <button
      type="button"
      className={`runtime-log-toggle${open ? " open" : ""}`}
      aria-pressed={open}
      aria-label={errorCount > 0 ? `実行ログ（エラー ${errorCount} 件）` : "実行ログ"}
      title="俯瞰エージェント・作業エージェント・daihon の裏の実行ログ"
      onClick={onToggle}
    >
      <ScrollText size={12} aria-hidden="true" />
      <span>実行ログ</span>
      {errorCount > 0 && (
        <span className="log-error-badge" data-testid="log-error-badge">
          {errorCount}
        </span>
      )}
    </button>
  );
}

interface DrawerProps {
  open: boolean;
  logs: RuntimeLogEntry[];
  onClose: () => void;
  onClear: () => void;
}

/**
 * Behind-the-scenes runtime log: process launches, heartbeats, stderr lines
 * and exits of the overseer brain, workers and `daihon`. Closed by default.
 */
export default function RuntimeLogDrawer({ open, logs, onClose, onClear }: DrawerProps) {
  const listRef = useRef<HTMLOListElement>(null);
  useEffect(() => {
    const el = listRef.current;
    if (open && el) el.scrollTop = el.scrollHeight;
  }, [open, logs]);
  if (!open) return null;
  const errors = logs.filter((l) => l.level === "error").length;
  return (
    <section className="runtime-log-drawer" role="region" aria-label="実行ログ">
      <header className="runtime-log-head">
        <ScrollText size={13} aria-hidden="true" />
        <h4>実行ログ</h4>
        <span className="runtime-log-count">{logs.length} 件</span>
        {errors > 0 && <span className="runtime-log-errors">エラー {errors}</span>}
        <span className="runtime-log-actions">
          <CopyButton text={logs.map(formatLogLine).join("\n")} label="実行ログをコピー" />
          <button type="button" className="copy-btn" onClick={onClear} aria-label="実行ログをクリア" title="実行ログをクリア">
            <Trash2 size={12} aria-hidden="true" />
            <span>クリア</span>
          </button>
          <button type="button" className="icon-btn" onClick={onClose} aria-label="実行ログを閉じる" title="閉じる">
            <X size={14} aria-hidden="true" />
          </button>
        </span>
      </header>
      {logs.length === 0 ? (
        <p className="runtime-log-empty">まだ記録はありません。メッセージを送ると、裏で動くプロセスの様子がここに流れます。</p>
      ) : (
        <ol className="runtime-log-list" aria-label="実行ログの行" ref={listRef}>
          {logs.map((e) => (
            <li key={e.id} className={`runtime-log-line level-${e.level}`} data-level={e.level}>
              <time dateTime={e.timestamp}>{formatLogTime(e.timestamp)}</time>
              <span className="log-level">{LEVEL_LABEL[e.level] ?? e.level}</span>
              <span className="log-source">{e.source}</span>
              <span className="log-message">{e.message}</span>
              {e.elapsed_secs != null && <span className="log-elapsed">+{e.elapsed_secs}s</span>}
            </li>
          ))}
        </ol>
      )}
    </section>
  );
}

/**
 * Live "thinking" card shown at the end of the timeline while the overseer
 * works: spinner, an elapsed timer ticking every second, the latest runtime
 * log line and a button that opens the runtime log.
 */
export function ThinkingStatus({
  startedAt,
  latest,
  onOpenLogs,
}: {
  startedAt: number;
  latest: RuntimeLogEntry | null;
  onOpenLogs: () => void;
}) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    setNow(Date.now());
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(t);
  }, [startedAt]);
  const elapsed = formatElapsed((now - startedAt) / 1000);
  return (
    <div className="thinking-card" role="status" aria-live="polite" data-testid="thinking-status">
      <div className="thinking-main">
        <Loader2 size={15} className="spin thinking-spinner" aria-hidden="true" />
        <span className="thinking-text">俯瞰エージェントが考えています…</span>
        <span className="thinking-elapsed" data-testid="thinking-elapsed">
          {elapsed} 経過
        </span>
      </div>
      <p className={`thinking-log${latest?.level === "error" ? " error" : latest?.level === "warn" ? " warn" : ""}`}>
        <code>{latest ? latest.message : "リクエストを送信しました。応答を待っています"}</code>
      </p>
      <button type="button" className="thinking-logs-btn" onClick={onOpenLogs}>
        <ScrollText size={12} aria-hidden="true" />
        裏の実行ログを見る
      </button>
    </div>
  );
}
