import { CheckCircle2, Circle, Loader2, Play, XCircle, Terminal, ShieldCheck, Workflow } from "lucide-react";
import { planDetails, type Plan } from "../api";
import AgentBadge from "./AgentBadge";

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

function StepIcon({ status }: { status: string }) {
  switch (status) {
    case "completed":
      return <CheckCircle2 size={15} className="step-icon done" aria-hidden="true" />;
    case "running":
    case "in_progress":
      return <Loader2 size={15} className="step-icon running spin" aria-hidden="true" />;
    case "failed":
      return <XCircle size={15} className="step-icon failed" aria-hidden="true" />;
    default:
      return <Circle size={15} className="step-icon" aria-hidden="true" />;
  }
}

interface Props {
  plan: Plan;
  onApprove?: () => void;
  approving?: boolean;
  /** Approval will register the plan in Daihon (setting on + project root set). */
  daihonAutoSync?: boolean;
}

/**
 * Plan approval card: approach, steps with the routed worker and the reason,
 * and the verification commands that will run after completion.
 */
export default function PlanCard({ plan, onApprove, approving = false, daihonAutoSync = false }: Props) {
  const details = planDetails(plan);
  const linked = details.daihon_scenario_id ?? null;
  const commands = [...(details.verification_commands ?? []), ...(details.usage_commands ?? [])];
  const waiting = plan.status === "planning";
  return (
    <section className={`plan-card status-${plan.status}`} aria-label="プラン承認カード" data-plan-status={plan.status}>
      <header className="plan-card-head">
        <div>
          <p className="eyebrow">実装プラン</p>
          <h3>{plan.goal}</h3>
        </div>
        <span className={`status-pill pill-${plan.status}`}>{PLAN_STATUS_LABEL[plan.status] ?? plan.status}</span>
      </header>
      {linked && (
        <p className="daihon-linked" data-testid="daihon-linked">
          <Workflow size={12} aria-hidden="true" />
          Daihon 連携済み: <code>{linked}</code>
        </p>
      )}
      {plan.summary && <p className="plan-summary">{plan.summary}</p>}
      {plan.approach && (
        <div className="plan-approach">
          <span className="label">方針</span>
          <p>{plan.approach}</p>
        </div>
      )}
      <ol className="plan-steps" aria-label="ステップ一覧">
        {plan.steps.map((s) => (
          <li key={s.id} className={`plan-step step-${s.status}`} data-step-status={s.status}>
            <StepIcon status={s.status} />
            <div className="plan-step-body">
              <div className="plan-step-title">
                <span className="step-no">{s.position}</span>
                <span>{s.title}</span>
                <AgentBadge agent={s.assigned_agent} />
              </div>
              {s.routing_reason && <p className="routing-reason">選定理由: {s.routing_reason}</p>}
              {s.result_summary && s.status === "completed" && <p className="step-result">{s.result_summary}</p>}
            </div>
          </li>
        ))}
      </ol>
      {commands.length > 0 && (
        <div className="plan-commands">
          <span className="label">
            <ShieldCheck size={13} aria-hidden="true" /> 完成後に自動実行する検証コマンド
          </span>
          <ul>
            {commands.map((c) => (
              <li key={c}>
                <Terminal size={12} aria-hidden="true" />
                <code>{c}</code>
              </li>
            ))}
          </ul>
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
    </section>
  );
}
