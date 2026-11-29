import { useEffect, useMemo, useRef, useState } from "react";
import { Loader2, ScrollText, Trash2, X } from "lucide-react";
import type { ActiveAgent, AgentRole, RuntimeLogEntry } from "../api";
import CopyButton from "./CopyButton";

const LEVEL_LABEL: Record<string, string> = { info: "INFO", warn: "WARN", error: "ERROR" };

export type LogRoleFilter = "all" | AgentRole;

const LOG_ROLE_TABS: { key: LogRoleFilter; label: string }[] = [
  { key: "all", label: "すべて" },
  { key: "overseer", label: "俯瞰" },
  { key: "worker", label: "作業" },
  { key: "subagent", label: "裏調査" },
  { key: "verify", label: "検証" },
  { key: "daihon", label: "Daihon" },
];

const ROLE_JA: Record<AgentRole, string> = {
  overseer: "俯瞰",
  worker: "作業",
  subagent: "裏調査",
  verify: "検証",
  daihon: "Daihon",
};

const VALID_ROLES = new Set<string>(["overseer", "worker", "subagent", "verify", "daihon"]);

/**
 * Assign every runtime log entry to exactly ONE canonical role so role tab
 * counts never overlap and always sum to `logs.length`.
 */
export function roleForLogEntry(entry: Pick<RuntimeLogEntry, "source" | "agent_role">): AgentRole {
  if (entry.agent_role && VALID_ROLES.has(entry.agent_role)) {
    return entry.agent_role as AgentRole;
  }
  const s = entry.source.toLowerCase();
  if (s.startsWith("subagent:")) return "subagent";
  if (s.startsWith("worker:")) return "worker";
  if (s === "verify") return "verify";
  if (s === "daihon") return "daihon";
  return "overseer";
}

/** Human-readable instance label for an active agent (matching backend format). */
export function activeAgentLabel(a: ActiveAgent): string {
  const roleLabel = ROLE_JA[a.role] ?? a.role;
  if (a.agent === a.role) return `[${roleLabel}] ${a.task}`;
  return `[${roleLabel} / ${a.agent}] ${a.task}`;
}

export interface AgentLogInstance {
  id: string;
  role: AgentRole;
  label: string;
  live: boolean;
  count: number;
  errors: number;
  latestLogId: number;
}

/** `HH:MM:SS` in local time (falls back to the raw value). */
export function formatLogTime(ts: string): string {
  const d = new Date(ts);
  if (Number.isNaN(d.getTime())) return ts;
  return [d.getHours(), d.getMinutes(), d.getSeconds()].map((n) => String(n).padStart(2, "0")).join(":");
}

/** One plain-text line per entry (what the copy button puts on the clipboard). */
export function formatLogLine(e: RuntimeLogEntry): string {
  const elapsed = e.elapsed_secs != null ? ` (+${e.elapsed_secs}s)` : "";
  const inst = e.agent_label ? ` (${e.agent_label})` : "";
  return `${e.timestamp} ${(LEVEL_LABEL[e.level] ?? e.level).padEnd(5)} [${e.source}]${inst} ${e.message}${elapsed}`;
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
      title="俯瞰エージェント・作業エージェント・裏調査・daihon の裏の実行ログ"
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
  activeAgents?: ActiveAgent[];
  roleFilter?: LogRoleFilter;
  onRoleFilterChange?: (role: LogRoleFilter) => void;
  agentIdFilter?: string | null;
  onAgentIdFilterChange?: (agentId: string | null) => void;
  onClose: () => void;
  onClear: () => void;
}

/**
 * Behind-the-scenes runtime log with two non-overlapping filter levels:
 * 1. Mutually-exclusive role tabs (`すべて` / `俯瞰` / `作業` / `裏調査` / `検証` / `Daihon`)
 * 2. Per-instance agent selector (so two simultaneous `claude` processes — e.g.
 *    a worker step and a background investigation subagent — stay cleanly separated).
 */
export default function RuntimeLogDrawer({
  open,
  logs,
  activeAgents = [],
  roleFilter: controlledRole,
  onRoleFilterChange,
  agentIdFilter: controlledAgentId,
  onAgentIdFilterChange,
  onClose,
  onClear,
}: DrawerProps) {
  const [localRole, setLocalRole] = useState<LogRoleFilter>("all");
  const [localAgentId, setLocalAgentId] = useState<string | null>(null);
  const roleFilter = controlledRole ?? localRole;
  const agentIdFilter = controlledAgentId !== undefined ? controlledAgentId : localAgentId;

  const setRole = (next: LogRoleFilter) => {
    setLocalRole(next);
    onRoleFilterChange?.(next);
    // Clear instance pin when switching role tabs so the user sees that role cleanly.
    setLocalAgentId(null);
    onAgentIdFilterChange?.(null);
  };

  const setAgentId = (next: string | null) => {
    setLocalAgentId(next);
    onAgentIdFilterChange?.(next);
  };

  const roleStats = useMemo(() => {
    const counts: Record<LogRoleFilter, { count: number; errors: number }> = {
      all: { count: logs.length, errors: 0 },
      overseer: { count: 0, errors: 0 },
      worker: { count: 0, errors: 0 },
      subagent: { count: 0, errors: 0 },
      verify: { count: 0, errors: 0 },
      daihon: { count: 0, errors: 0 },
    };
    for (const l of logs) {
      const role = roleForLogEntry(l);
      counts[role].count += 1;
      if (l.level === "error") {
        counts.all.errors += 1;
        counts[role].errors += 1;
      }
    }
    return LOG_ROLE_TABS.map((t) => ({ ...t, ...counts[t.key] }));
  }, [logs]);

  const instances = useMemo(() => {
    const byId = new Map<string, AgentLogInstance>();
    for (const a of activeAgents) {
      byId.set(a.id, {
        id: a.id,
        role: a.role,
        label: activeAgentLabel(a),
        live: true,
        count: 0,
        errors: 0,
        latestLogId: Number.MAX_SAFE_INTEGER,
      });
    }
    for (const l of logs) {
      if (!l.agent_id) continue;
      const role = roleForLogEntry(l);
      const existing = byId.get(l.agent_id);
      if (existing) {
        existing.count += 1;
        if (l.level === "error") existing.errors += 1;
        if (!existing.live) existing.latestLogId = Math.max(existing.latestLogId, l.id);
        if (!existing.label && l.agent_label) existing.label = l.agent_label;
      } else {
        byId.set(l.agent_id, {
          id: l.agent_id,
          role,
          label: l.agent_label || `[${ROLE_JA[role] ?? role}] ${l.source}`,
          live: false,
          count: 1,
          errors: l.level === "error" ? 1 : 0,
          latestLogId: l.id,
        });
      }
    }
    return [...byId.values()].sort((a, b) => {
      if (a.live !== b.live) return a.live ? -1 : 1;
      return b.latestLogId - a.latestLogId;
    });
  }, [activeAgents, logs]);

  const roleInstances = useMemo(
    () =>
      roleFilter === "all"
        ? instances
        : instances.filter((i) => i.role === roleFilter || i.id === agentIdFilter),
    [instances, roleFilter, agentIdFilter],
  );

  const selectedInstance = useMemo(
    () => (agentIdFilter ? instances.find((i) => i.id === agentIdFilter) ?? null : null),
    [instances, agentIdFilter],
  );

  const visibleLogs = useMemo(() => {
    if (agentIdFilter) {
      return logs.filter((l) => l.agent_id === agentIdFilter);
    }
    if (roleFilter === "all") return logs;
    return logs.filter((l) => roleForLogEntry(l) === roleFilter);
  }, [logs, roleFilter, agentIdFilter]);

  const listRef = useRef<HTMLOListElement>(null);
  useEffect(() => {
    const el = listRef.current;
    if (open && el) el.scrollTop = el.scrollHeight;
  }, [open, visibleLogs]);

  if (!open) return null;

  const errors = visibleLogs.filter((l) => l.level === "error").length;
  const shownTabs = roleStats.filter(
    (t) =>
      t.key === "all" ||
      t.count > 0 ||
      t.key === roleFilter ||
      activeAgents.some((a) => a.role === t.key),
  );
  const isFiltered = roleFilter !== "all" || Boolean(agentIdFilter);

  return (
    <section className="runtime-log-drawer" role="region" aria-label="実行ログ">
      <header className="runtime-log-head">
        <ScrollText size={13} aria-hidden="true" />
        <h4>実行ログ</h4>
        <span className="runtime-log-count">
          {isFiltered ? `${visibleLogs.length} / ${logs.length} 件` : `${logs.length} 件`}
        </span>
        {errors > 0 && <span className="runtime-log-errors">エラー {errors}</span>}
        <span className="runtime-log-actions">
          <CopyButton text={visibleLogs.map(formatLogLine).join("\n")} label="実行ログをコピー" />
          <button type="button" className="copy-btn" onClick={onClear} aria-label="実行ログをクリア" title="実行ログをクリア">
            <Trash2 size={12} aria-hidden="true" />
            <span>クリア</span>
          </button>
          <button type="button" className="icon-btn" onClick={onClose} aria-label="実行ログを閉じる" title="閉じる">
            <X size={14} aria-hidden="true" />
          </button>
        </span>
      </header>

      {(shownTabs.length > 1 || roleInstances.length > 0) && (
        <div className="runtime-log-controls">
          {shownTabs.length > 1 && (
            <div className="runtime-log-tabs" role="tablist" aria-label="役割別の実行ログ絞り込み">
              {shownTabs.map((t) => (
                <button
                  key={t.key}
                  type="button"
                  role="tab"
                  aria-selected={!agentIdFilter && roleFilter === t.key}
                  className={`runtime-log-tab${!agentIdFilter && roleFilter === t.key ? " active" : ""}`}
                  onClick={() => setRole(t.key)}
                >
                  <span>{t.label}</span>
                  <span className="chip-count">{t.count}</span>
                  {t.errors > 0 && <span className="runtime-tab-err">{t.errors}</span>}
                </button>
              ))}
            </div>
          )}

          {roleInstances.length > 0 && (
            <div className="runtime-instance-bar">
              <label className="runtime-instance-label">
                <span>個別エージェント:</span>
                <select
                  aria-label="個別エージェントを選択"
                  className="runtime-instance-select"
                  value={agentIdFilter ?? ""}
                  onChange={(e) => setAgentId(e.target.value || null)}
                >
                  <option value="">すべてのインスタンス（{roleInstances.length} 件）</option>
                  {roleInstances.map((inst) => (
                    <option key={inst.id} value={inst.id}>
                      {inst.live ? "● 稼働中 " : ""}
                      {inst.label}（{inst.count} 件{inst.errors > 0 ? ` / エラー ${inst.errors}` : ""}）
                    </option>
                  ))}
                </select>
              </label>
              {selectedInstance && (
                <button
                  type="button"
                  className="runtime-instance-clear"
                  onClick={() => setAgentId(null)}
                  title="個別エージェントの絞り込みを解除"
                >
                  <X size={11} aria-hidden="true" /> 絞り込み解除
                </button>
              )}
            </div>
          )}
        </div>
      )}

      {visibleLogs.length === 0 ? (
        <p className="runtime-log-empty">
          {selectedInstance?.live
            ? `「${selectedInstance.label}」のログ出力を待機しています…`
            : logs.length === 0
              ? "まだ記録はありません。メッセージを送ると、裏で動くプロセスの様子がここに流れます。"
              : "該当するエージェントの実行ログはまだありません。"}
        </p>
      ) : (
        <ol className="runtime-log-list" aria-label="実行ログの行" ref={listRef}>
          {visibleLogs.map((e) => (
            <li key={e.id} className={`runtime-log-line level-${e.level}`} data-level={e.level}>
              <time dateTime={e.timestamp}>{formatLogTime(e.timestamp)}</time>
              <span className="log-level">{LEVEL_LABEL[e.level] ?? e.level}</span>
              <span className="log-source" title={e.agent_label ?? undefined}>
                {e.source}
              </span>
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
  label = "俯瞰エージェントが考えています…",
  onOpenLogs,
}: {
  startedAt: number;
  latest: RuntimeLogEntry | null;
  label?: string;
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
        <span className="thinking-text">{label}</span>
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
