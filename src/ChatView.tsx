import { useCallback, useEffect, useState, type FormEvent } from "react";
import type { KantokuApi, Message, Plan, Project } from "./api";

interface Props {
  api: KantokuApi;
}

const PLAN_STATUS_LABEL: Record<string, string> = {
  planning: "承認待ち",
  approved: "承認済み",
  executing: "自律実行中",
  verifying: "検証中",
  completed: "完了",
  needs_attention: "要確認",
  failed: "停止",
};

function errorText(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

/**
 * Minimal chat with the single overseer agent: send a message, read the
 * reply, review a plan and approve it. Full styling comes in the next
 * milestone; this wires the UI to the IPC commands.
 */
export default function ChatView({ api }: Props) {
  const [project, setProject] = useState<Project | null>(null);
  const [loaded, setLoaded] = useState(false);
  const [sessionId, setSessionId] = useState<string | null>(null);
  const [messages, setMessages] = useState<Message[]>([]);
  const [plan, setPlan] = useState<Plan | null>(null);
  const [input, setInput] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [newName, setNewName] = useState("");
  const [newRoot, setNewRoot] = useState("");

  const openProject = useCallback(
    async (p: Project) => {
      setProject(p);
      const sessions = await api.listSessions(p.id);
      const open = [...sessions].reverse().find((s) => !s.ended_at) ?? null;
      setSessionId(open?.id ?? null);
      setMessages(open ? await api.getMessages(open.id) : []);
      setPlan(await api.getActivePlan(p.id));
    },
    [api],
  );

  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const [projects, settings] = await Promise.all([api.listProjects(), api.getSettings()]);
        if (cancelled) return;
        const current =
          projects.find((p) => p.id === settings.settings.current_project_id) ?? projects[0] ?? null;
        if (current) await openProject(current);
      } catch (e) {
        if (!cancelled) setError(errorText(e));
      } finally {
        if (!cancelled) setLoaded(true);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [api, openProject]);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    api
      .onOrchestratorEvent((event) => {
        if (event.type === "message_added") {
          const m = (event as { message: Message }).message;
          setMessages((prev) => (prev.some((x) => x.id === m.id) ? prev : [...prev, m]));
        } else if (event.type === "plan_updated") {
          setPlan((event as { plan: Plan }).plan);
        }
      })
      .then((u) => {
        unlisten = u;
      })
      .catch(() => {
        /* not running inside Tauri */
      });
    return () => unlisten?.();
  }, [api]);

  async function createProject(e: FormEvent) {
    e.preventDefault();
    if (!newName.trim()) return;
    try {
      const p = await api.createProject(newName.trim(), newRoot.trim() || null);
      await api.selectProject(p.id);
      await openProject(p);
      setError(null);
    } catch (err) {
      setError(errorText(err));
    }
  }

  async function send(e: FormEvent) {
    e.preventDefault();
    const content = input.trim();
    if (!content || !project || busy) return;
    setBusy(true);
    setError(null);
    try {
      const resp = await api.sendMessage(project.id, sessionId, content);
      setSessionId(resp.session_id);
      setMessages((prev) => {
        const next = [...prev];
        for (const m of [resp.user_message, resp.reply]) {
          if (!next.some((x) => x.id === m.id)) next.push(m);
        }
        return next;
      });
      if (resp.plan) setPlan(resp.plan);
      setInput("");
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  }

  async function approve() {
    if (!plan) return;
    try {
      setPlan(await api.approvePlan(plan.id, true));
    } catch (err) {
      setError(errorText(err));
    }
  }

  if (loaded && !project) {
    return (
      <section className="chat" aria-label="プロジェクトの作成">
        <p>まず作業するプロジェクトを登録してください。</p>
        <form className="project-form" onSubmit={createProject}>
          <label>
            プロジェクト名
            <input value={newName} onChange={(e) => setNewName(e.target.value)} />
          </label>
          <label>
            作業ディレクトリ
            <input value={newRoot} onChange={(e) => setNewRoot(e.target.value)} placeholder="/path/to/repo" />
          </label>
          <button type="submit">登録</button>
        </form>
        {error && <p role="alert" className="error">{error}</p>}
      </section>
    );
  }

  return (
    <section className="chat" aria-label="俯瞰エージェントとのチャット">
      {project && <p className="chat-project">プロジェクト: {project.name}</p>}
      <ol className="messages" aria-label="会話">
        {messages.map((m) => (
          <li key={m.id} className={`message ${m.role} kind-${m.kind}`}>
            <span className="message-role">{m.role === "user" ? "あなた" : "俯瞰エージェント"}</span>
            <div className="message-body">{m.content}</div>
          </li>
        ))}
      </ol>
      {plan && (
        <aside className="plan-card" aria-label="プラン">
          <h3>
            プラン: {plan.goal}
            <span className="plan-status">（{PLAN_STATUS_LABEL[plan.status] ?? plan.status}）</span>
          </h3>
          <ol>
            {plan.steps.map((s) => (
              <li key={s.id}>
                {s.title} — {s.assigned_agent ?? "-"}（{s.status}）
              </li>
            ))}
          </ol>
          {plan.status === "planning" && (
            <button type="button" onClick={approve}>
              承認して自律実行
            </button>
          )}
        </aside>
      )}
      <form className="composer" onSubmit={send}>
        <textarea
          aria-label="俯瞰エージェントへのメッセージ"
          placeholder="作りたい物や質問を入力（例: 〜が欲しい / 〇〇プロジェクトの△△ってどういう意味だっけ？）"
          value={input}
          onChange={(e) => setInput(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
              e.currentTarget.form?.requestSubmit();
            }
          }}
          disabled={!project}
        />
        <button type="submit" disabled={!project || busy || !input.trim()}>
          {busy ? "送信中…" : "送信"}
        </button>
      </form>
      {error && <p role="alert" className="error">{error}</p>}
    </section>
  );
}
