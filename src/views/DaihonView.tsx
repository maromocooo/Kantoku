import { useCallback, useEffect, useState, type ReactNode } from "react";
import { AlertTriangle, Check, ChevronDown, ChevronRight, Eye, FileDiff, Loader2, RefreshCw, Target, Timer, X } from "lucide-react";
import {
  changesDaihonScenarios,
  errorText,
  type ActiveAgent,
  type CheckItem,
  type DaihonSnapshot,
  type KantokuApi,
  type Plan,
  type Project,
  type ScenarioState,
  type WatchOutcome,
  type WorkerRun,
} from "../api";
import AgentBadge from "../components/AgentBadge";
import { formatDate } from "../components/CitationCards";
import { PLAN_STATUS_LABEL } from "../components/PlanCard";

interface Props {
  api: KantokuApi;
  project: Project;
  activeAgents?: ActiveAgent[];
}

/** Avoid rendering `Step 1: Step 1: ...` when `stopped_step_title` already carries a `Step N:` prefix. */
function formatNextStep(step: number | null, title: string | null): string {
  const clean = title ? title.replace(/^Step\s+\d+\s*[:：]\s*/i, "").trim() : "";
  return clean ? `Step ${step ?? "?"}: ${clean}` : `Step ${step ?? "?"}`;
}

const STATUS_LABEL: Record<string, string> = {
  passed: "PASS",
  failed: "FAIL",
  pending: "未検証",
  ready_for_manual: "手動確認待ち",
  in_progress: "作業中",
  undetailed: "詳細なし",
};

/** Who recorded a check result (`by` of daihon-core's record). */
const BY_LABEL: Record<string, string> = {
  script: "スクリプトの再実行",
  judge: "判定モデル",
  model: "強いモデル",
  yakusha: "Yakusha の通し稽古",
  human: "人",
  legacy: "v1 からの引き継ぎ",
};

/** One line: who recorded the result and on what grounds. */
function evidenceLine(c: CheckItem): string | null {
  const ev = c.evidence;
  if (!ev) return null;
  const parts = [`${BY_LABEL[ev.by] ?? ev.by}${ev.actor ? `（${ev.actor}）` : ""}`];
  if (ev.at) parts.push(formatDate(ev.at));
  if (ev.script) parts.push(ev.script);
  if (ev.exit_code !== null && ev.exit_code !== undefined) parts.push(`exit ${ev.exit_code}`);
  if (ev.probability) parts.push(`確率 ${ev.probability}`);
  if (ev.env) parts.push(ev.device ? `${ev.env}・${ev.device}` : ev.env);
  const head = parts.join(" · ");
  const why = ev.summary && ev.summary !== c.reason ? ` — ${ev.summary}` : "";
  return `${head}${why}${c.stale ? "（定義が変わったため古い記録）" : ""}`;
}

function checkMark(c: CheckItem): string {
  switch (c.state) {
    case "passed":
      return "[x]";
    case "failed":
      return "[!]";
    default:
      return "[ ]";
  }
}

function scenarioPill(s: ScenarioState): { text: string; cls: string } {
  if (s.drift?.is_drifting) return { text: "DRIFT", cls: "drift" };
  if (s.status === "passed") return { text: "PASS", cls: "pass" };
  if (s.status === "failed") return { text: "FAIL", cls: "fail" };
  if ((s.blocked_by?.length ?? 0) > 0) return { text: "依存待ち", cls: "wait" };
  if (s.blocked_by_parent) return { text: "親待", cls: "wait" };
  return { text: STATUS_LABEL[s.status] ?? s.status, cls: "pending" };
}

const VERDICT_LABEL: Record<string, string> = {
  passed: "合格",
  failed: "不合格",
  not_connected: "未接続",
  error: "エラー",
};

const CHECK_RESULT_LABEL: Record<string, string> = {
  passed: "通った",
  failed: "落ちた",
  skipped: "この環境では実行できない",
  needs_model: "モデル待ち",
  stale_script: "スクリプトの作り直しが要る",
  kept: "据え置き",
  error: "エラー",
};

function statusText(status: string | null): string {
  if (!status) return "?";
  return STATUS_LABEL[status] ?? status;
}

function duration(ms: number | null | undefined): string {
  if (ms === null || ms === undefined) return "-";
  if (ms < 1000) return `${ms}ms`;
  const s = Math.round(ms / 1000);
  return s < 60 ? `${s}秒` : `${Math.floor(s / 60)}分${s % 60}秒`;
}

/** Daihon scenarios / togaki tree, drift warnings, manual watch, worker history. */
export default function DaihonView({ api, project, activeAgents = [] }: Props) {
  const [snapshot, setSnapshot] = useState<DaihonSnapshot | null>(null);
  const [runs, setRuns] = useState<WorkerRun[]>([]);
  const [plans, setPlans] = useState<Plan[]>([]);
  const [loading, setLoading] = useState(true);
  const [watching, setWatching] = useState(false);
  const [markingKey, setMarkingKey] = useState<string | null>(null);
  const [watch, setWatch] = useState<WatchOutcome | null>(null);
  const [error, setError] = useState<string | null>(null);
  const root = project.root_path;

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const [snap, wr, pl] = await Promise.all([
        root ? api.getDaihonSnapshot(root) : Promise.resolve(null),
        api.getWorkerRuns(project.id, null),
        api.listPlans(project.id),
      ]);
      setSnapshot(snap);
      setRuns(wr);
      setPlans(pl);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setLoading(false);
    }
  }, [api, project.id, root]);

  useEffect(() => {
    void load();
  }, [load]);

  // Newly auto-registered scenarios / togaki show up right away.
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let disposed = false;
    api
      .onOrchestratorEvent((event) => {
        if (changesDaihonScenarios(event)) void load();
      })
      .then((u) => {
        if (disposed) u();
        else unlisten = u;
      })
      .catch(() => {
        /* events unavailable (not inside Tauri) */
      });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [api, load]);

  async function runWatch() {
    if (!root) return;
    setWatching(true);
    setError(null);
    try {
      setWatch(await api.runDaihonWatch(root, null));
      await load();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setWatching(false);
    }
  }

  async function markManualCheck(scenarioId: string, checkId: string, passed: boolean, reason?: string) {
    const key = `${scenarioId}:${checkId}`;
    setMarkingKey(key);
    setError(null);
    try {
      const fresh = await api.markDaihonCheck(project.id, scenarioId, checkId, passed, reason?.trim() || null);
      setSnapshot(fresh);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setMarkingKey(null);
    }
  }

  const parents = snapshot?.scenarios.filter((s) => s.kind !== "togaki") ?? [];
  const togakiOf = (id: string) => snapshot?.scenarios.filter((s) => s.kind === "togaki" && s.parent === id) ?? [];
  const orphans = snapshot?.scenarios.filter((s) => s.kind === "togaki" && !parents.some((p) => p.id === s.parent)) ?? [];
  const next = snapshot?.next_task;
  const staleCount = snapshot?.stale_scenarios?.length ?? 0;
  const autoWatching = activeAgents.some((a) => a.role === "daihon" && (!a.project_id || a.project_id === project.id));
  const personaNames: Record<string, string> = Object.fromEntries((snapshot?.personas ?? []).map((p) => [p.id, p.name]));
  const declined = snapshot?.declined ?? [];

  return (
    <section className="daihon-view" aria-label="Daihon と作業状況">
      <div className="daihon-toolbar">
        <div className="daihon-meta">
          {root ? <code>{root}</code> : <span className="muted">このプロジェクトにはリポジトリのパスが設定されていません</span>}
          {snapshot && (
            <span className="muted">
              {snapshot.script_version ? `台本 ${snapshot.script_version}` : "台本なし"} · 台本のファイルから読み取り（daihon-core） ·{" "}
              {formatDate(snapshot.captured_at)}
            </span>
          )}
        </div>
        <button type="button" className="btn ghost" onClick={() => void load()} disabled={loading}>
          <RefreshCw size={14} className={loading ? "spin" : undefined} aria-hidden="true" /> 再読み込み
        </button>
        <button type="button" className="btn primary" onClick={runWatch} disabled={!root || watching}>
          {watching ? <Loader2 size={14} className="spin" aria-hidden="true" /> : <Eye size={14} aria-hidden="true" />}
          今すぐ見張りを走らせる
        </button>
      </div>

      {error && (
        <p className="banner error" role="alert">
          {error}
        </p>
      )}

      {snapshot?.drift_warnings.map((w) => (
        <div key={w.scenario_id} className="banner drift" role="alert" data-testid="drift-banner">
          <AlertTriangle size={16} aria-hidden="true" />
          <div>
            <strong>
              [DRIFT] [{w.priority}] {w.title}
            </strong>
            <p>
              Step {w.stopped_step ?? "?"}（{w.stopped_check ?? "?"}）で {w.consecutive_same_stop} 回連続停止・進捗なしのコード変更{" "}
              {w.code_changes_without_progress} 回{w.reason ? ` — ${w.reason}` : ""}
            </p>
          </div>
        </div>
      ))}

      {staleCount > 0 && (
        <div className="banner info" role="status" data-testid="daihon-stale-banner">
          {autoWatching && <Loader2 size={15} className="spin" aria-hidden="true" />}
          <span>
            {autoWatching
              ? `シナリオの更新を検知したため、裏で見張りを自動で走らせています…（終わると自動で反映されます）`
              : `未検証または更新済みのシナリオが ${staleCount} 件あります。見張りを実行すると最新のチェック結果が反映されます。`}
          </span>
        </div>
      )}

      {next?.scenario_id && (
        <div className="next-task card" data-testid="next-task">
          <Target size={16} aria-hidden="true" />
          <div>
            <p className="eyebrow">最優先の停止箇所</p>
            <strong>
              [{next.priority ?? "-"}] {next.scenario_title ?? next.scenario_id}
            </strong>
            <p>
              {formatNextStep(next.stopped_step, next.stopped_step_title)}
              {next.failed_check_id ? ` — ${next.failed_check_id}` : ""}
              {next.failed_check_text ? ` ${next.failed_check_text}` : ""}
            </p>
          </div>
        </div>
      )}

      {watch && (
        <details className="watch-output card" open data-testid="watch-outcome">
          <summary>
            見張りの結果: {watch.verdict ? VERDICT_LABEL[watch.verdict] ?? watch.verdict : "飛ばした"}
          </summary>
          <p>{watch.summary}</p>
          {watch.changes.length > 0 && (
            <ul className="watch-changes">
              {watch.changes.map((c) => (
                <li key={c.scenario_id}>
                  {c.title}（<code>{c.scenario_id}</code>）: {statusText(c.from)} → {statusText(c.to)}
                </li>
              ))}
            </ul>
          )}
          {(watch.report?.verify?.checks.length ?? 0) > 0 && (
            <ul className="watch-checks">
              {watch.report!.verify!.checks.map((c) => (
                <li key={`${c.scenario}/${c.check}`}>
                  <code>
                    {c.scenario}/{c.check}
                  </code>{" "}
                  {CHECK_RESULT_LABEL[c.result] ?? c.result}
                  {c.summary ? ` — ${c.summary}` : ""}
                </li>
              ))}
            </ul>
          )}
        </details>
      )}

      <div className="daihon-grid">
        <section className="scenario-tree" aria-label="シナリオとト書き">
          <h3 className="section-title">シナリオ＆ト書き</h3>
          {loading && !snapshot && <p className="muted">読み込み中…</p>}
          {snapshot && snapshot.scenarios.length === 0 && <p className="muted">シナリオはまだ登録されていません。</p>}
          {snapshot?.cli_error && <p className="muted small">CLI を使わずファイルから読み取りました: {snapshot.cli_error}</p>}
          <ul className="tree">
            {parents.map((s) => (
              <ScenarioNode key={s.id} s={s} personaNames={personaNames} markingKey={markingKey} onMarkCheck={markManualCheck}>
                {togakiOf(s.id).map((t) => (
                  <ScenarioNode key={t.id} s={t} personaNames={personaNames} markingKey={markingKey} onMarkCheck={markManualCheck} />
                ))}
              </ScenarioNode>
            ))}
            {orphans.map((t) => (
              <ScenarioNode key={t.id} s={t} personaNames={personaNames} markingKey={markingKey} onMarkCheck={markManualCheck} />
            ))}
          </ul>
          {declined.length > 0 && (
            <section className="declined" aria-label="見送り" data-testid="declined-list">
              <h3 className="section-title">見送り</h3>
              <ul className="declined-list">
                {declined.map((d) => (
                  <li key={d.id} data-testid="declined-scenario">
                    <code>{d.id}</code>
                    {d.priority && <span className="priority-pill">{d.priority}</span>} {d.summary}
                    {d.reason && <span className="muted small declined-reason">理由: {d.reason}</span>}
                  </li>
                ))}
              </ul>
            </section>
          )}
        </section>

        <section className="worker-runs" aria-label="作業エージェントの実行履歴">
          <h3 className="section-title">直近の作業エージェント実行</h3>
          {runs.length === 0 && <p className="muted">まだ作業エージェントは実行されていません。</p>}
          <ul className="run-list">
            {[...runs].reverse().slice(0, 30).map((r) => (
              <li key={r.id} className={`run-row status-${r.status}`} data-testid="worker-run">
                <div className="run-row-head">
                  <AgentBadge agent={r.agent} />
                  <span className="truncate run-prompt" title={r.prompt}>
                    {r.output_summary || r.prompt.split("\n")[0]}
                  </span>
                </div>
                <div className="run-row-meta">
                  <span className={r.exit_code === 0 ? "exit ok" : "exit ng"}>exit {r.exit_code ?? "-"}</span>
                  <span>
                    <Timer size={11} aria-hidden="true" /> {duration(r.duration_ms)}
                  </span>
                  <span>
                    <FileDiff size={11} aria-hidden="true" /> {r.changed_files?.length ?? 0} ファイル
                  </span>
                  {(r.attempt ?? 1) > 1 && <span>試行 {r.attempt}</span>}
                  <span className="muted">{formatDate(r.started_at)}</span>
                </div>
                {r.changed_files && r.changed_files.length > 0 && (
                  <ul className="changed-files">
                    {r.changed_files.slice(0, 6).map((f) => (
                      <li key={f.path}>
                        <span className={`change change-${f.change}`}>{f.change}</span> <code>{f.path}</code>
                      </li>
                    ))}
                    {r.changed_files.length > 6 && <li className="muted">ほか {r.changed_files.length - 6} 件</li>}
                  </ul>
                )}
              </li>
            ))}
          </ul>

          {plans.length > 0 && (
            <>
              <h3 className="section-title">プラン履歴</h3>
              <ul className="plan-history">
                {[...plans].reverse().slice(0, 10).map((p) => (
                  <li key={p.id}>
                    <span className={`status-pill pill-${p.status}`}>{PLAN_STATUS_LABEL[p.status] ?? p.status}</span>
                    <span className="truncate">{p.goal}</span>
                    <span className="muted">
                      {p.steps.filter((s) => s.status === "completed").length}/{p.steps.length}
                    </span>
                  </li>
                ))}
              </ul>
            </>
          )}
        </section>
      </div>
    </section>
  );
}

function ScenarioNode({
  s,
  personaNames = {},
  markingKey,
  onMarkCheck,
  children,
}: {
  s: ScenarioState;
  personaNames?: Record<string, string>;
  markingKey: string | null;
  onMarkCheck: (scenarioId: string, checkId: string, passed: boolean, reason?: string) => Promise<void>;
  children?: ReactNode;
}) {
  const [open, setOpen] = useState(s.status !== "passed");
  const [ngTarget, setNgTarget] = useState<string | null>(null);
  const [ngReason, setNgReason] = useState("");
  const pill = scenarioPill(s);
  return (
    <li className={`tree-node ${s.kind}`} data-testid="scenario-node" data-scenario-id={s.id}>
      <button type="button" className="tree-head" aria-expanded={open} onClick={() => setOpen((v) => !v)}>
        {open ? <ChevronDown size={14} aria-hidden="true" /> : <ChevronRight size={14} aria-hidden="true" />}
        <span className="priority-pill">{s.priority}</span>
        {s.kind === "togaki" && <span className="chip">ト書き</span>}
        <span className="tree-title">{s.title}</span>
        {(s.personas ?? []).map((p) => (
          <span key={p} className="chip persona-chip" title={personaNames[p] ?? p}>
            @{p}
          </span>
        ))}
        <span className={`status-pill pill-${pill.cls}`}>{pill.text}</span>
        <span className="muted small" data-testid="scenario-progress">
          {(s.total_checks ?? 0) > 0 ? `チェック ${s.passed_checks ?? 0}/${s.total_checks}` : `${s.passed_steps}/${s.total_steps}`}
        </span>
      </button>
      {open && (
        <div className="tree-body">
          {(s.blocked_by?.length ?? 0) > 0 ? (
            <p className="muted small" data-testid="blocked-by">
              依存待ち: {s.blocked_by!.join("、")}
            </p>
          ) : (
            s.blocked_by_parent && <p className="muted small">親シナリオ `{s.blocked_by_parent}` の通過待ち</p>
          )}
          {s.status === "undetailed" && <p className="muted small">詳細（要件と手順）はまだ書かれていません（sakka で書きます）。</p>}
          <ol className="steps">
            {s.steps.map((st) => (
              <li key={st.number} className={`step status-${st.status}`}>
                <div className="step-title">
                  Step {st.number}: {st.title}
                  {s.stopped_step === st.number && <span className="stop-flag">停止中</span>}
                </div>
                <ul className="checks">
                  {st.checks.map((c) => {
                    const isManual = c.mode === "manual";
                    const busy = markingKey === `${s.id}:${c.id}`;
                    const showNgInput = ngTarget === c.id;
                    return (
                      <li key={c.id} className={`check state-${c.state}`} data-check-state={c.state}>
                        <code className="check-mark">{checkMark(c)}</code>
                        <span className="check-mode">[{c.mode}]</span>
                        <span className="check-content">
                          <strong>{c.id}</strong>: {c.description}
                          {c.reason && <span className="check-reason">理由: {c.reason}</span>}
                          {evidenceLine(c) && (
                            <span className="check-evidence muted small" data-testid={`evidence-${c.id}`}>
                              根拠: {evidenceLine(c)}
                            </span>
                          )}
                          {isManual && c.state !== "passed" && (
                            <span className="daihon-manual-actions">
                              <button
                                type="button"
                                className="btn primary xs"
                                disabled={busy}
                                onClick={() => void onMarkCheck(s.id, c.id, true)}
                                data-testid={`daihon-manual-pass-${c.id}`}
                              >
                                {busy ? <Loader2 size={11} className="spin" /> : <Check size={11} />} 確認OK
                              </button>
                              <button
                                type="button"
                                className="btn ghost xs danger"
                                disabled={busy}
                                onClick={() => {
                                  setNgTarget(showNgInput ? null : c.id);
                                  setNgReason("");
                                }}
                                data-testid={`daihon-manual-fail-${c.id}`}
                              >
                                <X size={11} /> NG
                              </button>
                            </span>
                          )}
                          {showNgInput && (
                            <span className="daihon-manual-ng-inline">
                              <input
                                type="text"
                                value={ngReason}
                                onChange={(e) => setNgReason(e.target.value)}
                                placeholder="NG の理由（任意）"
                                aria-label={`${c.id} の NG 理由`}
                              />
                              <button
                                type="button"
                                className="btn ghost xs danger"
                                disabled={busy}
                                onClick={() => {
                                  void onMarkCheck(s.id, c.id, false, ngReason);
                                  setNgTarget(null);
                                  setNgReason("");
                                }}
                              >
                                記録
                              </button>
                            </span>
                          )}
                        </span>
                      </li>
                    );
                  })}
                </ul>
              </li>
            ))}
          </ol>
        </div>
      )}
      {children && <ul className="tree togaki-list">{children}</ul>}
    </li>
  );
}
