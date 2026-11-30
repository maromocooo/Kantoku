import { useCallback, useEffect, useMemo, useState } from "react";
import { createPortal } from "react-dom";
import {
  AlertCircle,
  ArrowRight,
  Check,
  CheckCircle2,
  ChevronRight,
  Clock,
  Eye,
  FileDiff,
  GitBranch,
  GitMerge,
  Layers,
  Loader2,
  MessageSquare,
  Pencil,
  RefreshCw,
  ShieldCheck,
  Terminal,
  X,
  XCircle,
} from "lucide-react";
import kantokuSquircle from "../assets/kantoku-squircle.png";
import {
  errorText,
  planDetails,
  type ActiveAgent,
  type KantokuApi,
  type PartState,
  type PartStatus,
  type Plan,
  type PlanStep,
  type Project,
} from "../api";
import AgentBadge from "../components/AgentBadge";
import Markdown from "../components/Markdown";
import { formatPartSummary, humanPartScope, splitPartInstructions } from "../components/partFormat";
import { PLAN_STATUS_LABEL } from "../components/PlanCard";
import { formatDuration } from "../components/VerificationLogModal";

interface Props {
  api: KantokuApi;
  project: Project;
  activeAgents?: ActiveAgent[];
  onOpenChat?: () => void;
}

type ViewLayout = "waves" | "status";
type StatusFilter = "all" | "active" | "review_pending" | "merged" | "pending" | "failed";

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
export default function PartsBoardView({ api, project, activeAgents = [], onOpenChat }: Props) {
  const [plans, setPlans] = useState<Plan[]>([]);
  const [selectedPlanId, setSelectedPlanId] = useState<string | null>(null);
  const [layout, setLayout] = useState<ViewLayout>("waves");
  const [filter, setFilter] = useState<StatusFilter>("all");
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [busyKey, setBusyKey] = useState<string | null>(null);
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

  const maxWorkers = details.max_parallel_workers ?? 3;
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
            <button
              type="button"
              className={layout === "waves" ? "seg-btn active" : "seg-btn"}
              onClick={() => setLayout("waves")}
            >
              ウェーブ別（依存順）
            </button>
            <button
              type="button"
              className={layout === "status" ? "seg-btn active" : "seg-btn"}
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
                <span className="meta-pill">
                  <GitBranch size={12} aria-hidden="true" />
                  並列枠 {Math.min(runningSlotCount, maxWorkers)} / {maxWorkers}
                </span>
                <span className={`meta-pill ${details.require_part_approval ? "checkpoint-on" : ""}`}>
                  <Eye size={12} aria-hidden="true" />
                  パーツ確認: {details.require_part_approval ? "ON" : "OFF（自動統合）"}
                </span>
                <span className={`status-pill pill-${plan.status}`}>{PLAN_STATUS_LABEL[plan.status] ?? plan.status}</span>
              </div>
            </div>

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

          {layout === "waves" ? (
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
