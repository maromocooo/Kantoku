import { useCallback, useEffect, useMemo, useState } from "react";
import { createPortal } from "react-dom";
import {
  AlertCircle,
  AlertTriangle,
  ArrowRight,
  Check,
  CheckCircle2,
  ChevronRight,
  Clock,
  Eye,
  FileDiff,
  FileText,
  GitBranch,
  GitMerge,
  Layers,
  ListChecks,
  Loader2,
  Lock,
  MessageSquare,
  Pencil,
  RefreshCw,
  ShieldCheck,
  Sparkles,
  Terminal,
  UserCheck,
  X,
  XCircle,
} from "lucide-react";
import kantokuSquircle from "../assets/kantoku-squircle.png";
import {
  errorText,
  planDetails,
  type ActiveAgent,
  type CapabilityItem,
  type CapabilityStatus,
  type KantokuApi,
  type PartState,
  type PartStatus,
  type Plan,
  type PlanDetails,
  type PlanStep,
  type Project,
  type TaskProgressReport,
} from "../api";
import AgentBadge from "../components/AgentBadge";
import CopyButton from "../components/CopyButton";
import Markdown from "../components/Markdown";
import { formatPartSummary, humanPartScope, splitPartInstructions } from "../components/partFormat";
import { PLAN_STATUS_LABEL } from "../components/PlanCard";
import { formatDuration } from "../components/VerificationLogModal";

interface Props {
  api: KantokuApi;
  project: Project;
  activeAgents?: ActiveAgent[];
  onOpenChat?: () => void;
  onAskInChat?: (prefill: string) => void;
}

type ViewLayout = "capabilities" | "waves" | "status";
type StatusFilter = "all" | "active" | "review_pending" | "merged" | "pending" | "failed";

export const CAPABILITY_STATUS_META: Record<CapabilityStatus, { label: string; shortLabel: string; cls: string }> = {
  unstarted: { label: "未着手", shortLabel: "未着手", cls: "unstarted" },
  in_progress: { label: "作業中", shortLabel: "作業中", cls: "in-progress" },
  verify_pending: { label: "検証待ち（Daihon 未検証）", shortLabel: "検証待ち", cls: "verify-pending" },
  passed: { label: "通った（Daihon 検証済み）", shortLabel: "通った", cls: "passed" },
  stuck: { label: "詰まり中", shortLabel: "詰まり中", cls: "stuck" },
};

function formatWaitElapsed(sinceIso: string | null | undefined, nowMs: number): string | null {
  if (!sinceIso) return null;
  const start = Date.parse(sinceIso);
  if (Number.isNaN(start)) return null;
  const diffSec = Math.max(0, Math.floor((nowMs - start) / 1000));
  if (diffSec < 60) return `${diffSec}秒`;
  const mins = Math.floor(diffSec / 60);
  const secs = diffSec % 60;
  if (mins < 60) return `${mins}分${secs > 0 ? `${secs}秒` : ""}`;
  const hours = Math.floor(mins / 60);
  const remMins = mins % 60;
  return `${hours}時間${remMins > 0 ? `${remMins}分` : ""}`;
}

export const PART_STATUS_META: Record<
  PartStatus,
  { label: string; cls: string; group: "active" | "review_pending" | "merged" | "pending" | "failed" }
> = {
  pending: { label: "待機中", cls: "pending", group: "pending" },
  running: { label: "開発中", cls: "running", group: "active" },
  verifying: { label: "単体検証中", cls: "verifying", group: "active" },
  review_pending: { label: "確認待ち", cls: "review", group: "review_pending" },
  needs_input: { label: "回答待ち", cls: "review", group: "review_pending" },
  approved: { label: "承認済み", cls: "approved", group: "active" },
  revising: { label: "修正待ち", cls: "revising", group: "active" },
  merging: { label: "統合中", cls: "merging", group: "active" },
  merged: { label: "統合済み", cls: "merged", group: "merged" },
  failed: { label: "失敗", cls: "failed", group: "failed" },
};

export const TASK_KIND_LABEL: Record<string, string> = {
  design: "設計",
  implement: "実装",
  refactor: "リファクタ",
  test: "テスト",
  verify: "検証",
  fix: "修正",
  review: "レビュー",
  docs: "ドキュメント",
  research: "調査",
  boilerplate: "雛形",
};

export { humanPartScope };

function buildApprovalGuide(
  part: PartState,
  dependents: PartState[],
  remainingUnmerged: number,
): { headline: string; detail: string; impact: string } {
  const passCount = part.verification_results.filter((r) => r.success).length;
  const fileCount = part.changed_files.length;
  const facts: string[] = [];
  if (passCount > 0) facts.push(`単体テスト ✓${passCount} 件通過`);
  if (fileCount > 0) facts.push(`${fileCount} ファイル変更`);
  if (part.branch_name) facts.push(`ブランチ ${part.branch_name}`);
  const detail =
    facts.length > 0
      ? `${facts.join("・")}。実装内容と受け入れ基準・差分に問題がないか確認してください。`
      : "作業エージェントの実装が完了しました。内容と受け入れ基準・差分に問題がないか確認してください。";

  let impact: string;
  if (dependents.length > 0) {
    const names = dependents.map((d) => `「${d.title}」(${d.part_key})`).join("、");
    impact = `承認するとメインへ統合され、後続パーツ（${names}）の開発が自動で始まります。`;
  } else if (remainingUnmerged <= 1) {
    impact = "承認するとメインへ統合され、全パーツ統合後の総合検証＆Daihon シナリオテストへ進みます。";
  } else {
    impact = "承認するとメインへ統合されます（他パーツの統合完了後に総合検証＆シナリオテストへ進みます）。";
  }

  return {
    headline: "承認のお願い：このパーツの変更をメインへ統合してよいですか？",
    detail,
    impact,
  };
}

function isActiveStatus(s: PartStatus): boolean {
  return s === "running" || s === "verifying" || s === "merging" || s === "revising" || s === "approved";
}

function partElapsedLabel(part: PartState): string | null {
  if (!part.started_at) return null;
  const start = Date.parse(part.started_at);
  if (Number.isNaN(start)) return null;
  const end = part.finished_at ? Date.parse(part.finished_at) : Date.now();
  if (Number.isNaN(end) || end < start) return null;
  return formatDuration(end - start);
}

/**
 * Dedicated visual board for scenario-decomposed parallel parts:
 * 3-stage pipeline header, concurrency meter, wave or kanban grouping
 * (unbounded part count), per-part unit test results, inline human-checkpoint
 * approval / revision feedback, and a diff inspector modal.
 */
function isManualCap(cap: CapabilityItem): boolean {
  return cap.mode.toLowerCase() === "manual";
}

interface DerivedManualGuide {
  commands: string[];
  steps: string[];
  docs: string[];
  isFallback: boolean;
}

/**
 * Resolve concrete human verification instructions for a `[manual]` capability.
 * Uses explicit `cap.manual_steps` / `cap.manual_commands` when available, and
 * falls back to deriving actionable hints from plan usage commands, approach
 * notes, and linked parts' acceptance criteria & generated docs.
 */
function deriveManualGuide(
  cap: CapabilityItem,
  linkedParts: PartState[],
  plan: Plan,
  details: PlanDetails,
): DerivedManualGuide {
  const docs = Array.from(
    new Set(
      linkedParts
        .flatMap((p) => p.changed_files ?? [])
        .map((f) => f.path)
        .filter((path) => path.startsWith("docs/") || path.endsWith(".md")),
    ),
  );
  const explicitSteps = (cap.manual_steps ?? []).map((s) => s.trim()).filter(Boolean);
  const explicitCommands = (cap.manual_commands ?? []).map((s) => s.trim()).filter(Boolean);
  if (explicitSteps.length > 0 || explicitCommands.length > 0) {
    return {
      commands: explicitCommands,
      steps:
        explicitSteps.length > 0
          ? explicitSteps
          : [`実機で「${cap.title}」を確認し、問題なければ「確認OK（通ったにする）」を押してください。`],
      docs,
      isFallback: false,
    };
  }

  const commands = Array.from(
    new Set(
      [...(details.usage_commands ?? []), ...(details.final_report?.usage_commands ?? [])]
        .map((s) => s.trim())
        .filter(Boolean),
    ),
  );

  const steps: string[] = [];
  if (commands.length > 0) {
    steps.push("下のコマンドを実行して、最新のビルド反映・起動を行います。");
  }
  if (docs.length > 0) {
    steps.push(`関連ドキュメント（${docs.slice(0, 3).join(" / ")}）を開き、記録された内容を確認します。`);
  }
  const approachLines = (plan.approach ?? "")
    .split("\n")
    .map((l) => l.replace(/^[\s\-*•>]+/, "").trim())
    .filter((l) => l.length > 8 && !l.startsWith("#"))
    .filter((l) => /手動|実機|お手元|入れ直|コピーして|開いて/.test(l))
    .slice(0, 2);
  for (const line of approachLines) {
    if (!steps.includes(line)) steps.push(line);
  }
  const criteria = Array.from(
    new Set(
      linkedParts
        .flatMap((p) => p.acceptance_criteria ?? [])
        .map((s) => s.trim())
        .filter(Boolean),
    ),
  ).slice(0, 3);
  for (const c of criteria) {
    if (!steps.includes(c)) steps.push(`確認観点: ${c}`);
  }
  if (steps.length === 0) {
    steps.push(`実機で操作し、「${cap.title}」が意図どおりに動くか確認します。`);
  }
  steps.push("期待どおりなら「✓ 確認OK（通ったにする）」、不具合があれば「✕ ダメだった」で状況を記録してください。");

  return { commands, steps, docs, isFallback: true };
}

export default function PartsBoardView({ api, project, activeAgents = [], onOpenChat, onAskInChat }: Props) {
  const [plans, setPlans] = useState<Plan[]>([]);
  const [selectedPlanId, setSelectedPlanId] = useState<string | null>(null);
  const [layout, setLayout] = useState<ViewLayout | null>(null);
  const [filter, setFilter] = useState<StatusFilter>("all");
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [busyCapId, setBusyCapId] = useState<string | null>(null);
  const [generatingGuideId, setGeneratingGuideId] = useState<string | null>(null);
  const [bulkApproving, setBulkApproving] = useState(false);
  const [inspectedKey, setInspectedKey] = useState<string | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const list = await api.listPlans(project.id);
      setPlans(list);
      setSelectedPlanId((prev) => {
        if (prev && list.some((p) => p.id === prev)) return prev;
        // Prefer the latest non-superseded plan that has parts, else latest plan.
        const rev = [...list].reverse();
        const withParts = rev.find((p) => p.status !== "superseded" && (planDetails(p).parts?.length ?? 0) > 0);
        const latestActive = rev.find((p) => p.status !== "superseded");
        return withParts?.id ?? latestActive?.id ?? rev[0]?.id ?? null;
      });
    } catch (e) {
      setError(errorText(e));
    } finally {
      setLoading(false);
    }
  }, [api, project.id]);

  useEffect(() => {
    void load();
  }, [load]);

  // Real-time part & plan updates.
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let disposed = false;
    api
      .onOrchestratorEvent((event) => {
        if (event.type === "plan_updated" && event.plan.project_id === project.id) {
          setPlans((prev) => {
            const idx = prev.findIndex((p) => p.id === event.plan.id);
            if (idx >= 0) {
              const next = [...prev];
              next[idx] = event.plan;
              return next;
            }
            return [...prev, event.plan];
          });
          setSelectedPlanId((prev) => prev ?? event.plan.id);
        } else if (event.type === "part_updated") {
          setPlans((prev) =>
            prev.map((p) => {
              if (p.id !== event.plan_id) return p;
              const d = planDetails(p);
              const parts = (d.parts ?? []).map((pt) => (pt.part_key === event.part.part_key ? event.part : pt));
              return { ...p, details_json: JSON.stringify({ ...d, parts }) };
            }),
          );
        } else if (event.type === "progress_report_added") {
          setPlans((prev) =>
            prev.map((p) => {
              if (p.id !== event.plan_id) return p;
              const d = planDetails(p);
              const existing = d.progress_reports ?? [];
              if (existing.some((r) => r.id === event.report.id)) return p;
              return { ...p, details_json: JSON.stringify({ ...d, progress_reports: [...existing, event.report] }) };
            }),
          );
        } else if (event.type === "capability_verify_requested") {
          const requestedAt = new Date().toISOString();
          setPlans((prev) =>
            prev.map((p) => {
              if (p.id !== event.plan_id) return p;
              const d = planDetails(p);
              const idSet = new Set(event.capability_ids);
              const capabilities = (d.capabilities ?? []).map((c) =>
                idSet.has(c.daihon_check_id) ? { ...c, verify_requested_at: requestedAt } : c,
              );
              return { ...p, details_json: JSON.stringify({ ...d, capabilities }) };
            }),
          );
        } else if (event.type === "plan_completed" || event.type === "plan_failed") {
          void load();
        }
      })
      .then((u) => {
        if (disposed) u();
        else unlisten = u;
      })
      .catch(() => {
        /* ignore outside Tauri */
      });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [api, project.id, load]);

  const plan = useMemo(() => plans.find((p) => p.id === selectedPlanId) ?? null, [plans, selectedPlanId]);
  const details = useMemo(() => planDetails(plan), [plan]);
  const parts = details.parts ?? [];
  const capabilities = details.capabilities ?? [];
  const progressReports = details.progress_reports ?? [];
  const hasCapabilities = capabilities.length > 0;
  const effectiveLayout: ViewLayout =
    layout === null ? (hasCapabilities ? "capabilities" : "waves") : !hasCapabilities && layout === "capabilities" ? "waves" : layout;

  const hasVerifyPending = useMemo(
    () => capabilities.some((c) => c.status === "verify_pending"),
    [capabilities],
  );
  useEffect(() => {
    if (!hasVerifyPending) return;
    setNowMs(Date.now());
    const id = window.setInterval(() => setNowMs(Date.now()), 1000);
    return () => window.clearInterval(id);
  }, [hasVerifyPending]);

  const capabilityById = useMemo(() => {
    const map = new Map<string, CapabilityItem>();
    for (const c of capabilities) map.set(c.daihon_check_id, c);
    return map;
  }, [capabilities]);

  const unassignedCapabilities = useMemo(() => {
    if (parts.length === 0) return [];
    const assigned = new Set(parts.flatMap((p) => p.capability_ids ?? []));
    return capabilities.filter((c) => !assigned.has(c.daihon_check_id));
  }, [capabilities, parts]);

  const capabilityCounts = useMemo(() => {
    const c = {
      total: capabilities.length,
      passed: 0,
      verifyPending: 0,
      autoVerifyPending: 0,
      manualVerifyPending: 0,
      inProgress: 0,
      unstarted: 0,
      stuck: 0,
    };
    for (const cap of capabilities) {
      if (cap.status === "passed") c.passed += 1;
      else if (cap.status === "verify_pending") {
        c.verifyPending += 1;
        if (isManualCap(cap)) c.manualVerifyPending += 1;
        else c.autoVerifyPending += 1;
      } else if (cap.status === "in_progress") c.inProgress += 1;
      else if (cap.status === "stuck") c.stuck += 1;
      else c.unstarted += 1;
    }
    return c;
  }, [capabilities]);

  const manualReadyCaps = useMemo(
    () => capabilities.filter((c) => isManualCap(c) && c.status === "verify_pending"),
    [capabilities],
  );

  const counts = useMemo(() => {
    const c = { total: parts.length, active: 0, review: 0, merged: 0, pending: 0, failed: 0 };
    for (const p of parts) {
      if (p.status === "merged") c.merged += 1;
      else if (p.status === "review_pending" || p.status === "needs_input") c.review += 1;
      else if (p.status === "failed") c.failed += 1;
      else if (isActiveStatus(p.status)) c.active += 1;
      else c.pending += 1;
    }
    return c;
  }, [parts]);

  const mergedKeySet = useMemo(() => new Set(parts.filter((p) => p.status === "merged").map((p) => p.part_key)), [parts]);
  const remainingUnmerged = counts.total - counts.merged;

  const stepById = useMemo(() => {
    const map = new Map<string, PlanStep>();
    for (const s of plan?.steps ?? []) {
      map.set(s.id, s);
    }
    return map;
  }, [plan]);

  const partTitleByKey = useMemo(() => {
    const map = new Map<string, string>();
    for (const p of parts) {
      map.set(p.part_key, p.title);
    }
    return map;
  }, [parts]);

  const dependentsByKey = useMemo(() => {
    const map = new Map<string, PartState[]>();
    for (const p of parts) {
      for (const dep of p.depends_on) {
        const list = map.get(dep) ?? [];
        list.push(p);
        map.set(dep, list);
      }
    }
    return map;
  }, [parts]);

  const filteredParts = useMemo(() => {
    if (filter === "all") return parts;
    return parts.filter((p) => PART_STATUS_META[p.status]?.group === filter);
  }, [parts, filter]);

  const waves = useMemo(() => {
    const byWave = new Map<number, PartState[]>();
    for (const p of filteredParts) {
      const list = byWave.get(p.wave) ?? [];
      list.push(p);
      byWave.set(p.wave, list);
    }
    return [...byWave.entries()].sort((a, b) => a[0] - b[0]);
  }, [filteredParts]);

  const inspectedPart = useMemo(
    () => (inspectedKey ? parts.find((p) => p.part_key === inspectedKey) ?? null : null),
    [parts, inspectedKey],
  );

  async function handleApprove(partKey: string) {
    if (!plan) return;
    setBusyKey(partKey);
    setError(null);
    try {
      const updated = await api.approvePart(plan.id, partKey);
      setPlans((prev) => prev.map((p) => (p.id === updated.id ? updated : p)));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusyKey(null);
    }
  }

  async function handleApproveAllPending() {
    if (!plan) return;
    const pendingKeys = parts.filter((p) => p.status === "review_pending").map((p) => p.part_key);
    if (pendingKeys.length === 0) return;
    setBulkApproving(true);
    setError(null);
    try {
      let latest = plan;
      for (const k of pendingKeys) {
        latest = await api.approvePart(plan.id, k);
      }
      setPlans((prev) => prev.map((p) => (p.id === latest.id ? latest : p)));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBulkApproving(false);
    }
  }

  async function handleRevise(partKey: string, feedback: string) {
    if (!plan || !feedback.trim()) return;
    setBusyKey(partKey);
    setError(null);
    try {
      const updated = await api.requestPartRevision(plan.id, partKey, feedback.trim());
      setPlans((prev) => prev.map((p) => (p.id === updated.id ? updated : p)));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusyKey(null);
    }
  }

  async function handleAnswerPart(partKey: string, questionId: string, answer: string) {
    if (!answer.trim()) return;
    setBusyKey(partKey);
    setError(null);
    try {
      const updated = await api.answerClarification(
        questionId,
        [{ question_id: "q1", answer: answer.trim() }],
        false,
      );
      if (updated) {
        setPlans((prev) => prev.map((p) => (p.id === updated.id ? updated : p)));
      } else {
        await load();
      }
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusyKey(null);
    }
  }

  async function handleMarkManualCapability(checkId: string, passed: boolean, reason?: string) {
    if (!plan) return;
    setBusyCapId(checkId);
    setError(null);
    try {
      const updated = await api.markManualCapability(plan.id, checkId, passed, reason?.trim() || null);
      setPlans((prev) => prev.map((p) => (p.id === updated.id ? updated : p)));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusyCapId(null);
    }
  }

  async function handleGenerateManualGuide(checkId: string) {
    if (!plan) return;
    setGeneratingGuideId(checkId);
    setError(null);
    try {
      const updated = await api.generateManualGuide(plan.id, checkId);
      setPlans((prev) => prev.map((p) => (p.id === updated.id ? updated : p)));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setGeneratingGuideId(null);
    }
  }

  const configuredWorkers = details.max_parallel_workers ?? 3;
  const effectiveWorkers = details.effective_parallel_workers ?? configuredWorkers;
  const isFallbackSerial =
    Boolean(details.parallel_fallback_reason) || effectiveWorkers < configuredWorkers;
  const liveWorkerCount = activeAgents.filter(
    (a) => a.role === "worker" && (!a.project_id || a.project_id === project.id),
  ).length;
  const runningSlotCount = Math.max(counts.active, liveWorkerCount);

  const stage1Done = parts.length > 0;
  const stage2Done = parts.length > 0 && counts.merged === counts.total;
  const stage3Done = plan?.status === "completed";
  const stage3Active = plan?.status === "verifying";

  const pctMerged = counts.total > 0 ? Math.round((counts.merged / counts.total) * 100) : 0;
  const pctReview = counts.total > 0 ? Math.round((counts.review / counts.total) * 100) : 0;
  const pctActive = counts.total > 0 ? Math.round((counts.active / counts.total) * 100) : 0;
  const pctFailed = counts.total > 0 ? Math.round((counts.failed / counts.total) * 100) : 0;

  return (
    <section className="parts-board" aria-label="パーツ並列開発ボード" data-testid="parts-board">
      <div className="parts-toolbar">
        <div className="parts-plan-picker">
          <Layers size={15} aria-hidden="true" />
          <select
            aria-label="表示するプランを選択"
            value={selectedPlanId ?? ""}
            onChange={(e) => setSelectedPlanId(e.target.value || null)}
            disabled={plans.length === 0}
          >
            {plans.length === 0 ? (
              <option value="">プランがまだありません</option>
            ) : (
              [...plans].reverse().map((p) => {
                const pd = planDetails(p);
                const pCount = pd.parts?.length ?? 0;
                return (
                  <option key={p.id} value={p.id}>
                    [{PLAN_STATUS_LABEL[p.status] ?? p.status}] {p.goal}
                    {pCount > 0 ? `（${pCount} パーツ）` : "（順次実行）"}
                  </option>
                );
              })
            )}
          </select>
        </div>
        <div className="parts-toolbar-actions">
          <div className="segmented" role="group" aria-label="表示レイアウト">
            {hasCapabilities && (
              <button
                type="button"
                className={effectiveLayout === "capabilities" ? "seg-btn active" : "seg-btn"}
                onClick={() => setLayout("capabilities")}
              >
                できること別
              </button>
            )}
            <button
              type="button"
              className={effectiveLayout === "waves" ? "seg-btn active" : "seg-btn"}
              onClick={() => setLayout("waves")}
            >
              ウェーブ別（依存順）
            </button>
            <button
              type="button"
              className={effectiveLayout === "status" ? "seg-btn active" : "seg-btn"}
              onClick={() => setLayout("status")}
            >
              ステータス別
            </button>
          </div>
          <button type="button" className="btn ghost sm" onClick={() => void load()} disabled={loading}>
            <RefreshCw size={13} className={loading ? "spin" : undefined} aria-hidden="true" />
            更新
          </button>
        </div>
      </div>

      {error && (
        <p className="banner error" role="alert">
          {error}
        </p>
      )}

      {!plan || parts.length === 0 ? (
        <div className="parts-empty card">
          <img src={kantokuSquircle} alt="" className="hero-emblem" aria-hidden="true" />
          <h3>シナリオをパーツ分解して並列開発しましょう</h3>
          <p className="muted">
            俯瞰チャットで要望やシナリオを伝えると、Kantoku が自動でパーツ（上限なし）へ分解し、git worktree
            で隔離しながら最大並列数まで同時開発＆単体検証を進めます。全パーツが揃ったら自動で統合して Daihon
            シナリオテストを走らせます。
          </p>
          {onOpenChat && (
            <button type="button" className="btn primary" onClick={onOpenChat}>
              <MessageSquare size={14} aria-hidden="true" />
              俯瞰チャットで依頼する
            </button>
          )}
        </div>
      ) : (
        <>
          {/* 3-stage pipeline hero */}
          <div className="parts-hero card" data-testid="parts-pipeline-hero">
            <div className="parts-hero-top">
              <div>
                <p className="eyebrow">シナリオ並列開発パイプライン</p>
                <h3>{plan.goal}</h3>
              </div>
              <div className="parts-hero-badges">
                <span
                  className={`meta-pill ${isFallbackSerial ? "fallback-warn" : ""}`}
                  title={details.parallel_fallback_reason ?? undefined}
                  data-testid="parallel-slots-pill"
                >
                  <GitBranch size={12} aria-hidden="true" />
                  並列枠 {Math.min(runningSlotCount, effectiveWorkers)} / {effectiveWorkers}
                  {effectiveWorkers < configuredWorkers ? `（設定 ${configuredWorkers}）` : ""}
                </span>
                <span className={`meta-pill ${details.require_part_approval ? "checkpoint-on" : ""}`}>
                  <Eye size={12} aria-hidden="true" />
                  パーツ確認: {details.require_part_approval ? "ON" : "OFF（自動統合）"}
                </span>
                <span className={`status-pill pill-${plan.status}`}>{PLAN_STATUS_LABEL[plan.status] ?? plan.status}</span>
              </div>
            </div>

            {details.parallel_fallback_reason && (
              <div className="parts-fallback-banner" role="status" data-testid="parallel-fallback-banner">
                <AlertTriangle size={14} aria-hidden="true" />
                <span>{details.parallel_fallback_reason}</span>
              </div>
            )}

            <ol className="pipeline-stages" aria-label="開発フェーズ">
              <li className={`stage-item ${stage1Done ? "done" : "current"}`}>
                <span className="stage-num">{stage1Done ? <Check size={12} /> : "1"}</span>
                <div>
                  <strong>シナリオ分解</strong>
                  <span>全 {counts.total} パーツ（上限なし）</span>
                </div>
              </li>
              <li className="stage-arrow" aria-hidden="true">
                <ChevronRight size={14} />
              </li>
              <li className={`stage-item ${stage2Done ? "done" : counts.active > 0 || counts.review > 0 ? "current" : ""}`}>
                <span className="stage-num">
                  {stage2Done ? <Check size={12} /> : counts.active > 0 ? <Loader2 size={12} className="spin" /> : "2"}
                </span>
                <div>
                  <strong>パーツ並列開発＆単体検証</strong>
                  <span>
                    統合済み {counts.merged}/{counts.total}
                    {counts.active > 0 ? ` ・ 稼働中 ${counts.active}` : ""}
                    {counts.review > 0 ? ` ・ 確認待ち ${counts.review}` : ""}
                  </span>
                </div>
              </li>
              <li className="stage-arrow" aria-hidden="true">
                <ChevronRight size={14} />
              </li>
              <li className={`stage-item ${stage3Done ? "done" : stage3Active ? "current" : ""}`}>
                <span className="stage-num">
                  {stage3Done ? <Check size={12} /> : stage3Active ? <Loader2 size={12} className="spin" /> : "3"}
                </span>
                <div>
                  <strong>統合検証＆シナリオテスト</strong>
                  <span>{stage3Done ? "完了" : stage3Active ? "検証・見張り実行中…" : "全パーツ統合後に実行"}</span>
                </div>
              </li>
            </ol>

            {/* Segmented stacked progress bar */}
            <div className="parts-stacked-bar" aria-label={`パーツ進捗 ${pctMerged}% 完了`}>
              {pctMerged > 0 && <div className="bar-seg seg-merged" style={{ width: `${pctMerged}%` }} />}
              {pctReview > 0 && <div className="bar-seg seg-review" style={{ width: `${pctReview}%` }} />}
              {pctActive > 0 && <div className="bar-seg seg-active" style={{ width: `${pctActive}%` }} />}
              {pctFailed > 0 && <div className="bar-seg seg-failed" style={{ width: `${pctFailed}%` }} />}
            </div>

            <div className="parts-filter-row" role="tablist" aria-label="パーツの絞り込み">
              {(
                [
                  ["all", "すべて", counts.total],
                  ["active", "稼働中", counts.active],
                  ["review_pending", "確認待ち", counts.review],
                  ["merged", "統合済み", counts.merged],
                  ["pending", "待機中", counts.pending],
                  ["failed", "失敗", counts.failed],
                ] as [StatusFilter, string, number][]
              ).map(([id, label, n]) => (
                <button
                  key={id}
                  type="button"
                  role="tab"
                  aria-selected={filter === id}
                  className={`filter-pill ${filter === id ? "active" : ""} ${id === "review_pending" && n > 0 ? "has-review" : ""}`}
                  onClick={() => setFilter(id)}
                >
                  {label}
                  <span className="filter-count">{n}</span>
                </button>
              ))}
            </div>
          </div>

          {counts.review > 0 && (
            <div className="parts-review-banner" role="status" data-testid="parts-review-banner">
              <div className="parts-review-banner-text">
                <Eye size={16} aria-hidden="true" />
                <div>
                  <strong>確認待ちのパーツが {counts.review} 件あります</strong>
                  <p>
                    単体テスト通過済みのパーツを確認し、「OK（承認して統合）」または「修正を指示」を選んでください（確認中も独立した他パーツは裏で並列開発が続きます）。
                  </p>
                </div>
              </div>
              {counts.review >= 2 && (
                <button
                  type="button"
                  className="btn primary sm"
                  onClick={() => void handleApproveAllPending()}
                  disabled={bulkApproving}
                >
                  {bulkApproving ? <Loader2 size={13} className="spin" aria-hidden="true" /> : <Check size={13} aria-hidden="true" />}
                  確認待ち {counts.review} 件をすべて承認
                </button>
              )}
            </div>
          )}

          {effectiveLayout === "capabilities" ? (
            <div className="capabilities-board" data-testid="capabilities-board">
              <div className="cap-summary-bar" data-testid="cap-summary-bar">
                <span className="cap-sum-pill st-passed">
                  <CheckCircle2 size={12} aria-hidden="true" />
                  通った（Daihon 検証済み） {capabilityCounts.passed}/{capabilityCounts.total}
                </span>
                {capabilityCounts.manualVerifyPending > 0 && (
                  <span className="cap-sum-pill st-manual-pending" data-testid="cap-sum-manual-pending">
                    <UserCheck size={12} aria-hidden="true" />
                    手動確認待ち（あなた） {capabilityCounts.manualVerifyPending}
                  </span>
                )}
                <span className="cap-sum-pill st-verify-pending">
                  <Clock size={12} aria-hidden="true" />
                  検証待ち {capabilityCounts.autoVerifyPending}
                </span>
                <span className="cap-sum-pill st-in-progress">作業中 {capabilityCounts.inProgress}</span>
                <span className="cap-sum-pill st-unstarted">未着手 {capabilityCounts.unstarted}</span>
                {capabilityCounts.stuck > 0 && (
                  <span className="cap-sum-pill st-stuck">詰まり中 {capabilityCounts.stuck}</span>
                )}
              </div>

              {manualReadyCaps.length > 0 && (
                <div className="cap-manual-banner" role="status" data-testid="manual-verify-banner">
                  <UserCheck size={16} aria-hidden="true" />
                  <div>
                    <strong>あなたが実機で確認できる手動項目が {manualReadyCaps.length} 件あります</strong>
                    <p>
                      実装パーツの統合が完了しています（Daihon の自動見張りは手動項目をスキップします）。各カードの「あなたが確認する手順」に沿って確認し、「確認OK」または「ダメだった」を記録してください。
                    </p>
                  </div>
                </div>
              )}

              {unassignedCapabilities.length > 0 && (
                <div className="cap-gap-banner prominent" role="status" data-testid="capability-gap-banner">
                  <AlertTriangle size={15} aria-hidden="true" />
                  <div>
                    <strong>抜けている項目（どのタスクにも未割当）が {unassignedCapabilities.length} 件あります</strong>
                    <p>
                      {unassignedCapabilities
                        .map((c) => `${c.daihon_check_id}「${c.title}」`)
                        .join(" / ")}
                    </p>
                  </div>
                </div>
              )}

              <div className="capabilities-list">
                {capabilities.map((cap) => {
                  const linked = filteredParts.filter((p) => (p.capability_ids ?? []).includes(cap.daihon_check_id));
                  const allLinked = parts.filter((p) => (p.capability_ids ?? []).includes(cap.daihon_check_id));
                  const isGap = allLinked.length === 0;
                  const manual = isManualCap(cap);
                  const isManualVerifyPending = manual && cap.status === "verify_pending";
                  const cmeta = CAPABILITY_STATUS_META[cap.status] ?? CAPABILITY_STATUS_META.unstarted;
                  const statusCls = isManualVerifyPending ? "manual-pending" : cmeta.cls;
                  const statusLabel = isManualVerifyPending ? "手動確認待ち（あなた）" : cmeta.label;
                  const waitElapsed =
                    cap.status === "verify_pending" ? formatWaitElapsed(cap.verify_pending_since, nowMs) : null;
                  const manualGuide = manual ? deriveManualGuide(cap, allLinked, plan, details) : null;
                  return (
                    <section
                      key={cap.daihon_check_id}
                      className={`capability-card status-${statusCls}${isGap ? " is-gap" : ""}`}
                      data-testid="capability-card"
                      data-check-id={cap.daihon_check_id}
                      data-cap-status={cap.status}
                    >
                      <header className="capability-card-head">
                        <div className="capability-head-main">
                          <code className="cap-id-chip">{cap.daihon_check_id}</code>
                          <span className={`cap-mode-chip mode-${cap.mode}`}>
                            {manual ? "手動確認" : "自動検証"}
                          </span>
                          {cap.origin === "daihon" && (
                            <span className="cap-origin-pill sm origin-daihon">
                              <Lock size={10} aria-hidden="true" /> Daihon 正本
                            </span>
                          )}
                          <h4>{cap.title}</h4>
                        </div>
                        <div className="capability-head-status">
                          {isGap && <span className="cap-gap-pill">抜け（未割当）</span>}
                          <span className={`cap-status-pill st-${statusCls}`} data-testid="capability-status-pill">
                            {cap.status === "passed" && <CheckCircle2 size={12} aria-hidden="true" />}
                            {isManualVerifyPending && <UserCheck size={12} aria-hidden="true" />}
                            {!isManualVerifyPending && cap.status === "verify_pending" && (
                              <Clock size={12} aria-hidden="true" />
                            )}
                            {cap.status === "in_progress" && <Loader2 size={12} className="spin" aria-hidden="true" />}
                            {cap.status === "stuck" && <AlertCircle size={12} aria-hidden="true" />}
                            {statusLabel}
                          </span>
                        </div>
                      </header>

                      {cap.status === "verify_pending" && !manual && (
                        <div className="cap-verify-pending-bar" data-testid="cap-verify-timer">
                          <Loader2 size={12} className="spin" aria-hidden="true" />
                          <span>
                            {cap.verify_requested_at
                              ? "Daihon 監視役へ即時検証を依頼済み（完了すると「通った」に変わります）"
                              : "全パーツ統合済み — Daihon 監視役の検証待ち"}
                          </span>
                          {waitElapsed && (
                            <span className="cap-wait-elapsed">
                              <Clock size={11} aria-hidden="true" /> 検証待ち経過 {waitElapsed}
                            </span>
                          )}
                        </div>
                      )}

                      {manual && manualGuide && (isManualVerifyPending || cap.status === "stuck") && (
                        <ManualVerificationGuide
                          cap={cap}
                          guide={manualGuide}
                          commandPurposes={details.command_purposes}
                          waitElapsed={waitElapsed}
                          busy={busyCapId === cap.daihon_check_id}
                          generating={generatingGuideId === cap.daihon_check_id}
                          onMark={(passed, reason) => void handleMarkManualCapability(cap.daihon_check_id, passed, reason)}
                          onGenerate={() => void handleGenerateManualGuide(cap.daihon_check_id)}
                          onAskInChat={onAskInChat}
                        />
                      )}

                      {manual &&
                        manualGuide &&
                        !isManualVerifyPending &&
                        cap.status !== "stuck" &&
                        cap.status !== "passed" && (
                          <details className="cap-manual-preview">
                            <summary>
                              <UserCheck size={12} aria-hidden="true" />
                              全パーツ統合後にあなたが確認する手順を見る
                            </summary>
                            <ManualVerificationGuide
                              cap={cap}
                              guide={manualGuide}
                              commandPurposes={details.command_purposes}
                              waitElapsed={null}
                              busy={busyCapId === cap.daihon_check_id}
                              generating={generatingGuideId === cap.daihon_check_id}
                              onMark={(passed, reason) =>
                                void handleMarkManualCapability(cap.daihon_check_id, passed, reason)
                              }
                              onGenerate={() => void handleGenerateManualGuide(cap.daihon_check_id)}
                              onAskInChat={onAskInChat}
                              previewOnly
                            />
                          </details>
                        )}

                      {cap.status === "verify_pending" && cap.needs_reverify && cap.last_verified_at && (
                        <p className="cap-reverify-note">
                          {manual
                            ? "前回確認後に新しい変更が統合されたため、もう一度実機で確認してください。"
                            : "前回通過後に新しい変更が統合されたため、Daihon の再検証が完了するまで「検証待ち」に戻しています。"}
                        </p>
                      )}

                      {cap.latest_note && (
                        <p className="cap-latest-note">
                          <ListChecks size={11} aria-hidden="true" /> Daihon 確認メモ: {cap.latest_note}
                        </p>
                      )}

                      {linked.length > 0 ? (
                        <div className={linked.length === 1 ? "parts-grid single-card" : "parts-grid"}>
                          {linked.map((part) => (
                            <PartCard
                              key={part.part_key}
                              part={part}
                              step={stepById.get(part.step_id)}
                              dependents={dependentsByKey.get(part.part_key) ?? []}
                              partTitleByKey={partTitleByKey}
                              remainingUnmerged={remainingUnmerged}
                              mergedKeys={mergedKeySet}
                              busy={busyKey === part.part_key || bulkApproving}
                              onApprove={() => void handleApprove(part.part_key)}
                              onRevise={(fb) => void handleRevise(part.part_key, fb)}
                              onAnswer={
                                part.pending_question_id
                                  ? (ans) => void handleAnswerPart(part.part_key, part.pending_question_id!, ans)
                                  : undefined
                              }
                              onInspect={() => setInspectedKey(part.part_key)}
                            />
                          ))}
                        </div>
                      ) : isGap ? (
                        <p className="muted small cap-empty-parts">
                          この項目に紐づくタスクがまだありません（抜け）。俯瞰チャットで追加を依頼できます。
                        </p>
                      ) : (
                        <p className="muted small cap-empty-parts">
                          紐づくパーツ {allLinked.length} 件は現在の絞り込み条件で非表示になっています。
                        </p>
                      )}
                    </section>
                  );
                })}
              </div>

              {(() => {
                const unlinked = filteredParts.filter((p) => (p.capability_ids ?? []).length === 0);
                if (unlinked.length === 0) return null;
                return (
                  <section className="capability-card status-unstarted">
                    <header className="capability-card-head">
                      <div className="capability-head-main">
                        <h4>「できること」未紐づけのパーツ（{unlinked.length} 件）</h4>
                      </div>
                    </header>
                    <div className={unlinked.length === 1 ? "parts-grid single-card" : "parts-grid"}>
                      {unlinked.map((part) => (
                        <PartCard
                          key={part.part_key}
                          part={part}
                          step={stepById.get(part.step_id)}
                          dependents={dependentsByKey.get(part.part_key) ?? []}
                          partTitleByKey={partTitleByKey}
                          remainingUnmerged={remainingUnmerged}
                          mergedKeys={mergedKeySet}
                          busy={busyKey === part.part_key || bulkApproving}
                          onApprove={() => void handleApprove(part.part_key)}
                          onRevise={(fb) => void handleRevise(part.part_key, fb)}
                          onAnswer={
                            part.pending_question_id
                              ? (ans) => void handleAnswerPart(part.part_key, part.pending_question_id!, ans)
                              : undefined
                          }
                          onInspect={() => setInspectedKey(part.part_key)}
                        />
                      ))}
                    </div>
                  </section>
                );
              })()}

              {progressReports.length > 0 && (
                <ProgressReportFeed reports={progressReports} capabilityById={capabilityById} />
              )}
            </div>
          ) : effectiveLayout === "waves" ? (
            <div className="parts-waves">
              {waves.map(([waveIdx, list]) => {
                const waveDone = list.filter((p) => p.status === "merged").length;
                return (
                  <section key={waveIdx} className="wave-section" data-testid={`wave-section-${waveIdx}`}>
                    <header className="wave-head">
                      <span className="wave-pill">Wave {waveIdx + 1}</span>
                      <span className="wave-desc">
                        {waveIdx === 0
                          ? "依存なし — 最初から並列開発できます"
                          : `Wave ${waveIdx} までの前提パーツ統合後に並列開始`}
                      </span>
                      <span className="wave-progress">
                        {waveDone}/{list.length} 統合済み
                      </span>
                    </header>
                    <div className={list.length === 1 ? "parts-grid single-card" : "parts-grid"}>
                      {list.map((part) => (
                        <PartCard
                          key={part.part_key}
                          part={part}
                          step={stepById.get(part.step_id)}
                          dependents={dependentsByKey.get(part.part_key) ?? []}
                          partTitleByKey={partTitleByKey}
                          remainingUnmerged={remainingUnmerged}
                          mergedKeys={mergedKeySet}
                          busy={busyKey === part.part_key || bulkApproving}
                          onApprove={() => void handleApprove(part.part_key)}
                          onRevise={(fb) => void handleRevise(part.part_key, fb)}
                          onAnswer={
                            part.pending_question_id
                              ? (ans) => void handleAnswerPart(part.part_key, part.pending_question_id!, ans)
                              : undefined
                          }
                          onInspect={() => setInspectedKey(part.part_key)}
                        />
                      ))}
                    </div>
                  </section>
                );
              })}
            </div>
          ) : (
            <div className="parts-kanban">
              {(
                [
                  { id: "pending", title: "待機・依存待ち", items: filteredParts.filter((p) => p.status === "pending") },
                  { id: "active", title: "並列開発・検証中", items: filteredParts.filter((p) => isActiveStatus(p.status)) },
                  {
                    id: "review_pending",
                    title: "ユーザー確認・回答待ち",
                    items: filteredParts.filter((p) => p.status === "review_pending" || p.status === "needs_input"),
                  },
                  { id: "merged", title: "統合済み", items: filteredParts.filter((p) => p.status === "merged") },
                  { id: "failed", title: "失敗・要修正", items: filteredParts.filter((p) => p.status === "failed") },
                ] as const
              )
                .filter((col) => col.items.length > 0 || col.id !== "failed")
                .map((col) => (
                  <section key={col.id} className={`kanban-col col-${col.id}`}>
                    <header className="kanban-head">
                      <h4>{col.title}</h4>
                      <span className="kanban-count">{col.items.length}</span>
                    </header>
                    <div className="kanban-list">
                      {col.items.length === 0 ? (
                        <p className="muted small kanban-empty">該当なし</p>
                      ) : (
                        col.items.map((part) => (
                          <PartCard
                            key={part.part_key}
                            part={part}
                            step={stepById.get(part.step_id)}
                            dependents={dependentsByKey.get(part.part_key) ?? []}
                            partTitleByKey={partTitleByKey}
                            remainingUnmerged={remainingUnmerged}
                            mergedKeys={mergedKeySet}
                            busy={busyKey === part.part_key || bulkApproving}
                            onApprove={() => void handleApprove(part.part_key)}
                            onRevise={(fb) => void handleRevise(part.part_key, fb)}
                            onAnswer={
                              part.pending_question_id
                                ? (ans) => void handleAnswerPart(part.part_key, part.pending_question_id!, ans)
                                : undefined
                            }
                            onInspect={() => setInspectedKey(part.part_key)}
                          />
                        ))
                      )}
                    </div>
                  </section>
                ))}
            </div>
          )}

          {effectiveLayout !== "capabilities" && progressReports.length > 0 && (
            <ProgressReportFeed reports={progressReports} capabilityById={capabilityById} />
          )}
        </>
      )}

      {plan && inspectedPart && (
        <PartDetailModal
          api={api}
          plan={plan}
          part={inspectedPart}
          step={stepById.get(inspectedPart.step_id)}
          dependents={dependentsByKey.get(inspectedPart.part_key) ?? []}
          partTitleByKey={partTitleByKey}
          remainingUnmerged={remainingUnmerged}
          mergedKeys={mergedKeySet}
          busy={busyKey === inspectedPart.part_key}
          onApprove={() => void handleApprove(inspectedPart.part_key)}
          onRevise={(fb) => void handleRevise(inspectedPart.part_key, fb)}
          onClose={() => setInspectedKey(null)}
        />
      )}
    </section>
  );
}

function PartCard({
  part,
  step,
  dependents,
  partTitleByKey,
  remainingUnmerged,
  mergedKeys,
  busy,
  onApprove,
  onRevise,
  onAnswer,
  onInspect,
}: {
  part: PartState;
  step?: PlanStep;
  dependents: PartState[];
  partTitleByKey: Map<string, string>;
  remainingUnmerged: number;
  mergedKeys: Set<string>;
  busy: boolean;
  onApprove: () => void;
  onRevise: (feedback: string) => void;
  onAnswer?: (answer: string) => void;
  onInspect: () => void;
}) {
  const [revisingOpen, setRevisingOpen] = useState(false);
  const [summaryExpanded, setSummaryExpanded] = useState(false);
  const [feedback, setFeedback] = useState("");
  const [answerDraft, setAnswerDraft] = useState("");
  const meta = PART_STATUS_META[part.status] ?? { label: part.status, cls: "pending", group: "pending" };
  const blockedDeps = part.depends_on.filter((d) => !mergedKeys.has(d));
  const waitingOnDeps = part.status === "pending" && blockedDeps.length > 0;
  const statusLabel = waitingOnDeps ? "依存待ち" : meta.label;
  const elapsed = partElapsedLabel(part);
  const passCount = part.verification_results.filter((r) => r.success).length;
  const failCount = part.verification_results.length - passCount;
  const kindLabel = step?.kind ? TASK_KIND_LABEL[step.kind] ?? null : null;
  const scopeText = humanPartScope(step?.instructions);
  const expectedPaths = step?.expected_paths ?? [];
  const formattedSummary = useMemo(() => (part.summary ? formatPartSummary(part.summary) : null), [part.summary]);
  const visibleBullets = formattedSummary
    ? summaryExpanded
      ? formattedSummary.bullets
      : formattedSummary.bullets.slice(0, 3)
    : [];
  const hiddenBulletCount = formattedSummary ? Math.max(0, formattedSummary.bullets.length - visibleBullets.length) : 0;
  const approvalGuide =
    part.status === "review_pending" ? buildApprovalGuide(part, dependents, remainingUnmerged) : null;

  function submitFeedback() {
    if (!feedback.trim()) return;
    onRevise(feedback.trim());
    setFeedback("");
    setRevisingOpen(false);
  }

  return (
    <article
      className={`part-card status-${meta.cls}${waitingOnDeps ? " dep-blocked" : ""}`}
      data-testid="part-card"
      data-part-key={part.part_key}
      data-part-status={part.status}
    >
      <header className="part-card-head">
        <div className="part-card-ids">
          <code className="part-key-chip">{part.part_key}</code>
          {kindLabel && <span className="part-kind-pill">{kindLabel}</span>}
          <span className={`part-status-pill pill-${meta.cls}`}>
            {isActiveStatus(part.status) && <Loader2 size={11} className="spin" aria-hidden="true" />}
            {part.status === "merged" && <GitMerge size={11} aria-hidden="true" />}
            {part.status === "review_pending" && <Eye size={11} aria-hidden="true" />}
            {part.status === "failed" && <AlertCircle size={11} aria-hidden="true" />}
            {statusLabel}
          </span>
        </div>
        <AgentBadge agent={part.assigned_agent} />
      </header>

      <h4 className="part-card-title">{part.title}</h4>

      {part.capability_ids && part.capability_ids.length > 0 && (
        <div className="part-cap-tags" aria-label="対応するできること項目">
          {part.capability_ids.map((cid) => (
            <code key={cid} className="cap-id-chip sm">
              {cid}
            </code>
          ))}
        </div>
      )}

      {part.last_achieved && (
        <div className="part-self-report" data-testid="part-self-report">
          <span className="self-report-pill">実装ワーカーの自己申告</span>
          <p>{part.last_achieved}</p>
        </div>
      )}

      {(scopeText || (expectedPaths.length > 0 && part.changed_files.length === 0)) && (
        <div className="part-scope-box" data-testid="part-scope">
          <span className="part-section-label">このパーツで作るもの</span>
          {scopeText && <p className="part-scope-text">{scopeText}</p>}
          {expectedPaths.length > 0 && part.changed_files.length === 0 && (
            <div className="part-paths-row" aria-label="対象ファイル範囲">
              {expectedPaths.slice(0, 4).map((p) => (
                <code key={p} className="part-path-chip" title={p}>
                  {p}
                </code>
              ))}
              {expectedPaths.length > 4 && (
                <span className="muted small">+{expectedPaths.length - 4}</span>
              )}
            </div>
          )}
        </div>
      )}

      {(part.depends_on.length > 0 || dependents.length > 0) && (
        <div className="part-relations">
          {part.depends_on.length > 0 && (
            <div className="part-deps" aria-label="前提パーツ">
              <span className="part-deps-label">依存:</span>
              {part.depends_on.map((dep) => {
                const ok = mergedKeys.has(dep);
                return (
                  <span key={dep} className={`dep-chip ${ok ? "ok" : "wait"}`} title={partTitleByKey.get(dep) ?? dep}>
                    {ok ? "✓" : "⏳"} {dep}
                  </span>
                );
              })}
            </div>
          )}
          {dependents.length > 0 && (
            <div className="part-deps" aria-label="このパーツ完了後に開始する後続パーツ">
              <span className="part-deps-label">
                <ArrowRight size={10} aria-hidden="true" /> 後続:
              </span>
              {dependents.map((d) => (
                <span key={d.part_key} className="dep-chip unlock" title={d.title}>
                  {d.part_key}
                </span>
              ))}
            </div>
          )}
        </div>
      )}

      {part.acceptance_criteria.length > 0 && (
        <div className="part-criteria-block">
          <span className="part-section-label">受け入れ基準（OK条件）</span>
          <ul className="part-criteria">
            {part.acceptance_criteria.slice(0, 3).map((c, idx) => (
              <li key={idx}>{c}</li>
            ))}
            {part.acceptance_criteria.length > 3 && (
              <li className="muted">ほか {part.acceptance_criteria.length - 3} 項目</li>
            )}
          </ul>
        </div>
      )}

      {(formattedSummary || part.changed_files.length > 0) && (
        <div className="part-summary-block" data-testid="part-summary">
          <span className="part-section-label">実装・確認された内容</span>
          {formattedSummary && (
            <>
              <p className="part-summary-lead">{formattedSummary.lead}</p>
              {visibleBullets.length > 0 && (
                <ul className="part-summary-bullets">
                  {visibleBullets.map((b, idx) => (
                    <li key={idx}>{b}</li>
                  ))}
                </ul>
              )}
              {(hiddenBulletCount > 0 || (summaryExpanded && formattedSummary.bullets.length > 3)) && (
                <button
                  type="button"
                  className="part-expand-btn"
                  onClick={() => setSummaryExpanded((v) => !v)}
                >
                  {summaryExpanded ? "折りたたむ" : `ほか ${hiddenBulletCount} 項目を表示`}
                </button>
              )}
            </>
          )}
          {part.changed_files.length > 0 && (
            <div className="part-paths-row" aria-label="変更されたファイル">
              {part.changed_files.slice(0, 4).map((f) => (
                <code
                  key={f.path}
                  className={`part-path-chip change-${f.change}`}
                  title={`${f.change}: ${f.path}`}
                >
                  {f.path}
                </code>
              ))}
              {part.changed_files.length > 4 && (
                <button type="button" className="part-path-more" onClick={onInspect}>
                  ほか {part.changed_files.length - 4} 件を見る
                </button>
              )}
            </div>
          )}
        </div>
      )}

      {part.blocker_question && (
        <p className="part-feedback-note">
          <MessageSquare size={11} aria-hidden="true" /> 確認質問: {part.blocker_question}
        </p>
      )}
      {part.error && <p className="part-error">{part.error}</p>}
      {part.review_feedback && (
        <p className="part-feedback-note">
          <Pencil size={11} aria-hidden="true" /> 修正指示: {part.review_feedback}
        </p>
      )}

      {part.verification_results.length > 0 ? (
        <ul className="part-verify-pills">
          {part.verification_results.map((r, i) => (
            <li key={`${r.command}-${i}`} className={`part-verify-pill ${r.success ? "ok" : "ng"}`} title={r.command}>
              {r.success ? <CheckCircle2 size={11} aria-hidden="true" /> : <XCircle size={11} aria-hidden="true" />}
              <code className="truncate">{r.command}</code>
              <span>{formatDuration(r.duration_ms)}</span>
            </li>
          ))}
        </ul>
      ) : part.verification_commands.length > 0 ? (
        <div className="part-planned-verify">
          <ShieldCheck size={11} aria-hidden="true" />
          <code className="truncate">{part.verification_commands[0]}</code>
          {part.verification_commands.length > 1 && <span className="muted">+{part.verification_commands.length - 1}</span>}
        </div>
      ) : null}

      {part.status === "needs_input" && onAnswer && (
        <div className="part-checkpoint-box part-answer-box" data-testid="part-answer-box">
          <textarea
            rows={2}
            value={answerDraft}
            onChange={(e) => setAnswerDraft(e.target.value)}
            placeholder="質問への回答を入力してください（回答するとこのパーツだけ再開します）"
            aria-label={`${part.title} への質問回答`}
            disabled={busy}
          />
          <div className="part-revise-actions">
            <button
              type="button"
              className="btn primary sm"
              disabled={busy || !answerDraft.trim()}
              onClick={() => {
                onAnswer(answerDraft.trim());
                setAnswerDraft("");
              }}
            >
              {busy ? <Loader2 size={12} className="spin" aria-hidden="true" /> : <Check size={12} aria-hidden="true" />}
              回答して作業を再開
            </button>
          </div>
        </div>
      )}

      {(part.status === "review_pending" || part.status === "failed") && (
        <div className="part-checkpoint-box" data-testid="part-checkpoint-actions">
          {approvalGuide && (
            <div className="part-approval-guide" data-testid="part-approval-guide">
              <div className="part-approval-guide-head">
                <Eye size={13} aria-hidden="true" />
                <span>{approvalGuide.headline}</span>
              </div>
              <p>{approvalGuide.detail}</p>
              <p className="part-approval-impact">{approvalGuide.impact}</p>
            </div>
          )}
          <div className="part-checkpoint-btns">
            {part.status === "review_pending" && (
              <button type="button" className="btn ok-btn sm" onClick={onApprove} disabled={busy}>
                {busy ? <Loader2 size={12} className="spin" aria-hidden="true" /> : <Check size={12} aria-hidden="true" />}
                OK（承認して統合）
              </button>
            )}
            <button type="button" className="btn sm" onClick={onInspect} disabled={busy}>
              <FileDiff size={12} aria-hidden="true" />
              差分・詳細を確認
            </button>
            <button
              type="button"
              className="btn ghost sm"
              onClick={() => setRevisingOpen((v) => !v)}
              disabled={busy}
            >
              <Pencil size={12} aria-hidden="true" />
              {part.status === "failed" ? "修正を指示して再試行" : "修正を指示"}
            </button>
          </div>
          {revisingOpen && (
            <div className="part-revise-form">
              <textarea
                rows={2}
                value={feedback}
                onChange={(e) => setFeedback(e.target.value)}
                placeholder="直してほしい点・追加したい観点を具体的に書いてください…"
                aria-label={`${part.title} への修正指示`}
              />
              <div className="part-revise-actions">
                <button type="button" className="btn ghost sm" onClick={() => setRevisingOpen(false)}>
                  キャンセル
                </button>
                <button
                  type="button"
                  className="btn primary sm"
                  onClick={submitFeedback}
                  disabled={!feedback.trim() || busy}
                >
                  修正を依頼して再テスト
                </button>
              </div>
            </div>
          )}
        </div>
      )}

      <footer className="part-card-foot">
        <div className="part-card-meta">
          <span>
            <FileDiff size={11} aria-hidden="true" /> {part.changed_files.length} 件
          </span>
          {part.verification_results.length > 0 && (
            <span>
              <Terminal size={11} aria-hidden="true" /> ✓{passCount}
              {failCount > 0 ? ` / ×${failCount}` : ""}
            </span>
          )}
          {part.attempts > 0 && <span>試行 {part.attempts}</span>}
          {elapsed && (
            <span>
              <Clock size={11} aria-hidden="true" /> {elapsed}
            </span>
          )}
        </div>
        <button type="button" className="part-inspect-btn" onClick={onInspect}>
          詳細・差分
        </button>
      </footer>
    </article>
  );
}

function PartDetailModal({
  api,
  plan,
  part,
  step,
  dependents,
  partTitleByKey,
  remainingUnmerged,
  mergedKeys,
  busy,
  onApprove,
  onRevise,
  onClose,
}: {
  api: KantokuApi;
  plan: Plan;
  part: PartState;
  step?: PlanStep;
  dependents: PartState[];
  partTitleByKey: Map<string, string>;
  remainingUnmerged: number;
  mergedKeys: Set<string>;
  busy: boolean;
  onApprove: () => void;
  onRevise: (feedback: string) => void;
  onClose: () => void;
}) {
  const [diff, setDiff] = useState<string | null>(null);
  const [loadingDiff, setLoadingDiff] = useState(true);
  const [feedback, setFeedback] = useState("");
  const resolvedStep = step ?? plan.steps.find((s) => s.id === part.step_id);
  const kindLabel = resolvedStep?.kind ? TASK_KIND_LABEL[resolvedStep.kind] ?? null : null;
  const parsedInstructions = useMemo(() => splitPartInstructions(resolvedStep?.instructions), [resolvedStep?.instructions]);
  const formattedSummary = useMemo(() => (part.summary ? formatPartSummary(part.summary) : null), [part.summary]);
  const approvalGuide =
    part.status === "review_pending" ? buildApprovalGuide(part, dependents, remainingUnmerged) : null;

  useEffect(() => {
    let cancelled = false;
    setLoadingDiff(true);
    api
      .getPartDiff(plan.id, part.part_key)
      .then((text) => {
        if (!cancelled) setDiff(text);
      })
      .catch(() => {
        if (!cancelled) setDiff("");
      })
      .finally(() => {
        if (!cancelled) setLoadingDiff(false);
      });
    return () => {
      cancelled = true;
    };
  }, [api, plan.id, part.part_key, part.attempts, part.status]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  const meta = PART_STATUS_META[part.status] ?? { label: part.status, cls: "pending", group: "pending" };

  const modal = (
    <div
      className="modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label={`パーツ詳細: ${part.title}`}
      data-testid="part-detail-modal"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="modal-panel part-detail-panel">
        <header className="modal-head">
          <div className="part-detail-head-title">
            <code className="part-key-chip">{part.part_key}</code>
            {kindLabel && <span className="part-kind-pill">{kindLabel}</span>}
            <h3>{part.title}</h3>
            <span className={`part-status-pill pill-${meta.cls}`}>{meta.label}</span>
            <AgentBadge agent={part.assigned_agent} />
          </div>
          <button type="button" className="icon-btn" aria-label="閉じる" onClick={onClose}>
            <X size={16} aria-hidden="true" />
          </button>
        </header>

        <div className="modal-body part-detail-body">
          {approvalGuide && (
            <div className="part-approval-guide" data-testid="modal-approval-guide">
              <div className="part-approval-guide-head">
                <Eye size={13} aria-hidden="true" />
                <span>{approvalGuide.headline}</span>
              </div>
              <p>{approvalGuide.detail}</p>
              <p className="part-approval-impact">{approvalGuide.impact}</p>
            </div>
          )}

          {(parsedInstructions.modalBody ||
            parsedInstructions.clarifications ||
            (resolvedStep?.expected_paths?.length ?? 0) > 0 ||
            part.depends_on.length > 0 ||
            dependents.length > 0) && (
            <section className="detail-block">
              <h4>このパーツで作るもの・位置づけ</h4>
              {parsedInstructions.modalBody && (
                <Markdown text={parsedInstructions.modalBody} className="detail-md" />
              )}
              {parsedInstructions.clarifications && (
                <details className="detail-clarifications">
                  <summary>設計前の確認質問への回答（折りたたみ）</summary>
                  <Markdown text={parsedInstructions.clarifications} className="detail-md" />
                </details>
              )}
              {(resolvedStep?.expected_paths?.length ?? 0) > 0 && (
                <div className="part-paths-row" aria-label="想定する対象ファイル範囲">
                  <span className="part-deps-label">対象範囲:</span>
                  {resolvedStep!.expected_paths!.map((p) => (
                    <code key={p} className="part-path-chip">
                      {p}
                    </code>
                  ))}
                </div>
              )}
              {part.depends_on.length > 0 && (
                <div className="part-deps" aria-label="前提パーツ">
                  <span className="part-deps-label">前提パーツ:</span>
                  {part.depends_on.map((dep) => {
                    const ok = mergedKeys.has(dep);
                    return (
                      <span key={dep} className={`dep-chip ${ok ? "ok" : "wait"}`}>
                        {ok ? "✓" : "⏳"} {dep}
                        {partTitleByKey.get(dep) ? `（${partTitleByKey.get(dep)}）` : ""}
                      </span>
                    );
                  })}
                </div>
              )}
              {dependents.length > 0 && (
                <div className="part-deps" aria-label="後続パーツ">
                  <span className="part-deps-label">統合後に解放される後続パーツ:</span>
                  {dependents.map((d) => (
                    <span key={d.part_key} className="dep-chip unlock">
                      {d.part_key}（{d.title}）
                    </span>
                  ))}
                </div>
              )}
            </section>
          )}

          {formattedSummary && (
            <section className="detail-block">
              <h4>実装結果サマリー（作業エージェント報告）</h4>
              <p className="part-summary-lead">{formattedSummary.lead}</p>
              {formattedSummary.bullets.length > 0 && (
                <ul className="part-summary-bullets">
                  {formattedSummary.bullets.map((b, idx) => (
                    <li key={idx}>{b}</li>
                  ))}
                </ul>
              )}
            </section>
          )}

          {part.error && (
            <section className="detail-block">
              <h4>エラー詳細</h4>
              <p className="part-error">{part.error}</p>
            </section>
          )}

          {part.acceptance_criteria.length > 0 && (
            <section className="detail-block">
              <h4>受け入れ基準（OK条件）</h4>
              <ul className="part-criteria">
                {part.acceptance_criteria.map((c, i) => (
                  <li key={i}>{c}</li>
                ))}
              </ul>
            </section>
          )}

          {part.verification_results.length > 0 && (
            <section className="detail-block">
              <h4>パーツ単体テストの結果</h4>
              <ul className="detail-verify-list">
                {part.verification_results.map((r, i) => (
                  <li key={`${r.command}-${i}`} className={`detail-verify-item ${r.success ? "ok" : "ng"}`}>
                    <div className="detail-verify-head">
                      {r.success ? <CheckCircle2 size={13} /> : <XCircle size={13} />}
                      <code>{r.command}</code>
                      <span className="muted">
                        exit {r.exit_code ?? "-"} ・ {formatDuration(r.duration_ms)}
                      </span>
                    </div>
                    {(r.stdout_tail || r.stderr_tail) && (
                      <pre className="detail-verify-output">
                        {[r.stdout_tail, r.stderr_tail].filter(Boolean).join("\n")}
                      </pre>
                    )}
                  </li>
                ))}
              </ul>
            </section>
          )}

          {part.changed_files.length > 0 && (
            <section className="detail-block">
              <h4>変更ファイル（{part.changed_files.length} 件）</h4>
              <ul className="changed-files">
                {part.changed_files.map((f) => (
                  <li key={f.path}>
                    <span className={`change change-${f.change}`}>{f.change}</span> <code>{f.path}</code>
                  </li>
                ))}
              </ul>
            </section>
          )}

          <section className="detail-block">
            <h4>差分プレビュー{part.branch_name ? `（${part.branch_name}）` : ""}</h4>
            {loadingDiff ? (
              <p className="muted small">差分を読み込み中…</p>
            ) : diff ? (
              <pre className="part-diff-pre">
                {diff.split("\n").map((line, i) => {
                  const cls =
                    line.startsWith("+") && !line.startsWith("+++")
                      ? "diff-add"
                      : line.startsWith("-") && !line.startsWith("---")
                        ? "diff-del"
                        : line.startsWith("@@") || line.startsWith("+++") || line.startsWith("---")
                          ? "diff-hunk"
                          : "";
                  return (
                    <span key={i} className={`diff-line ${cls}`}>
                      {line}
                      {"\n"}
                    </span>
                  );
                })}
              </pre>
            ) : (
              <p className="muted small">表示できる差分はありません。</p>
            )}
          </section>
        </div>

        {(part.status === "review_pending" || part.status === "failed") && (
          <footer className="part-detail-foot">
            <div className="part-detail-revise">
              <input
                type="text"
                value={feedback}
                onChange={(e) => setFeedback(e.target.value)}
                placeholder="修正指示があれば入力（例: エッジケースのテストも追加して）"
                aria-label="修正指示"
              />
              <button
                type="button"
                className="btn ghost sm"
                disabled={!feedback.trim() || busy}
                onClick={() => {
                  onRevise(feedback.trim());
                  setFeedback("");
                }}
              >
                <Pencil size={12} aria-hidden="true" />
                修正を指示
              </button>
            </div>
            {part.status === "review_pending" && (
              <button type="button" className="btn ok-btn" disabled={busy} onClick={onApprove}>
                {busy ? <Loader2 size={13} className="spin" aria-hidden="true" /> : <Check size={13} aria-hidden="true" />}
                OK（承認して統合）
              </button>
            )}
          </footer>
        )}
      </div>
    </div>
  );

  return createPortal(modal, document.body);
}

function ProgressReportFeed({
  reports,
  capabilityById,
}: {
  reports: TaskProgressReport[];
  capabilityById: Map<string, CapabilityItem>;
}) {
  const ordered = [...reports].reverse();
  return (
    <section className="progress-feed card" aria-label="小出し進捗フィード" data-testid="progress-reports-feed">
      <header className="progress-feed-head">
        <div>
          <h4>
            <Sparkles size={14} aria-hidden="true" /> タスク完了ごとの小出し進捗（全 {reports.length} 件）
          </h4>
          <p className="muted small">
            「できるようになったこと」は実装ワーカーの自己申告です。最終的な「通った」判定は Daihon 監視役の検証結果に従います。
          </p>
        </div>
      </header>
      <ol className="progress-feed-list">
        {ordered.map((r) => (
          <li key={r.id} className="progress-feed-item" data-testid="progress-report-item">
            <div className="progress-feed-meta">
              <code className="part-key-chip sm">{r.part_key}</code>
              <strong>{r.part_title}</strong>
              <AgentBadge agent={r.worker} />
              <span className="muted small progress-feed-time">
                {new Date(r.created_at).toLocaleTimeString("ja-JP", {
                  hour: "2-digit",
                  minute: "2-digit",
                  second: "2-digit",
                })}
              </span>
            </div>

            {r.capability_ids.length > 0 && (
              <div className="progress-feed-caps">
                {r.capability_ids.map((cid) => {
                  const cap = capabilityById.get(cid);
                  const st = cap ? CAPABILITY_STATUS_META[cap.status] : null;
                  const isManualWait = cap ? isManualCap(cap) && cap.status === "verify_pending" : false;
                  return (
                    <span key={cid} className="progress-cap-chip">
                      <code>{cid}</code>
                      {cap && <span className="truncate">{cap.title}</span>}
                      {st && (
                        <em className={`cap-mini-st st-${isManualWait ? "manual-pending" : st.cls}`}>
                          {isManualWait ? "手動確認待ち" : st.shortLabel}
                        </em>
                      )}
                    </span>
                  );
                })}
              </div>
            )}

            <div className="progress-self-report-row">
              <span className="self-report-pill" data-testid="self-report-badge">
                実装ワーカーの自己申告
              </span>
              <span className="progress-achieved-text">{r.achieved_self_report}</span>
            </div>

            {r.decisions.length > 0 && (
              <div className="progress-detail-group">
                <span className="progress-detail-label">エージェントが自分で決めたこと:</span>
                <ul>
                  {r.decisions.map((d, idx) => (
                    <li key={idx}>{d}</li>
                  ))}
                </ul>
              </div>
            )}

            {r.spec_changes.length > 0 && (
              <div className="progress-detail-group is-spec-change">
                <span className="progress-detail-label">仕様からの変更・調整:</span>
                <ul>
                  {r.spec_changes.map((s, idx) => (
                    <li key={idx}>{s}</li>
                  ))}
                </ul>
              </div>
            )}
          </li>
        ))}
      </ol>
    </section>
  );
}

interface ManualGuideProps {
  cap: CapabilityItem;
  guide: DerivedManualGuide;
  commandPurposes?: Record<string, string>;
  waitElapsed: string | null;
  busy: boolean;
  generating: boolean;
  onMark: (passed: boolean, reason?: string) => void;
  onGenerate: () => void;
  onAskInChat?: (prefill: string) => void;
  previewOnly?: boolean;
}

function ManualVerificationGuide({
  cap,
  guide,
  commandPurposes,
  waitElapsed,
  busy,
  generating,
  onMark,
  onGenerate,
  onAskInChat,
  previewOnly = false,
}: ManualGuideProps) {
  const [ngOpen, setNgOpen] = useState(false);
  const [ngReason, setNgReason] = useState("");

  function submitNg(openChatAfter: boolean) {
    const trimmed = ngReason.trim();
    onMark(false, trimmed || undefined);
    setNgOpen(false);
    setNgReason("");
    if (openChatAfter && onAskInChat) {
      const detail = trimmed ? `\n確認結果・起きたこと:\n${trimmed}` : "";
      onAskInChat(
        `手動確認 ${cap.daihon_check_id}「${cap.title}」を実機で確認したところ NG でした。${detail}\n\n原因を調べて修正してもらえますか？`,
      );
    }
  }

  return (
    <div className="cap-manual-guide" data-testid="cap-manual-guide">
      <div className="cap-manual-guide-head">
        <div className="cap-manual-guide-title">
          <UserCheck size={14} aria-hidden="true" />
          <strong>あなたが確認する手順</strong>
          {waitElapsed && (
            <span className="cap-manual-elapsed">
              <Clock size={11} aria-hidden="true" /> 確認待ち {waitElapsed}
            </span>
          )}
        </div>
        <button
          type="button"
          className="btn ghost xs"
          onClick={onGenerate}
          disabled={generating || busy}
          data-testid="generate-manual-guide-btn"
          title="俯瞰エージェントがリポジトリの docs / README を参照して具体的な確認手順・コマンドを生成します"
        >
          {generating ? (
            <Loader2 size={12} className="spin" aria-hidden="true" />
          ) : (
            <Sparkles size={12} aria-hidden="true" />
          )}
          {generating ? "手順を作成中…" : guide.isFallback ? "詳しい確認手順を生成" : "手順を再生成"}
        </button>
      </div>

      {guide.commands.length > 0 && (
        <div className="cap-manual-cmds" aria-label="手動確認用コマンド">
          <span className="cap-manual-sublabel">
            <Terminal size={11} aria-hidden="true" /> 実行するコマンド
          </span>
          <ul className="cap-manual-cmd-list">
            {guide.commands.map((cmd, idx) => (
              <li key={`${idx}-${cmd}`} className="cap-manual-cmd-row">
                <div className="cap-manual-cmd-main">
                  <code>{cmd}</code>
                  <CopyButton text={cmd} label={`確認コマンド ${idx + 1} をコピー`} />
                </div>
                {commandPurposes?.[cmd] && <span className="cap-manual-cmd-purpose">{commandPurposes[cmd]}</span>}
              </li>
            ))}
          </ul>
        </div>
      )}

      <ol className="cap-manual-steps">
        {guide.steps.map((step, idx) => (
          <li key={idx}>{step}</li>
        ))}
      </ol>

      {guide.docs.length > 0 && (
        <div className="cap-manual-docs">
          <FileText size={11} aria-hidden="true" />
          <span>参照ドキュメント:</span>
          {guide.docs.slice(0, 4).map((doc) => (
            <code key={doc}>{doc}</code>
          ))}
        </div>
      )}

      {!previewOnly && (
        <>
          <div className="cap-manual-actions">
            <button
              type="button"
              className="btn primary sm"
              disabled={busy}
              onClick={() => onMark(true)}
              data-testid="manual-pass-btn"
            >
              {busy ? <Loader2 size={12} className="spin" aria-hidden="true" /> : <Check size={13} aria-hidden="true" />}
              確認OK（通ったにする）
            </button>
            <button
              type="button"
              className="btn ghost sm danger"
              disabled={busy}
              onClick={() => setNgOpen((v) => !v)}
              data-testid="manual-fail-toggle-btn"
            >
              <XCircle size={13} aria-hidden="true" />
              ダメだった（NG を記録）
            </button>
            {onAskInChat && (
              <button
                type="button"
                className="btn ghost sm"
                disabled={busy}
                onClick={() =>
                  onAskInChat(
                    `手動確認 ${cap.daihon_check_id}「${cap.title}」の確認手順や結果について相談したいです。`,
                  )
                }
              >
                <MessageSquare size={12} aria-hidden="true" />
                チャットで相談
              </button>
            )}
          </div>

          {ngOpen && (
            <div className="cap-manual-ng-box" data-testid="manual-ng-form">
              <textarea
                rows={2}
                value={ngReason}
                onChange={(e) => setNgReason(e.target.value)}
                placeholder="何がどう違ったか・出たエラーなどを記入してください（空でも記録できます）"
                aria-label="NG の理由"
              />
              <div className="cap-manual-ng-btns">
                <button
                  type="button"
                  className="btn ghost sm danger"
                  disabled={busy}
                  onClick={() => submitNg(false)}
                  data-testid="manual-fail-submit-btn"
                >
                  NG として Daihon に記録
                </button>
                {onAskInChat && (
                  <button
                    type="button"
                    className="btn primary sm"
                    disabled={busy}
                    onClick={() => submitNg(true)}
                  >
                    NG を記録して俯瞰チャットで修正依頼
                  </button>
                )}
                <button type="button" className="btn ghost sm" onClick={() => setNgOpen(false)}>
                  キャンセル
                </button>
              </div>
            </div>
          )}
        </>
      )}
    </div>
  );
}
