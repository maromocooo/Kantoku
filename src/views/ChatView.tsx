import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { ChevronDown, ChevronRight, Compass, Lightbulb, ListChecks, MessageCircleQuestion, Sparkles } from "lucide-react";
import {
  errorText,
  planDetails,
  type FinalReport,
  type KantokuApi,
  type Message,
  type Plan,
  type Project,
  type QaAnswer,
} from "../api";
import Markdown from "../components/Markdown";
import PlanCard from "../components/PlanCard";
import CitationCards from "../components/CitationCards";
import ReportCard from "../components/ReportCard";
import RunStatusBar, { type RunActivity } from "../components/RunStatusBar";
import Composer from "../components/Composer";

interface Props {
  api: KantokuApi;
  project: Project;
  projects?: Project[];
  sessionId: string | null;
  onSessionUsed?: (sessionId: string) => void;
  /** The "auto-register approved plans in Daihon" setting. */
  daihonAutoSync?: boolean;
}

const RUNNING = new Set(["approved", "executing", "verifying"]);

function relevant(plan: Plan | null, sessionId: string | null): Plan | null {
  if (!plan) return null;
  if (!plan.session_id || plan.session_id === sessionId) return plan;
  return null;
}

type Item =
  | { t: "msg"; m: Message; index: number }
  | { t: "log"; ms: Message[]; key: string };

function buildItems(messages: Message[]): Item[] {
  const items: Item[] = [];
  messages.forEach((m, index) => {
    const isLog = m.role !== "user" && (m.kind === "progress" || m.kind === "course_correction");
    const last = items[items.length - 1];
    if (isLog && last?.t === "log") last.ms.push(m);
    else if (isLog) items.push({ t: "log", ms: [m], key: m.id });
    else items.push({ t: "msg", m, index });
  });
  return items;
}

/**
 * The single, quiet conversation with the overseer: Markdown replies, the
 * plan approval card, a low-noise run status strip, cross-project citations
 * and the final deliverable report.
 */
export default function ChatView({ api, project, projects = [], sessionId, onSessionUsed, daihonAutoSync = true }: Props) {
  const autoSync = daihonAutoSync && !!project.root_path;
  const [messages, setMessages] = useState<Message[]>([]);
  const [plan, setPlan] = useState<Plan | null>(null);
  const [report, setReport] = useState<FinalReport | null>(null);
  const [qaById, setQaById] = useState<Record<string, QaAnswer>>({});
  const [activity, setActivity] = useState<RunActivity | null>(null);
  const [correction, setCorrection] = useState<string | null>(null);
  const [daihonHeadline, setDaihonHeadline] = useState<string | null>(null);
  const [input, setInput] = useState("");
  const [busy, setBusy] = useState(false);
  const [approving, setApproving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  // The session in use: the prop, or the one the backend opened on first send.
  const [currentSession, setCurrentSession] = useState<string | null>(sessionId);
  const sessionRef = useRef(sessionId);
  const planRef = useRef<Plan | null>(null);
  const scrollRef = useRef<HTMLDivElement>(null);

  sessionRef.current = currentSession;
  planRef.current = plan;

  useEffect(() => {
    setCurrentSession(sessionId);
  }, [sessionId]);

  const adoptPlan = useCallback((p: Plan | null) => {
    setPlan(p);
    const r = planDetails(p).final_report;
    setReport(r && p?.status !== "superseded" ? r : null);
  }, []);

  // Load the session's messages and the project's active plan.
  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const [msgs, active] = await Promise.all([
          sessionId ? api.getMessages(sessionId) : Promise.resolve([] as Message[]),
          api.getActivePlan(project.id),
        ]);
        if (cancelled) return;
        setMessages(msgs);
        adoptPlan(relevant(active, sessionId));
      } catch (e) {
        if (!cancelled) setError(errorText(e));
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [api, project.id, sessionId, adoptPlan]);

  // Real-time orchestration events.
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let disposed = false;
    api
      .onOrchestratorEvent((event) => {
        switch (event.type) {
          case "message_added": {
            const m = event.message;
            if (m.session_id !== sessionRef.current) return;
            setMessages((prev) => (prev.some((x) => x.id === m.id) ? prev : [...prev, m]));
            return;
          }
          case "plan_updated": {
            const p = event.plan;
            if (p.project_id !== project.id) return;
            const current = planRef.current;
            if (current?.id === p.id || relevant(p, sessionRef.current)) adoptPlan(p);
            if (!RUNNING.has(p.status)) setActivity(null);
            return;
          }
          case "step_started":
            if (planRef.current?.id !== event.plan_id) return;
            setActivity({
              planId: event.plan_id,
              position: event.position,
              title: event.title,
              worker: event.worker,
              attempt: event.attempt,
            });
            return;
          case "step_finished":
            if (planRef.current?.id === event.plan_id) setActivity(null);
            return;
          case "daihon_checked":
            if (planRef.current?.id === event.plan_id) setDaihonHeadline(event.headline);
            return;
          case "daihon_synced": {
            const current = planRef.current;
            if (current?.id !== event.plan_id) return;
            if (planDetails(current).daihon_scenario_id === event.scenario_id) return;
            const details = { ...planDetails(current), daihon_scenario_id: event.scenario_id };
            adoptPlan({ ...current, details_json: JSON.stringify(details) });
            return;
          }
          case "daihon_sync_failed":
            if (planRef.current?.id === event.plan_id) setNotice(`Daihon への自動登録に失敗しました（承認は有効です）: ${event.reason}`);
            return;
          case "course_correction_issued": {
            const c = event.correction;
            if (planRef.current?.id !== c.plan_id) return;
            const what = c.deviations[0]?.detail ?? c.instruction;
            setCorrection(`Step ${c.step_position} — ${what}`);
            return;
          }
          case "plan_completed":
            if (planRef.current?.id !== event.plan_id) return;
            setReport(event.report);
            setActivity(null);
            setCorrection(null);
            return;
          case "plan_failed":
            if (planRef.current?.id !== event.plan_id) return;
            setActivity(null);
            setNotice(`自律実行が停止しました: ${event.reason}`);
            return;
          default:
            return;
        }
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
  }, [api, project.id, adoptPlan]);

  useEffect(() => {
    const el = scrollRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [messages, plan, report]);

  async function send(text?: string) {
    const content = (text ?? input).trim();
    if (!content || busy) return;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const resp = await api.sendMessage(project.id, currentSession, content);
      sessionRef.current = resp.session_id;
      setCurrentSession(resp.session_id);
      setMessages((prev) => {
        const next = [...prev];
        for (const m of [resp.user_message, resp.reply]) if (!next.some((x) => x.id === m.id)) next.push(m);
        return next;
      });
      const qa = resp.qa;
      if (qa) setQaById((prev) => ({ ...prev, [resp.reply.id]: qa }));
      if (resp.plan) adoptPlan(resp.plan);
      if (resp.notices?.length) setNotice(resp.notices.join(" / "));
      setInput("");
      if (resp.session_id !== currentSession || messages.length === 0) onSessionUsed?.(resp.session_id);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  }

  async function approve() {
    if (!plan) return;
    setApproving(true);
    setError(null);
    try {
      const approved = await api.approvePlan(plan.id, false);
      adoptPlan(approved);
      const started = await api.runPlanAutonomous(plan.id);
      if (!started.started) setNotice(started.message);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setApproving(false);
    }
  }

  const items = buildItems(messages);
  const lastPlanIdx = findLastIndex(messages, (m) => m.kind === "plan" && m.role !== "user");
  const lastReportIdx = findLastIndex(messages, (m) => m.kind === "report");
  const planAnchored = plan !== null && lastPlanIdx >= 0;
  const running = plan !== null && RUNNING.has(plan.status);
  const other = projects.find((p) => p.id !== project.id);

  function renderMessage(m: Message, index: number): ReactNode {
    const isUser = m.role === "user";
    let body: ReactNode = <Markdown text={m.content} />;
    if (!isUser && m.kind === "plan" && index === lastPlanIdx && plan) {
      body = (
        <>
          <PlanCard plan={plan} onApprove={approve} approving={approving} daihonAutoSync={autoSync} />
          <details className="plan-raw">
            <summary>プランの全文</summary>
            <Markdown text={m.content} />
          </details>
        </>
      );
    } else if (m.kind === "report" && index === lastReportIdx && report) {
      body = <ReportCard report={report} />;
    }
    const qa = qaById[m.id];
    return (
      <li key={m.id} className={`msg ${isUser ? "from-user" : "from-overseer"} kind-${m.kind}`} data-kind={m.kind}>
        {!isUser && (
          <div className="avatar" aria-hidden="true">
            監
          </div>
        )}
        <div className="msg-content">
          {!isUser && <span className="msg-author">俯瞰エージェント</span>}
          <div className={isUser ? "bubble" : "reply"}>{body}</div>
          {qa && <CitationCards qa={qa} />}
        </div>
      </li>
    );
  }

  return (
    <section className="chat" aria-label="俯瞰エージェントとのチャット">
      <div className="chat-scroll" ref={scrollRef}>
        {messages.length === 0 && !plan ? (
          <div className="chat-empty">
            <div className="hero-mark" aria-hidden="true">
              <Sparkles size={22} />
            </div>
            <h3>何を作りましょう？</h3>
            <p>
              「こういう物が欲しい」と伝えると、俯瞰エージェントがまずプランを整理します。承認すると claude / codex / agy
              に振り分けて自律的に開発を進め、検証済みの完了報告まで届けます。
            </p>
            <div className="quick-prompts" aria-label="クイックプロンプト">
              <QuickPrompt
                icon={<Lightbulb size={14} aria-hidden="true" />}
                label="こういう物が欲しい"
                text="名前を渡すと挨拶を表示するコマンドライン CLI が欲しい"
                onPick={setInput}
              />
              <QuickPrompt
                icon={<MessageCircleQuestion size={14} aria-hidden="true" />}
                label="別プロジェクトの用語を尋ねる"
                text={`${other?.name ?? "別"}プロジェクトの用語「」ってどういう意味だっけ？`}
                onPick={setInput}
              />
              <QuickPrompt
                icon={<ListChecks size={14} aria-hidden="true" />}
                label="今の状況を聞く"
                text="今どんな状況？ Daihon の停止箇所も教えて"
                onPick={setInput}
              />
            </div>
          </div>
        ) : (
          <ol className="timeline" aria-label="会話">
            {items.map((it) =>
              it.t === "log" ? <ActivityLog key={it.key} messages={it.ms} /> : renderMessage(it.m, it.index),
            )}
            {plan && !planAnchored && (
              <li className="msg from-overseer kind-plan">
                <div className="avatar" aria-hidden="true">
                  監
                </div>
                <div className="msg-content">
                  <PlanCard plan={plan} onApprove={approve} approving={approving} daihonAutoSync={autoSync} />
                  {report && lastReportIdx < 0 && <ReportCard report={report} />}
                </div>
              </li>
            )}
            {busy && (
              <li className="msg from-overseer pending" aria-label="応答を待っています">
                <div className="avatar" aria-hidden="true">
                  監
                </div>
                <div className="typing">
                  <span />
                  <span />
                  <span />
                </div>
              </li>
            )}
          </ol>
        )}
      </div>

      <div className="chat-dock">
        {plan && running && (
          <RunStatusBar plan={plan} activity={activity} correction={correction} daihonHeadline={daihonHeadline} />
        )}
        {notice && (
          <p className="banner info" role="status">
            {notice}
          </p>
        )}
        {error && (
          <p className="banner error" role="alert">
            {error}
          </p>
        )}
        <Composer
          value={input}
          onChange={setInput}
          onSubmit={() => void send()}
          busy={busy}
          placeholder="作りたい物や質問を入力（例: 〜が欲しい / 〇〇プロジェクトの△△ってどういう意味だっけ？）"
        />
      </div>
    </section>
  );
}

function QuickPrompt({
  icon,
  label,
  text,
  onPick,
}: {
  icon: ReactNode;
  label: string;
  text: string;
  onPick: (t: string) => void;
}) {
  return (
    <button type="button" className="quick-chip" onClick={() => onPick(text)} title={text}>
      {icon}
      <span>{label}</span>
    </button>
  );
}

/** Progress / course-correction messages folded into one quiet row. */
function ActivityLog({ messages }: { messages: Message[] }) {
  const [open, setOpen] = useState(false);
  const last = messages[messages.length - 1];
  const corrections = messages.filter((m) => m.kind === "course_correction").length;
  const firstLine = (s: string) => s.split("\n")[0];
  return (
    <li className="activity-log" data-testid="activity-log">
      <button type="button" className="activity-toggle" aria-expanded={open} onClick={() => setOpen((v) => !v)}>
        {open ? <ChevronDown size={13} aria-hidden="true" /> : <ChevronRight size={13} aria-hidden="true" />}
        <span className="activity-count">作業ログ {messages.length} 件</span>
        {corrections > 0 && (
          <span className="note-badge correction">
            <Compass size={11} aria-hidden="true" /> 軌道修正 {corrections}
          </span>
        )}
        {!open && <span className="activity-last truncate">{firstLine(last.content)}</span>}
      </button>
      {open && (
        <ul className="activity-items">
          {messages.map((m) => (
            <li key={m.id} className={`activity-item kind-${m.kind}`}>
              <Markdown text={m.content} />
            </li>
          ))}
        </ul>
      )}
    </li>
  );
}

function findLastIndex<T>(arr: T[], pred: (v: T) => boolean): number {
  for (let i = arr.length - 1; i >= 0; i -= 1) if (pred(arr[i])) return i;
  return -1;
}
