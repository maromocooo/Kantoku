import { useCallback, useEffect, useMemo, useState } from "react";
import {
  brainLabel,
  errorText,
  isTauri,
  planDetails,
  tauriApi,
  type ActiveAgent,
  type DaemonStatus,
  type KantokuApi,
  type PartState,
  type Project,
  type Session,
  type SettingsView,
} from "./api";
import { createMockApi } from "./mockApi";
import kantokuLogo from "./assets/kantoku-logo.png";
import kantokuLogoDark from "./assets/kantoku-logo-dark.png";
import ActiveAgentsPopover from "./components/ActiveAgentsPopover";
import type { PendingAttachment } from "./components/attachmentFormat";
import Sidebar, { NAV_ITEMS, type ViewId } from "./components/Sidebar";
import ProjectForm from "./components/ProjectForm";
import ChatView from "./views/ChatView";
import PartsBoardView from "./views/PartsBoardView";
import GraphView from "./views/GraphView";
import MemoryView from "./views/MemoryView";
import DaihonView from "./views/DaihonView";
import SettingsScreen from "./views/SettingsView";

export type { ViewId };

/** Tauri IPC inside the desktop app, an in-memory mock in a plain browser. */
export function defaultApi(): KantokuApi {
  return isTauri() ? tauriApi : createMockApi();
}

/** `#graph`, `#memory`, ... open a view directly (handy for previews). */
function initialView(): ViewId {
  const hash = typeof window !== "undefined" ? window.location.hash.replace(/^#/, "") : "";
  return NAV_ITEMS.some((i) => i.id === hash) ? (hash as ViewId) : "chat";
}

export default function App({ api: apiProp }: { api?: KantokuApi }) {
  const api = useMemo(() => apiProp ?? defaultApi(), [apiProp]);
  const [view, setView] = useState<ViewId>(initialView);
  const [projects, setProjects] = useState<Project[]>([]);
  const [projectId, setProjectId] = useState<string | null>(null);
  const [sessions, setSessions] = useState<Session[]>([]);
  const [sessionId, setSessionId] = useState<string | null>(null);
  const [settings, setSettings] = useState<SettingsView | null>(null);
  const [daemonStatus, setDaemonStatus] = useState<DaemonStatus | null>(null);
  const [restartingDaemon, setRestartingDaemon] = useState(false);
  const [activeAgents, setActiveAgents] = useState<ActiveAgent[]>([]);
  const [partsBadge, setPartsBadge] = useState<{ running: number; reviewPending: number }>({
    running: 0,
    reviewPending: 0,
  });
  const [logFocus, setLogFocus] = useState<{ agentId: string; role: ActiveAgent["role"]; seq: number } | null>(null);
  const [chatDrafts, setChatDrafts] = useState<Record<string, string>>({});
  const [chatAttachments, setChatAttachments] = useState<Record<string, PendingAttachment[]>>({});
  const [loaded, setLoaded] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const countBadge = useCallback((parts: PartState[]) => {
    let running = 0;
    let reviewPending = 0;
    for (const p of parts) {
      if (p.status === "review_pending" || p.status === "needs_input") reviewPending += 1;
      else if (["running", "verifying", "merging", "revising", "approved"].includes(p.status)) running += 1;
    }
    return { running, reviewPending };
  }, []);

  useEffect(() => {
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    api
      .getActiveAgents()
      .then((initial) => {
        if (!cancelled) setActiveAgents(initial);
      })
      .catch(() => {
        /* active agents unavailable */
      });
    api
      .onOrchestratorEvent((event) => {
        if (event.type === "active_agents_changed") {
          setActiveAgents(event.agents);
        } else if (event.type === "plan_updated" && (!projectId || event.plan.project_id === projectId)) {
          setPartsBadge(countBadge(planDetails(event.plan).parts ?? []));
        } else if (event.type === "part_updated" && projectId) {
          api
            .getActivePlan(projectId)
            .then((p) => {
              if (!cancelled) setPartsBadge(countBadge(planDetails(p).parts ?? []));
            })
            .catch(() => {
              /* ignore */
            });
        }
      })
      .then((u) => {
        if (cancelled) u();
        else unlisten = u;
      })
      .catch(() => {
        /* events unavailable */
      });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [api, projectId, countBadge]);

  useEffect(() => {
    if (!projectId) {
      setPartsBadge({ running: 0, reviewPending: 0 });
      return;
    }
    let cancelled = false;
    api
      .getActivePlan(projectId)
      .then((p) => {
        if (!cancelled) setPartsBadge(countBadge(planDetails(p).parts ?? []));
      })
      .catch(() => {
        /* ignore */
      });
    return () => {
      cancelled = true;
    };
  }, [api, projectId, countBadge]);

  useEffect(() => {
    const onHash = () => setView(initialView());
    window.addEventListener("hashchange", onHash);
    return () => window.removeEventListener("hashchange", onHash);
  }, []);

  const project = projects.find((p) => p.id === projectId) ?? null;
  const active = NAV_ITEMS.find((i) => i.id === view) ?? NAV_ITEMS[0];

  // Automatically run Kantoku's own watch in the background when the opened
  // project has stale/unchecked scenarios, so the user never has to run it manually.
  useEffect(() => {
    if (!project?.id || !project.root_path) return;
    api.ensureDaihonWatch(project.id).catch(() => {
      /* ignore: the project has no readable script */
    });
  }, [api, project?.id, project?.root_path]);

  const loadSessions = useCallback(
    async (pid: string, preferSession?: string | null) => {
      const list = await api.listSessions(pid);
      setSessions(list);
      if (preferSession !== undefined) {
        setSessionId(preferSession);
      } else {
        const open = [...list].reverse().find((s) => !s.ended_at) ?? list[list.length - 1] ?? null;
        setSessionId(open?.id ?? null);
      }
    },
    [api],
  );

  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const [list, s, d] = await Promise.all([
          api.listProjects(),
          api.getSettings().catch(() => null),
          api.getDaemonStatus().catch(() => null),
        ]);
        if (cancelled) return;
        setProjects(list);
        setSettings(s);
        setDaemonStatus(d);
        const current = list.find((p) => p.id === s?.settings.current_project_id) ?? list[0] ?? null;
        if (current) {
          setProjectId(current.id);
          await loadSessions(current.id);
        }
      } catch (e) {
        if (!cancelled) setError(errorText(e));
      } finally {
        if (!cancelled) setLoaded(true);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [api, loadSessions]);

  async function selectProject(id: string) {
    try {
      await api.selectProject(id);
      setProjectId(id);
      await loadSessions(id);
      setError(null);
    } catch (e) {
      setError(errorText(e));
    }
  }

  async function createProject(name: string, rootPath: string | null) {
    const p = await api.createProject(name, rootPath);
    setProjects(await api.listProjects());
    await api.selectProject(p.id);
    setProjectId(p.id);
    await loadSessions(p.id);
  }

  async function newSession() {
    if (!projectId) return;
    try {
      const s = await api.createSession(projectId, null);
      await loadSessions(projectId, s.id);
      setView("chat");
    } catch (e) {
      setError(errorText(e));
    }
  }

  const onSessionUsed = useCallback(
    (id: string) => {
      setSessionId(id);
      if (projectId) {
        setChatDrafts((prev) => {
          const newKey = `${projectId}:__new__`;
          if (!(newKey in prev)) return prev;
          const next = { ...prev };
          delete next[newKey];
          return next;
        });
        setChatAttachments((prev) => {
          const newKey = `${projectId}:__new__`;
          if (!(newKey in prev)) return prev;
          const next = { ...prev };
          delete next[newKey];
          return next;
        });
        void loadSessions(projectId, id);
      }
    },
    [projectId, loadSessions],
  );

  const chatDraftKey = project ? `${project.id}:${sessionId ?? "__new__"}` : "";
  const handleChatDraftChange = useCallback(
    (value: string) => {
      if (!chatDraftKey) return;
      setChatDrafts((prev) => {
        if ((prev[chatDraftKey] ?? "") === value) return prev;
        return { ...prev, [chatDraftKey]: value };
      });
    },
    [chatDraftKey],
  );
  const handleChatAttachmentsChange = useCallback(
    (next: PendingAttachment[]) => {
      if (!chatDraftKey) return;
      setChatAttachments((prev) => ({ ...prev, [chatDraftKey]: next }));
    },
    [chatDraftKey],
  );

  async function restartStaleDaemon() {
    setRestartingDaemon(true);
    setError(null);
    try {
      await api.stopDaemon();
      const next = await api.startDaemon();
      setDaemonStatus(next);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setRestartingDaemon(false);
    }
  }

  const connection: "online" | "offline" | "mock" = api.mode === "mock" ? "mock" : settings ? "online" : "offline";
  const badge = brainLabel(settings);

  return (
    <div className="app-shell">
      <Sidebar
        view={view}
        onView={setView}
        brain={badge}
        connection={connection}
        projects={projects}
        currentProjectId={projectId}
        onSelectProject={selectProject}
        onCreateProject={createProject}
        sessions={sessions}
        currentSessionId={sessionId}
        onSelectSession={(id) => {
          setSessionId(id);
          setView("chat");
        }}
        onNewSession={newSession}
        partsBadge={partsBadge}
      />
      <main className={`main view-${view}`} aria-labelledby="view-title">
        <header className="main-head" data-tauri-drag-region>
          <div>
            <h2 id="view-title">{active.label}</h2>
            <p className="view-description">{active.description}</p>
          </div>
          <div className="main-head-right">
            <ActiveAgentsPopover
              agents={activeAgents}
              onInspectLogs={(agent) => {
                setLogFocus({ agentId: agent.id, role: agent.role, seq: Date.now() });
                setView("chat");
              }}
            />
            {project && (
              <span className="project-pill" title={project.root_path ?? undefined}>
                {project.name}
              </span>
            )}
          </div>
        </header>
        {api.mode === "mock" && (
          <p className="preview-banner" role="note">
            ブラウザプレビュー中です（Tauri 外のためデモデータで動作しています）。
          </p>
        )}
        {daemonStatus?.running && daemonStatus.stale_binary && (
          <div className="stale-daemon-banner" role="status" data-testid="stale-daemon-banner">
            <span>
              {daemonStatus.running_plans.length > 0
                ? `古いバージョンの常駐デーモン（PID ${daemonStatus.pid ?? "-"}）が実行中プランを継続中です。完了後に再起動すると生ログ配信・無応答タイムアウトが有効になります。`
                : `古いバージョンの常駐デーモン（PID ${daemonStatus.pid ?? "-"}）が稼働中です。最新バイナリへ再起動すると生ログ配信・無応答タイムアウトが有効になります。`}
            </span>
            <button
              type="button"
              className="btn primary sm"
              disabled={restartingDaemon}
              onClick={() => void restartStaleDaemon()}
              data-testid="restart-stale-daemon-btn"
            >
              {restartingDaemon ? "再起動中…" : "最新バイナリで再起動"}
            </button>
          </div>
        )}
        {error && (
          <p className="banner error" role="alert">
            {error}
          </p>
        )}
        <div className="main-body">
          {view === "settings" ? (
            <SettingsScreen api={api} onSaved={setSettings} />
          ) : view === "graph" ? (
            <GraphView api={api} projects={projects} currentProjectId={projectId} />
          ) : view === "memory" ? (
            <MemoryView api={api} projects={projects} currentProjectId={projectId} />
          ) : loaded && !project ? (
            <Onboarding onCreate={createProject} />
          ) : view === "daihon" ? (
            project && <DaihonView api={api} project={project} activeAgents={activeAgents} />
          ) : view === "parts" ? (
            project && (
              <PartsBoardView
                api={api}
                project={project}
                activeAgents={activeAgents}
                onOpenChat={() => setView("chat")}
                onAskInChat={(prefill) => {
                  if (chatDraftKey) {
                    setChatDrafts((prev) => ({ ...prev, [chatDraftKey]: prefill }));
                  }
                  setView("chat");
                }}
              />
            )
          ) : (
            project && (
              <ChatView
                key={project.id}
                api={api}
                project={project}
                projects={projects}
                sessionId={sessionId}
                onSessionUsed={onSessionUsed}
                daihonAutoSync={settings?.settings.daihon_auto_sync ?? true}
                activeAgents={activeAgents}
                logFocus={logFocus}
                onOpenPartsBoard={() => setView("parts")}
                notifyEnabled={settings?.settings.notify?.enabled ?? false}
                draft={chatDrafts[chatDraftKey] ?? ""}
                onDraftChange={handleChatDraftChange}
                attachments={chatAttachments[chatDraftKey] ?? []}
                onAttachmentsChange={handleChatAttachmentsChange}
              />
            )
          )}
        </div>
      </main>
    </div>
  );
}

function Onboarding({ onCreate }: { onCreate: (name: string, root: string | null) => Promise<void> }) {
  return (
    <section className="onboarding" aria-label="はじめに">
      <div className="onboarding-card">
        <picture className="onboarding-logo-picture">
          <source srcSet={kantokuLogoDark} media="(prefers-color-scheme: dark)" />
          <img src={kantokuLogo} alt="Kantoku" className="onboarding-logo" />
        </picture>
        <h3>Kantoku へようこそ</h3>
        <p>
          まず作業するプロジェクトを登録してください。ローカルのリポジトリを指定すると、俯瞰エージェントが Daihon
          シナリオを読み取り、作業エージェント（claude / codex / agy）を振り分けて開発を進めます。
        </p>
        <ProjectForm onCreate={onCreate} />
      </div>
    </section>
  );
}
