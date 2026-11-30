import { useId, useState, type ReactNode } from "react";
import {
  AlertTriangle,
  Check,
  Eye,
  GitBranch,
  Info,
  Layers,
  ListChecks,
  Loader2,
  Lock,
  Play,
  Plus,
  RotateCcw,
  Server,
  ShieldCheck,
  Trash2,
  Workflow,
  X,
} from "lucide-react";
import {
  planDetails,
  type CapabilityItem,
  type ExecutionStrategy,
  type PartState,
  type Plan,
  type PlanStep,
} from "../api";
import AgentBadge from "./AgentBadge";
import CopyButton from "./CopyButton";
import Markdown, { inline } from "./Markdown";
import { humanPartScope } from "./partFormat";
import { describeCommand, formatApproachMarkdown, type CommandKind } from "./planFormat";

export const PLAN_STATUS_LABEL: Record<string, string> = {
  planning: "承認待ち",
  approved: "承認済み",
  executing: "自律実行中",
  verifying: "検証中",
  completed: "完了",
  needs_attention: "要確認",
  failed: "停止",
  superseded: "差し替え済み",
};

const STEP_STATE_LABEL: Record<string, string> = {
  pending: "待機中",
  running: "実行中",
  in_progress: "実行中",
  completed: "完了",
  failed: "失敗",
  skipped: "スキップ",
};

const AGENT_ORDER = ["claude", "codex", "agy"];

/**
 * Pipeline marker of one step: a filled number badge while waiting, a
 * spinner while running, ✓ when done and ✕ on failure. Deliberately not a
 * hollow circle, so the list never reads as a radio-button choice.
 */
function StepMarker({ step }: { step: PlanStep }) {
  const state = STEP_STATE_LABEL[step.status] ?? step.status;
  const label = `ステップ ${step.position}（${state}）`;
  let body: ReactNode = <span className="step-marker-no">{step.position}</span>;
  let cls = "pending";
  switch (step.status) {
    case "running":
    case "in_progress":
      body = <Loader2 size={13} className="spin" aria-hidden="true" />;
      cls = "running";
      break;
    case "completed":
      body = <Check size={13} strokeWidth={3} aria-hidden="true" />;
      cls = "done";
      break;
    case "failed":
      body = <X size={13} strokeWidth={3} aria-hidden="true" />;
      cls = "failed";
      break;
    default:
      break;
  }
  return (
    <span className={`step-marker ${cls}`} role="img" aria-label={label} data-testid="step-marker">
      {body}
    </span>
  );
}

function agentCounts(steps: PlanStep[]): [string, number][] {
  const counts = new Map<string, number>();
  for (const s of steps) {
    const a = s.assigned_agent ?? "未割当";
    counts.set(a, (counts.get(a) ?? 0) + 1);
  }
  const rank = (a: string) => (AGENT_ORDER.includes(a) ? AGENT_ORDER.indexOf(a) : AGENT_ORDER.length);
  return [...counts.entries()].sort((x, y) => rank(x[0]) - rank(y[0]));
}

interface PlannedCommand {
  command: string;
  kind: CommandKind;
}

/**
 * Verification / usage commands as an ordered, top-to-bottom list. Hovering
 * or focusing a row shows what the command is meant to check.
 */
function CommandList({ commands, purposes }: { commands: PlannedCommand[]; purposes?: Record<string, string> }) {
  const [active, setActive] = useState<number | null>(null);
  const baseId = useId();
  return (
    <ol className="command-list" aria-label="検証コマンド（実行順）">
      {commands.map((c, i) => {
        const purpose = describeCommand(c.command, purposes, c.kind);
        const tipId = `${baseId}-tip-${i}`;
        const open = active === i;
        return (
          <li
            key={`${c.kind}-${i}-${c.command}`}
            className={`command-row${open ? " tip-open" : ""}`}
            title={purpose}
            tabIndex={0}
            aria-describedby={tipId}
            data-testid="command-row"
            onMouseEnter={() => setActive(i)}
            onMouseLeave={() => setActive((v) => (v === i ? null : v))}
            onFocus={() => setActive(i)}
            onBlur={(e) => {
              if (!e.currentTarget.contains(e.relatedTarget as Node | null)) setActive((v) => (v === i ? null : v));
            }}
          >
            <span className="command-no" aria-hidden="true">
              {i + 1}
            </span>
            <span className={`command-kind kind-${c.kind}`}>{c.kind === "verify" ? "自動検証" : "完成後検証"}</span>
            <code className="command-text">{c.command}</code>
            <span className="command-info" aria-hidden="true">
              <Info size={13} />
            </span>
            <CopyButton text={c.command} label={`コマンド ${i + 1} をコピー`} />
            <span id={tipId} role="tooltip" className={`command-tip${open ? " open" : ""}`} hidden={!open}>
              <span className="command-tip-head">このコマンドがすること</span>
              {purpose}
            </span>
          </li>
        );
      })}
    </ol>
  );
}

interface Props {
  plan: Plan;
  onApprove?: () => void;
  approving?: boolean;
  /** Interrupted / stopped plan can resume from its next incomplete step. */
  canResume?: boolean;
  onResume?: () => void;
  resuming?: boolean;
  /** Where the plan is actively running (`in_app`, `daemon`, or `idle`). */
  runnerMode?: string;
  /** Approval will register the plan in Daihon (setting on + project root set). */
  daihonAutoSync?: boolean;
  /** Update execution strategy / max parallel workers / human checkpoint before approval. */
  onUpdateOptions?: (
    executionStrategy: ExecutionStrategy,
    maxParallelWorkers: number,
    requirePartApproval: boolean,
  ) => void;
  /** Update proposed capability checklist items before approval (Daihon items are read-only). */
  onUpdateCapabilities?: (capabilities: CapabilityItem[]) => void;
  updatingOptions?: boolean;
  /** Jump to the full Parts Board view. */
  onOpenPartsBoard?: () => void;
}

const PART_MINI_LABEL: Record<string, string> = {
  pending: "待機",
  running: "開発中",
  verifying: "単体検証",
  review_pending: "確認待ち",
  needs_input: "回答待ち",
  approved: "承認済み",
  revising: "修正中",
  merging: "統合中",
  merged: "統合済み",
  failed: "失敗",
};

function groupPartsByWave(parts: PartState[]): [number, PartState[]][] {
  const map = new Map<number, PartState[]>();
  for (const p of parts) {
    const arr = map.get(p.wave) ?? [];
    arr.push(p);
    map.set(p.wave, arr);
  }
  return [...map.entries()].sort((a, b) => a[0] - b[0]);
}

/**
 * Plan approval card: approach, the ordered step pipeline (or wave-grouped
 * parallel parts view) with the agent in charge of each step, and the commands
 * that run after completion.
 */
export default function PlanCard({
  plan,
  onApprove,
  approving = false,
  canResume = false,
  onResume,
  resuming = false,
  runnerMode,
  daihonAutoSync = false,
  onUpdateOptions,
  onUpdateCapabilities,
  updatingOptions = false,
  onOpenPartsBoard,
}: Props) {
  const [newCapTitle, setNewCapTitle] = useState("");
  const [newCapMode, setNewCapMode] = useState<"auto" | "manual">("auto");
  const details = planDetails(plan);
  const linked = details.daihon_scenario_id ?? null;
  const capabilities = details.capabilities ?? [];
  const commands: PlannedCommand[] = [
    ...(details.verification_commands ?? []).map((command) => ({ command, kind: "verify" as const })),
    ...(details.usage_commands ?? []).map((command) => ({ command, kind: "usage" as const })),
  ];
  const waiting = plan.status === "planning";
  const counts = agentCounts(plan.steps);
  const completedCount = plan.steps.filter((s) => s.status === "completed").length;
  const strategy: ExecutionStrategy = details.execution_strategy ?? "sequential";
  const parts = details.parts ?? [];
  const isParallel = strategy === "parallel_parts" && parts.length > 0;
  const maxParallel = details.max_parallel_workers ?? 3;
  const requireApproval = details.require_part_approval ?? false;
  const waves = isParallel ? groupPartsByWave(parts) : [];
  const reviewPendingCount = parts.filter((p) => p.status === "review_pending").length;

  const assignedCapIds = new Set(parts.flatMap((pt) => pt.capability_ids ?? []));
  const unassignedCaps =
    parts.length > 0 ? capabilities.filter((c) => !assignedCapIds.has(c.daihon_check_id)) : [];
  const hasDaihonAuthoritative = capabilities.some((c) => c.origin === "daihon");
  const canEditProposed = waiting && Boolean(onUpdateCapabilities) && !hasDaihonAuthoritative;

  function nextProposedCheckId(list: CapabilityItem[]): string {
    const existing = new Set(list.map((c) => c.daihon_check_id));
    let idx = list.length + 1;
    while (existing.has(`s1-c${idx}`)) idx += 1;
    return `s1-c${idx}`;
  }

  function handleAddProposed() {
    const title = newCapTitle.trim();
    if (!title || !onUpdateCapabilities) return;
    const next: CapabilityItem[] = [
      ...capabilities,
      {
        daihon_check_id: nextProposedCheckId(capabilities),
        daihon_scenario_id: null,
        title,
        mode: newCapMode,
        origin: "proposed",
        status: "unstarted",
      },
    ];
    setNewCapTitle("");
    onUpdateCapabilities(next);
  }

  function handleUpdateProposed(checkId: string, patch: Partial<CapabilityItem>) {
    if (!onUpdateCapabilities) return;
    const next = capabilities.map((c) => (c.daihon_check_id === checkId ? { ...c, ...patch } : c));
    onUpdateCapabilities(next);
  }

  function handleRemoveProposed(checkId: string) {
    if (!onUpdateCapabilities) return;
    onUpdateCapabilities(capabilities.filter((c) => c.daihon_check_id !== checkId));
  }
  return (
    <section className={`plan-card status-${plan.status}`} aria-label="プラン承認カード" data-plan-status={plan.status}>
      <header className="plan-card-head">
        <div>
          <p className="eyebrow">{isParallel ? "実装プラン（パーツ並列モード）" : "実装プラン"}</p>
          <h3>{inline(plan.goal)}</h3>
        </div>
        <div className="plan-head-pills">
          {runnerMode === "daemon" && (
            <span className="status-pill pill-daemon" data-testid="daemon-running-pill">
              <Server size={11} aria-hidden="true" /> バックグラウンド実行中
            </span>
          )}
          <span className={`status-pill pill-${plan.status}`}>{PLAN_STATUS_LABEL[plan.status] ?? plan.status}</span>
        </div>
      </header>
      {linked && (
        <p className="daihon-linked" data-testid="daihon-linked">
          <Workflow size={12} aria-hidden="true" />
          Daihon 連携済み: <code>{linked}</code>
        </p>
      )}
      {plan.summary && <p className="plan-summary">{inline(plan.summary)}</p>}
      {plan.approach && (
        <div className="plan-approach" data-testid="plan-approach">
          <span className="label">方針</span>
          <Markdown text={formatApproachMarkdown(plan.approach)} className="approach-md" />
        </div>
      )}
      {details.assumptions && details.assumptions.length > 0 && (
        <div className="plan-assumptions" data-testid="plan-assumptions">
          <span className="label">今回の前提・仮定（違っていたら承認前にチャットで教えてください）</span>
          <ul>
            {details.assumptions.map((a, i) => (
              <li key={i}>{inline(a)}</li>
            ))}
          </ul>
        </div>
      )}

      {capabilities.length > 0 && (
        <div className="plan-capabilities" data-testid="plan-capabilities">
          <div className="plan-capabilities-head">
            <span className="label">
              <ListChecks size={13} aria-hidden="true" />
              「できること」チェックリスト（全 {capabilities.length} 項目）
            </span>
            {hasDaihonAuthoritative ? (
              <span className="cap-origin-pill origin-daihon" data-testid="cap-origin-badge">
                <Lock size={11} aria-hidden="true" /> Daihon 正本（保護・上書きしません）
              </span>
            ) : (
              <span className="cap-origin-pill origin-proposed" data-testid="cap-origin-badge">
                提案候補（目通し・承認後に Daihon へ追記）
              </span>
            )}
          </div>
          {unassignedCaps.length > 0 && (
            <div className="cap-gap-banner" role="status" data-testid="plan-capability-gap">
              <AlertTriangle size={13} aria-hidden="true" />
              <span>
                抜け（どのパーツにも未割当）が {unassignedCaps.length} 件あります:{" "}
                {unassignedCaps.map((c) => `${c.daihon_check_id}「${c.title}」`).join(" / ")}
              </span>
            </div>
          )}
          <ul className="plan-cap-list">
            {capabilities.map((cap) => {
              const isUnassigned = parts.length > 0 && !assignedCapIds.has(cap.daihon_check_id);
              const linkedParts = parts.filter((pt) => (pt.capability_ids ?? []).includes(cap.daihon_check_id));
              return (
                <li
                  key={cap.daihon_check_id}
                  className={`plan-cap-row${isUnassigned ? " is-gap" : ""}`}
                  data-testid="plan-cap-row"
                  data-check-id={cap.daihon_check_id}
                >
                  <code className="cap-id-chip">{cap.daihon_check_id}</code>
                  <span className={`cap-mode-chip mode-${cap.mode}`}>
                    {cap.mode === "manual" ? "手動確認" : "自動検証"}
                  </span>
                  {canEditProposed && cap.origin === "proposed" ? (
                    <>
                      <input
                        type="text"
                        className="cap-title-input"
                        aria-label={`${cap.daihon_check_id} の内容`}
                        defaultValue={cap.title}
                        disabled={updatingOptions}
                        onBlur={(e) => {
                          const v = e.target.value.trim();
                          if (v && v !== cap.title) handleUpdateProposed(cap.daihon_check_id, { title: v });
                        }}
                      />
                      <select
                        aria-label={`${cap.daihon_check_id} の検証方式`}
                        className="cap-mode-select"
                        value={cap.mode === "manual" ? "manual" : "auto"}
                        disabled={updatingOptions}
                        onChange={(e) =>
                          handleUpdateProposed(cap.daihon_check_id, { mode: e.target.value })
                        }
                      >
                        <option value="auto">auto</option>
                        <option value="manual">manual</option>
                      </select>
                      <button
                        type="button"
                        className="icon-btn sm"
                        aria-label={`${cap.daihon_check_id} を削除`}
                        disabled={updatingOptions || capabilities.length <= 1}
                        onClick={() => handleRemoveProposed(cap.daihon_check_id)}
                      >
                        <Trash2 size={12} aria-hidden="true" />
                      </button>
                    </>
                  ) : (
                    <span className="cap-title-text">{inline(cap.title)}</span>
                  )}
                  {isUnassigned ? (
                    <span className="cap-gap-pill">抜け（未割当）</span>
                  ) : (
                    linkedParts.length > 0 && (
                      <span className="cap-linked-parts">
                        {linkedParts.map((pt) => (
                          <code key={pt.part_key} className="cap-part-ref">
                            {pt.part_key}
                          </code>
                        ))}
                      </span>
                    )
                  )}
                </li>
              );
            })}
          </ul>
          {canEditProposed && (
            <div className="plan-cap-add">
              <input
                type="text"
                value={newCapTitle}
                onChange={(e) => setNewCapTitle(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    handleAddProposed();
                  }
                }}
                placeholder="「できること」候補を追加（例: キーボード入力を受け付ける）"
                aria-label="できること項目を追加"
                disabled={updatingOptions}
              />
              <select
                aria-label="追加項目の検証方式"
                value={newCapMode}
                disabled={updatingOptions}
                onChange={(e) => setNewCapMode(e.target.value === "manual" ? "manual" : "auto")}
              >
                <option value="auto">auto</option>
                <option value="manual">manual</option>
              </select>
              <button
                type="button"
                className="btn ghost sm"
                disabled={updatingOptions || !newCapTitle.trim()}
                onClick={handleAddProposed}
              >
                <Plus size={12} aria-hidden="true" /> 追加
              </button>
            </div>
          )}
        </div>
      )}

      {waiting && onUpdateOptions && (
        <div className="plan-parallel-controls" data-testid="plan-parallel-controls">
          <div className="plan-control-group">
            <span className="plan-control-label">実行方式</span>
            <div className="segmented sm" role="group" aria-label="実行方式の切替">
              <button
                type="button"
                className={strategy === "parallel_parts" ? "seg-btn active" : "seg-btn"}
                disabled={updatingOptions}
                onClick={() => onUpdateOptions("parallel_parts", maxParallel, requireApproval)}
              >
                <Layers size={12} aria-hidden="true" />
                パーツ並列
              </button>
              <button
                type="button"
                className={strategy === "sequential" ? "seg-btn active" : "seg-btn"}
                disabled={updatingOptions}
                onClick={() => onUpdateOptions("sequential", maxParallel, requireApproval)}
              >
                順次実行
              </button>
            </div>
          </div>
          {strategy === "parallel_parts" && (
            <>
              <label className="plan-control-group">
                <span className="plan-control-label">最大並列数</span>
                <select
                  aria-label="最大並列数"
                  value={maxParallel}
                  disabled={updatingOptions}
                  onChange={(e) => onUpdateOptions("parallel_parts", Number(e.target.value) || 3, requireApproval)}
                >
                  {[1, 2, 3, 4, 5, 6, 8, 12].map((n) => (
                    <option key={n} value={n}>
                      {n} 並列
                    </option>
                  ))}
                </select>
              </label>
              <label className="plan-control-check">
                <input
                  type="checkbox"
                  checked={requireApproval}
                  disabled={updatingOptions}
                  onChange={(e) => onUpdateOptions("parallel_parts", maxParallel, e.target.checked)}
                />
                <Eye size={12} aria-hidden="true" />
                <span>パーツごとにユーザー確認を挟む</span>
              </label>
            </>
          )}
        </div>
      )}

      <div className="plan-steps-section">
        <div className="plan-steps-head">
          <div className="plan-steps-title">
            <h4>{isParallel ? `分解パーツと依存ウェーブ（全 ${parts.length} パーツ）` : "実行ステップと役割分担"}</h4>
            <span className="hint">
              {isParallel
                ? `git worktree で隔離し最大 ${maxParallel} 並列で開発＆単体検証 → 統合後にシナリオテスト${requireApproval ? "（パーツ確認 ON）" : ""}`
                : "上から順にすべて自動実行します"}
            </span>
          </div>
          <div className="plan-steps-head-right">
            {isParallel && onOpenPartsBoard && (
              <button
                type="button"
                className={`btn ghost sm${reviewPendingCount > 0 ? " review-cta" : ""}`}
                onClick={onOpenPartsBoard}
              >
                <Layers size={12} aria-hidden="true" />
                {reviewPendingCount > 0 ? `確認待ち ${reviewPendingCount} 件を見る` : "パーツボードで見る"}
              </button>
            )}
            <ul className="agent-summary" aria-label="エージェント別の担当件数">
              {counts.map(([agent, n]) => (
                <li key={agent} className={`agent-count agent-${AGENT_ORDER.includes(agent) ? agent : "none"}`}>
                  <span className="agent-dot" aria-hidden="true" />
                  {agent} {n}
                </li>
              ))}
            </ul>
          </div>
        </div>

        {isParallel ? (
          <div className="plan-parts-waves" data-testid="plan-parts-preview">
            {waves.map(([waveIdx, list]) => (
              <div key={waveIdx} className="plan-wave-group">
                <div className="plan-wave-label">
                  <span className="wave-pill sm">Wave {waveIdx + 1}</span>
                  <span className="muted small">
                    {list.length > 1 ? `${list.length} パーツを並列開発可能` : "1 パーツ"}
                  </span>
                </div>
                <div className="plan-parts-grid">
                  {list.map((part) => {
                    const step = plan.steps.find((s) => s.id === part.step_id);
                    const scope = humanPartScope(step?.instructions);
                    return (
                      <div
                        key={part.part_key}
                        className={`plan-part-tile status-${part.status}`}
                        data-testid="plan-part-tile"
                      >
                        <div className="plan-part-tile-head">
                          <code className="part-key-chip sm">{part.part_key}</code>
                          <span className={`part-mini-status st-${part.status}`}>
                            {PART_MINI_LABEL[part.status] ?? part.status}
                          </span>
                        </div>
                        <div className="plan-part-tile-title">{inline(part.title)}</div>
                        {part.capability_ids && part.capability_ids.length > 0 && (
                          <div className="plan-part-caps" aria-label="対応するできること">
                            {part.capability_ids.map((cid) => (
                              <code key={cid} className="cap-id-chip sm">
                                {cid}
                              </code>
                            ))}
                          </div>
                        )}
                        {scope && <p className="plan-part-tile-desc">{scope}</p>}
                        <div className="plan-part-tile-meta">
                          <AgentBadge agent={part.assigned_agent} />
                          {part.depends_on.length > 0 && (
                            <span className="muted small" title={`前提パーツ: ${part.depends_on.join(", ")}`}>
                              <GitBranch size={10} aria-hidden="true" /> 依存 {part.depends_on.length}
                            </span>
                          )}
                          {part.verification_commands.length > 0 && (
                            <span className="muted small" title={part.verification_commands.join(" / ")}>
                              <ShieldCheck size={10} aria-hidden="true" /> 単体検証 {part.verification_commands.length}
                            </span>
                          )}
                        </div>
                      </div>
                    );
                  })}
                </div>
              </div>
            ))}
          </div>
        ) : (
          <ol className="plan-steps pipeline" aria-label="ステップ一覧">
            {plan.steps.map((s) => (
              <li key={s.id} className={`plan-step step-${s.status}`} data-step-status={s.status}>
                <StepMarker step={s} />
                <div className="plan-step-body">
                  <div className="plan-step-title">
                    <span className="plan-step-name">{inline(s.title)}</span>
                    <AgentBadge agent={s.assigned_agent} role="担当" />
                  </div>
                  {s.routing_reason && <p className="routing-reason">選定理由: {inline(s.routing_reason)}</p>}
                  {s.result_summary && s.status === "completed" && <p className="step-result">{inline(s.result_summary)}</p>}
                </div>
              </li>
            ))}
          </ol>
        )}
      </div>
      {commands.length > 0 && (
        <div className="plan-commands">
          <div className="plan-commands-head">
            <span className="label">
              <ShieldCheck size={13} aria-hidden="true" /> 完成後に検証で使用するコマンド
            </span>
            <span className="hint">自動検証 → 完成後検証（基本動作チェック）の順に実行・カーソルで意図を表示</span>
          </div>
          <CommandList commands={commands} purposes={details.command_purposes} />
        </div>
      )}
      {waiting && onApprove && (
        <footer className="plan-card-foot">
          <div className="plan-card-hints">
            <p className="hint">承認するまで作業エージェントは起動しません。修正点はそのままチャットで伝えてください。</p>
            {daihonAutoSync && !linked && (
              <p className="hint daihon-hint" data-testid="daihon-auto-sync-hint">
                <Workflow size={12} aria-hidden="true" />
                承認すると Daihon 台本へ自動登録されます（<code>daihon register</code> 不要）
              </p>
            )}
          </div>
          <button type="button" className="btn primary" onClick={onApprove} disabled={approving}>
            {approving ? <Loader2 size={15} className="spin" aria-hidden="true" /> : <Play size={15} aria-hidden="true" />}
            承認して自律開発を開始
          </button>
        </footer>
      )}
      {!waiting && canResume && onResume && (
        <footer className="plan-card-foot plan-resume-foot" data-testid="plan-resume-bar">
          <div className="plan-card-hints">
            <p className="hint">
              自律実行が途中で止まっています（完了済み {completedCount}/{plan.steps.length} ステップ）。完了済みステップを飛ばして続きから再開できます。
            </p>
          </div>
          <button type="button" className="btn primary" onClick={onResume} disabled={resuming}>
            {resuming ? <Loader2 size={15} className="spin" aria-hidden="true" /> : <RotateCcw size={15} aria-hidden="true" />}
            途中のステップから再開
          </button>
        </footer>
      )}
    </section>
  );
}
