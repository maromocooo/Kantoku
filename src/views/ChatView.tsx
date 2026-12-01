import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { Compass, FileText, ImageIcon, Lightbulb, ListChecks, Maximize2, MessageCircleQuestion, ScrollText, X } from "lucide-react";
import kantokuIcon from "../assets/kantoku-icon.png";
import kantokuSquircle from "../assets/kantoku-squircle.png";
import {
  errorText,
  isTauri,
  planDetails,
  type ActiveAgent,
  type AgentRole,
  type CapabilityItem,
  type ClarificationAnswerInput,
  type ExecutionStrategy,
  type FinalReport,
  type KantokuApi,
  type Message,
  type PendingQuestion,
  type Plan,
  type PlanRunState,
  type Project,
  type QaAnswer,
  type RuntimeLogEntry,
  RUNTIME_LOG_CAPACITY,
} from "../api";
import ActivityLogModal, { activityPreviewLine } from "../components/ActivityLogModal";
import {
  appendAttachmentBlock,
  fileToDataUrl,
  normalizeAttachmentFileName,
  parseMessageAttachments,
  type ParsedAttachment,
  type PendingAttachment,
} from "../components/attachmentFormat";
import ClarificationCard from "../components/ClarificationCard";
import Markdown from "../components/Markdown";
import PlanCard from "../components/PlanCard";
import CitationCards from "../components/CitationCards";
import ReportCard from "../components/ReportCard";
import RunStatusBar, { type RunActivity, type VerificationProgress } from "../components/RunStatusBar";
import Composer from "../components/Composer";
import RuntimeLogDrawer, {
  RuntimeLogToggle,
  ThinkingStatus,
  type LogRoleFilter,
} from "../components/RuntimeLogDrawer";

interface Props {
  api: KantokuApi;
  project: Project;
  projects?: Project[];
  sessionId: string | null;
  onSessionUsed?: (sessionId: string) => void;
  /** The "auto-register approved plans in Daihon" setting. */
  daihonAutoSync?: boolean;
  /** Currently running agents (shown in the per-instance runtime log selector). */
  activeAgents?: ActiveAgent[];
  /** Opens the runtime log drawer pinned to one specific agent instance. */
  logFocus?: { agentId: string; role: AgentRole; seq: number } | null;
  /** Jump to the dedicated Parts Board view. */
  onOpenPartsBoard?: () => void;
  /** Whether ntfy smartphone notifications are enabled. */
  notifyEnabled?: boolean;
  /** Controlled composer draft preserved across tab/project switches. */
  draft?: string;
  onDraftChange?: (value: string) => void;
  /** Controlled pending attachments preserved across tab/project switches. */
  attachments?: PendingAttachment[];
  onAttachmentsChange?: (next: PendingAttachment[]) => void;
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
export default function ChatView({
  api,
  project,
  projects = [],
  sessionId,
  onSessionUsed,
  daihonAutoSync = true,
  activeAgents = [],
  logFocus = null,
  onOpenPartsBoard,
  notifyEnabled = false,
  draft,
  onDraftChange,
  attachments: attachmentsProp,
  onAttachmentsChange,
}: Props) {
  const autoSync = daihonAutoSync && !!project.root_path;
  const [messages, setMessages] = useState<Message[]>([]);
  const [plan, setPlan] = useState<Plan | null>(null);
  const [pendingQuestions, setPendingQuestions] = useState<PendingQuestion[]>([]);
  const [answeringQuestionId, setAnsweringQuestionId] = useState<string | null>(null);
  const [report, setReport] = useState<FinalReport | null>(null);
  const [qaById, setQaById] = useState<Record<string, QaAnswer>>({});
  const [activity, setActivity] = useState<RunActivity | null>(null);
  const [verification, setVerification] = useState<VerificationProgress | null>(null);
  const [correction, setCorrection] = useState<string | null>(null);
  const [daihonHeadline, setDaihonHeadline] = useState<string | null>(null);
  const [localInput, setLocalInput] = useState("");
  const isControlledDraft = draft !== undefined && onDraftChange !== undefined;
  const input = isControlledDraft ? draft : localInput;
  const inputRef = useRef(input);
  inputRef.current = input;
  const setInput = useCallback(
    (next: string | ((prev: string) => string)) => {
      const value = typeof next === "function" ? next(inputRef.current) : next;
      if (isControlledDraft) onDraftChange!(value);
      else setLocalInput(value);
    },
    [isControlledDraft, onDraftChange],
  );
  const [localAttachments, setLocalAttachments] = useState<PendingAttachment[]>([]);
  const isControlledAttachments = attachmentsProp !== undefined && onAttachmentsChange !== undefined;
  const pendingAttachments = isControlledAttachments ? attachmentsProp : localAttachments;
  const pendingAttachmentsRef = useRef(pendingAttachments);
  pendingAttachmentsRef.current = pendingAttachments;
  const setPendingAttachments = useCallback(
    (next: PendingAttachment[] | ((prev: PendingAttachment[]) => PendingAttachment[])) => {
      const value = typeof next === "function" ? next(pendingAttachmentsRef.current) : next;
      if (isControlledAttachments) onAttachmentsChange!(value);
      else setLocalAttachments(value);
    },
    [isControlledAttachments, onAttachmentsChange],
  );
  const [attaching, setAttaching] = useState(false);
  const [externalDragOver, setExternalDragOver] = useState(false);
  const [previewCache, setPreviewCache] = useState<Record<string, string>>({});
  const [lightboxImage, setLightboxImage] = useState<{ src: string; name: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [approving, setApproving] = useState(false);
  const [updatingOptions, setUpdatingOptions] = useState(false);
  const [resuming, setResuming] = useState(false);
  const [runState, setRunState] = useState<PlanRunState | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  // Behind-the-scenes runtime log (drawer closed by default).
  const [logs, setLogs] = useState<RuntimeLogEntry[]>([]);
  const [logsOpen, setLogsOpen] = useState(false);
  const [logRoleFilter, setLogRoleFilter] = useState<LogRoleFilter>("all");
  const [logAgentId, setLogAgentId] = useState<string | null>(null);

  useEffect(() => {
    if (!logFocus) return;
    setLogRoleFilter(logFocus.role);
    setLogAgentId(logFocus.agentId);
    setLogsOpen(true);
  }, [logFocus]);
  // The in-flight send or clarification submission: when it started and the last log id before it.
  const [pending, setPending] = useState<{ startedAt: number; logMark: number; label?: string } | null>(null);
  const [streamingText, setStreamingText] = useState("");
  const [streamingPhase, setStreamingPhase] = useState<string | null>(null);
  const [failedDraft, setFailedDraft] = useState<string | null>(null);
  const logsRef = useRef<RuntimeLogEntry[]>([]);
  // The session in use: the prop, or the one the backend opened on first send.
  const [currentSession, setCurrentSession] = useState<string | null>(sessionId);
  const sessionRef = useRef(sessionId);
  const planRef = useRef<Plan | null>(null);
  const scrollRef = useRef<HTMLDivElement>(null);

  sessionRef.current = currentSession;
  planRef.current = plan;
  logsRef.current = logs;

  // Runtime log entries recorded before this view mounted.
  useEffect(() => {
    let cancelled = false;
    api
      .getRuntimeLogs()
      .then((initial) => {
        if (cancelled) return;
        setLogs((prev) => mergeLogs(initial, prev));
      })
      .catch(() => {
        /* runtime log unavailable */
      });
    return () => {
      cancelled = true;
    };
  }, [api]);

  useEffect(() => {
    setCurrentSession(sessionId);
    setStreamingText("");
    setStreamingPhase(null);
  }, [sessionId, project.id]);

  const adoptPlan = useCallback((p: Plan | null) => {
    setPlan(p);
    if (!p) setRunState(null);
    const r = planDetails(p).final_report;
    setReport(r && p?.status !== "superseded" ? r : null);
  }, []);

  const refreshRunState = useCallback(
    (planId: string) => {
      api
        .getPlanRunState(planId)
        .then((st) => {
          if (planRef.current?.id === planId) setRunState(st);
        })
        .catch(() => {
          /* ignore if unsupported */
        });
    },
    [api],
  );

  useEffect(() => {
    if (!plan) {
      setRunState(null);
      return;
    }
    refreshRunState(plan.id);
  }, [plan?.id, plan?.status, refreshRunState]);

  // Load the session's messages and the project's active plan.
  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const [msgs, active, openQuestions] = await Promise.all([
          sessionId ? api.getMessages(sessionId) : Promise.resolve([] as Message[]),
          api.getActivePlan(project.id),
          api.listPendingQuestions(project.id).catch(() => [] as PendingQuestion[]),
        ]);
        if (cancelled) return;
        setMessages(msgs);
        adoptPlan(relevant(active, sessionId));
        setPendingQuestions(openQuestions);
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
            if (m.role !== "user" && m.kind !== "progress") {
              setStreamingText("");
              setStreamingPhase(null);
            }
            return;
          }
          case "plan_updated": {
            const p = event.plan;
            if (p.project_id !== project.id) return;
            const current = planRef.current;
            if (current?.id === p.id || relevant(p, sessionRef.current)) adoptPlan(p);
            if (!RUNNING.has(p.status)) {
              setActivity(null);
              setVerification(null);
            }
            return;
          }
          case "step_started":
            if (planRef.current?.id !== event.plan_id) return;
            setRunState((prev) => (prev ? { ...prev, running: true, can_resume: false } : prev));
            setVerification(null);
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
          case "verification_command_started":
            if (planRef.current?.id !== event.plan_id) return;
            setVerification((prev) => ({
              planId: event.plan_id,
              total: event.total,
              current: {
                index: event.index,
                total: event.total,
                command: event.command,
                purpose: event.purpose,
              },
              results: prev && prev.planId === event.plan_id && event.index > 1 ? prev.results : [],
            }));
            return;
          case "verification_command_finished":
            if (planRef.current?.id !== event.plan_id) return;
            setVerification((prev) => {
              const prevResults = prev && prev.planId === event.plan_id ? prev.results : [];
              return {
                planId: event.plan_id,
                total: event.total,
                current: null,
                results: [...prevResults, event.result],
              };
            });
            return;
          case "verification_finished":
            if (planRef.current?.id !== event.plan_id) return;
            setVerification({
              planId: event.plan_id,
              total: event.results.length,
              current: null,
              results: event.results,
            });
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
            setVerification(null);
            setCorrection(null);
            refreshRunState(event.plan_id);
            return;
          case "plan_failed":
            if (planRef.current?.id !== event.plan_id) return;
            setActivity(null);
            setVerification(null);
            setNotice(`自律実行が停止しました: ${event.reason}`);
            refreshRunState(event.plan_id);
            return;
          case "part_updated": {
            const current = planRef.current;
            if (!current || current.id !== event.plan_id) return;
            const d = planDetails(current);
            const parts = (d.parts ?? []).map((pt) => (pt.part_key === event.part.part_key ? event.part : pt));
            adoptPlan({ ...current, details_json: JSON.stringify({ ...d, parts }) });
            return;
          }
          case "question_opened":
            if (event.question.project_id === project.id) {
              setPendingQuestions((prev) =>
                prev.some((q) => q.id === event.question.id) ? prev : [...prev, event.question],
              );
            }
            return;
          case "question_resolved":
            setPendingQuestions((prev) => prev.filter((q) => q.id !== event.question_id));
            return;
          case "runtime_log":
            setLogs((prev) => mergeLogs(prev, [event.entry]));
            return;
          case "chat_stream_delta": {
            if (sessionRef.current && event.session_id !== sessionRef.current) return;
            if (event.reset) {
              setStreamingText(event.delta);
            } else if (event.delta) {
              setStreamingText((prev) => prev + event.delta);
            }
            if (event.phase !== undefined && event.phase !== null) {
              setStreamingPhase(event.phase);
            }
            return;
          }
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

  const remoteOverseer = activeAgents.find(
    (a) => a.role === "overseer" && (!a.project_id || a.project_id === project.id),
  );
  const wasRemoteOverseerRef = useRef(false);
  useEffect(() => {
    const active = Boolean(remoteOverseer);
    if (wasRemoteOverseerRef.current && !active) {
      const sid = sessionRef.current;
      void Promise.all([
        sid ? api.getMessages(sid) : Promise.resolve(null as Message[] | null),
        api.getActivePlan(project.id),
        api.listPendingQuestions(project.id).catch(() => [] as PendingQuestion[]),
      ])
        .then(([msgs, activePlan, openQ]) => {
          if (msgs) setMessages(msgs);
          adoptPlan(relevant(activePlan, sid));
          setPendingQuestions(openQ);
        })
        .catch(() => {
          /* ignore */
        });
    }
    wasRemoteOverseerRef.current = active;
  }, [remoteOverseer, api, project.id, adoptPlan]);

  useEffect(() => {
    const el = scrollRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [messages, plan, report, busy, pending, streamingText, streamingPhase, remoteOverseer?.id]);

  const attachFiles = useCallback(
    async (files: File[]) => {
      if (!files.length) return;
      setAttaching(true);
      setError(null);
      try {
        const added: PendingAttachment[] = [];
        const newPreviews: Record<string, string> = {};
        for (let i = 0; i < files.length; i += 1) {
          const f = files[i];
          const dataUrl = await fileToDataUrl(f);
          const name = normalizeAttachmentFileName(f, i);
          const ref = await api.saveAttachment(project.id, {
            name,
            mimeType: f.type || null,
            dataBase64: dataUrl,
          });
          const previewUrl = ref.is_image ? dataUrl : null;
          if (previewUrl) newPreviews[ref.path] = previewUrl;
          added.push({ ref, previewUrl });
        }
        if (Object.keys(newPreviews).length > 0) {
          setPreviewCache((prev) => ({ ...prev, ...newPreviews }));
        }
        setPendingAttachments((prev) => [...prev, ...added]);
      } catch (e) {
        setError(errorText(e));
      } finally {
        setAttaching(false);
      }
    },
    [api, project.id, setPendingAttachments],
  );

  const attachNativePaths = useCallback(
    async (paths: string[]) => {
      if (!paths.length) return;
      setAttaching(true);
      setError(null);
      try {
        const added: PendingAttachment[] = [];
        const newPreviews: Record<string, string> = {};
        for (const p of paths) {
          const base = p.split(/[\\/]/).pop() || "attachment";
          const ref = await api.saveAttachment(project.id, { name: base, sourcePath: p });
          let previewUrl: string | null = null;
          if (ref.is_image) {
            previewUrl = await api.readAttachmentDataUrl(ref.path).catch(() => null);
            if (previewUrl) newPreviews[ref.path] = previewUrl;
          }
          added.push({ ref, previewUrl });
        }
        if (Object.keys(newPreviews).length > 0) {
          setPreviewCache((prev) => ({ ...prev, ...newPreviews }));
        }
        setPendingAttachments((prev) => [...prev, ...added]);
      } catch (e) {
        setError(errorText(e));
      } finally {
        setAttaching(false);
      }
    },
    [api, project.id, setPendingAttachments],
  );

  const pasteEmptyClipboard = useCallback(async () => {
    setAttaching(true);
    setError(null);
    try {
      const refs = await api.pasteClipboardAttachments(project.id);
      if (refs.length === 0) return;
      const added: PendingAttachment[] = [];
      const newPreviews: Record<string, string> = {};
      for (const ref of refs) {
        let previewUrl: string | null = null;
        if (ref.is_image) {
          previewUrl = await api.readAttachmentDataUrl(ref.path).catch(() => null);
          if (previewUrl) newPreviews[ref.path] = previewUrl;
        }
        added.push({ ref, previewUrl });
      }
      if (Object.keys(newPreviews).length > 0) {
        setPreviewCache((prev) => ({ ...prev, ...newPreviews }));
      }
      setPendingAttachments((prev) => [...prev, ...added]);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setAttaching(false);
    }
  }, [api, project.id, setPendingAttachments]);

  const removeAttachment = useCallback(
    (id: string) => {
      setPendingAttachments((prev) => prev.filter((item) => item.ref.id !== id));
    },
    [setPendingAttachments],
  );

  // Tauri v2 native Finder drag-and-drop support (intercepts OS file drops).
  useEffect(() => {
    if (!isTauri()) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    import("@tauri-apps/api/webview")
      .then(({ getCurrentWebview }) =>
        getCurrentWebview().onDragDropEvent((ev) => {
          if (disposed) return;
          if (ev.payload.type === "enter" || ev.payload.type === "over") {
            setExternalDragOver(true);
          } else if (ev.payload.type === "leave") {
            setExternalDragOver(false);
          } else if (ev.payload.type === "drop") {
            setExternalDragOver(false);
            if (ev.payload.paths.length > 0) {
              void attachNativePaths(ev.payload.paths);
            }
          }
        }),
      )
      .then((u) => {
        if (disposed) u();
        else unlisten = u;
      })
      .catch(() => {
        /* ignore outside Tauri webview */
      });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [attachNativePaths]);

  async function send(text?: string) {
    const content = (text ?? input).trim();
    const attached = text === undefined ? pendingAttachments : [];
    const attachedRefs = attached.map((a) => a.ref);
    if ((!content && attachedRefs.length === 0) || busy) return;
    // Optimistic: clear the input and show the user's bubble immediately.
    const tempId = `pending-${Date.now()}`;
    const displayContent =
      attachedRefs.length > 0 ? appendAttachmentBlock(content, attachedRefs) : content;
    const optimistic: Message = {
      id: tempId,
      session_id: currentSession ?? "",
      role: "user",
      kind: "chat",
      content: displayContent,
      created_at: new Date().toISOString(),
    };
    const wasEmpty = messages.length === 0;
    setInput("");
    if (text === undefined && attached.length > 0) setPendingAttachments([]);
    setMessages((prev) => [...prev, optimistic]);
    const mark = logsRef.current.length ? logsRef.current[logsRef.current.length - 1].id : 0;
    setStreamingText("");
    setStreamingPhase(null);
    setPending({ startedAt: Date.now(), logMark: mark });
    setBusy(true);
    setError(null);
    setNotice(null);
    setFailedDraft(null);
    try {
      const resp =
        attachedRefs.length > 0
          ? await api.sendMessage(project.id, currentSession, content, attachedRefs)
          : await api.sendMessage(project.id, currentSession, content);
      sessionRef.current = resp.session_id;
      setCurrentSession(resp.session_id);
      setMessages((prev) => {
        const confirmed = prev.some((x) => x.id === resp.user_message.id);
        const next = confirmed
          ? prev.filter((x) => x.id !== tempId)
          : prev.map((x) => (x.id === tempId ? resp.user_message : x));
        if (!next.some((x) => x.id === resp.reply.id)) next.push(resp.reply);
        return next;
      });
      const qa = resp.qa;
      if (qa) setQaById((prev) => ({ ...prev, [resp.reply.id]: qa }));
      if (resp.plan) {
        adoptPlan(resp.plan);
        if (RUNNING.has(resp.plan.status) || resp.intent === "approve_plan") {
          refreshRunState(resp.plan.id);
        }
      }
      if (resp.pending_question) {
        const pq = resp.pending_question;
        setPendingQuestions((prev) => (prev.some((q) => q.id === pq.id) ? prev : [...prev, pq]));
      }
      if (resp.notices?.length) setNotice(resp.notices.join(" / "));
      if (resp.session_id !== currentSession || wasEmpty) onSessionUsed?.(resp.session_id);
    } catch (e) {
      // Take the optimistic bubble back and keep the text + attachments for a resend.
      setMessages((prev) => prev.filter((x) => x.id !== tempId));
      setInput((cur) => (cur.trim() ? cur : content));
      if (attached.length > 0) {
        setPendingAttachments((cur) => (cur.length > 0 ? cur : attached));
      }
      setFailedDraft(content || null);
      setError(errorText(e));
    } finally {
      setBusy(false);
      setPending(null);
      setStreamingText("");
      setStreamingPhase(null);
    }
  }

  async function clearLogs() {
    setLogs([]);
    try {
      await api.clearRuntimeLogs();
    } catch {
      /* the local view is cleared either way */
    }
  }

  async function updatePlanOptions(
    strategy: ExecutionStrategy,
    maxParallel: number,
    requireApproval: boolean,
  ) {
    if (!plan) return;
    setUpdatingOptions(true);
    setError(null);
    try {
      const updated = await api.updatePlanOptions(plan.id, strategy, maxParallel, requireApproval);
      adoptPlan(updated);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setUpdatingOptions(false);
    }
  }

  async function updatePlanCapabilities(capabilities: CapabilityItem[]) {
    if (!plan) return;
    setUpdatingOptions(true);
    setError(null);
    try {
      const updated = await api.updatePlanCapabilities(plan.id, capabilities);
      adoptPlan(updated);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setUpdatingOptions(false);
    }
  }

  async function submitClarification(
    questionId: string,
    answers: ClarificationAnswerInput[],
    skip: boolean,
  ) {
    const mark = logsRef.current.length ? logsRef.current[logsRef.current.length - 1].id : 0;
    const targetQ = pendingQuestions.find((q) => q.id === questionId);
    const statusLabel =
      targetQ?.kind === "execution_blocker"
        ? "回答を反映してパーツ作業を再開しています…"
        : skip
          ? "お任せでプランを作成しています…"
          : "回答をもとにプランを作成しています…";
    setAnsweringQuestionId(questionId);
    setBusy(true);
    setPending({ startedAt: Date.now(), logMark: mark, label: statusLabel });
    setError(null);
    setNotice(null);
    try {
      const nextPlan = await api.answerClarification(questionId, answers, skip);
      setPendingQuestions((prev) => prev.filter((q) => q.id !== questionId));
      if (nextPlan) adoptPlan(nextPlan);
      if (sessionRef.current) {
        const refreshed = await api.getMessages(sessionRef.current);
        setMessages(refreshed);
      }
    } catch (e) {
      setError(errorText(e));
    } finally {
      setAnsweringQuestionId(null);
      setBusy(false);
      setPending(null);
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
      refreshRunState(plan.id);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setApproving(false);
    }
  }

  async function resume() {
    if (!plan) return;
    setResuming(true);
    setError(null);
    setNotice(null);
    try {
      const started = await api.runPlanAutonomous(plan.id);
      if (!started.started) setNotice(started.message);
      else setNotice(started.message);
      refreshRunState(plan.id);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setResuming(false);
    }
  }

  const items = buildItems(messages);
  const lastPlanIdx = findLastIndex(messages, (m) => m.kind === "plan" && m.role !== "user");
  const lastReportIdx = findLastIndex(messages, (m) => m.kind === "report");
  const planAnchored = plan !== null && lastPlanIdx >= 0;
  const canResume = Boolean(plan && runState?.plan_id === plan.id && runState.can_resume);
  const running = plan !== null && RUNNING.has(plan.status) && !canResume;
  const other = projects.find((p) => p.id !== project.id);
  const errorCount = logs.filter((l) => l.level === "error").length;
  const latestLog = pending ? [...logs].reverse().find((l) => l.id > pending.logMark) ?? null : null;

  function renderMessage(m: Message, index: number): ReactNode {
    const isUser = m.role === "user";
    const parsed = parseMessageAttachments(m.content);
    let body: ReactNode =
      parsed.attachments.length > 0 ? (
        <div className="msg-with-attachments">
          {parsed.text && <Markdown text={parsed.text} />}
          <MessageAttachments
            api={api}
            attachments={parsed.attachments}
            previewCache={previewCache}
            onCachePreview={(path, src) => setPreviewCache((prev) => ({ ...prev, [path]: src }))}
            onOpenImage={(src, name) => setLightboxImage({ src, name })}
          />
        </div>
      ) : (
        <Markdown text={m.content} />
      );
    if (!isUser && m.kind === "plan" && index === lastPlanIdx && plan) {
      body = (
        <>
          <PlanCard
            plan={plan}
            onApprove={approve}
            approving={approving}
            canResume={canResume}
            onResume={resume}
            resuming={resuming}
            runnerMode={runState?.runner_mode}
            daihonAutoSync={autoSync}
            onUpdateOptions={updatePlanOptions}
            onUpdateCapabilities={updatePlanCapabilities}
            updatingOptions={updatingOptions}
            onOpenPartsBoard={onOpenPartsBoard}
          />
          <details className="plan-raw">
            <summary>プランの全文</summary>
            <Markdown text={m.content} />
          </details>
        </>
      );
    } else if (m.kind === "report" && index === lastReportIdx && report) {
      body = (
        <ReportCard
          report={report}
          onContinue={
            !running
              ? () => void send("直前の結果と Daihon の未達項目をもとに、不足分を自動で仕上げてシナリオを通し切って欲しい")
              : undefined
          }
          continuing={busy}
        />
      );
    }
    const qa = qaById[m.id];
    return (
      <li key={m.id} className={`msg ${isUser ? "from-user" : "from-overseer"} kind-${m.kind}`} data-kind={m.kind}>
        {!isUser && (
          <img src={kantokuIcon} alt="" className="avatar avatar-img" aria-hidden="true" />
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
    <section className={`chat${externalDragOver ? " is-external-drag" : ""}`} aria-label="俯瞰エージェントとのチャット">
      {externalDragOver && (
        <div className="chat-drop-overlay" aria-live="polite" data-testid="chat-drop-overlay">
          <div className="chat-drop-card">
            <ImageIcon size={24} aria-hidden="true" />
            <span>ここにドロップしてスクリーンショットやファイルを共有</span>
          </div>
        </div>
      )}
      <div className="chat-scroll" ref={scrollRef}>
        {messages.length === 0 && !plan && pendingQuestions.length === 0 && !remoteOverseer ? (
          <div className="chat-empty">
            <img src={kantokuSquircle} alt="" className="hero-emblem" aria-hidden="true" />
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
                <img src={kantokuIcon} alt="" className="avatar avatar-img" aria-hidden="true" />
                <div className="msg-content">
                  <PlanCard
            plan={plan}
            onApprove={approve}
            approving={approving}
            canResume={canResume}
            onResume={resume}
            resuming={resuming}
            runnerMode={runState?.runner_mode}
            daihonAutoSync={autoSync}
            onUpdateOptions={updatePlanOptions}
            onUpdateCapabilities={updatePlanCapabilities}
            updatingOptions={updatingOptions}
            onOpenPartsBoard={onOpenPartsBoard}
          />
                  {report && lastReportIdx < 0 && (
                    <ReportCard
                      report={report}
                      onContinue={
                        !running
                          ? () =>
                              void send("直前の結果と Daihon の未達項目をもとに、不足分を自動で仕上げてシナリオを通し切って欲しい")
                          : undefined
                      }
                      continuing={busy}
                    />
                  )}
                </div>
              </li>
            )}
            {pendingQuestions
              .filter((q) => !sessionRef.current || q.session_id === sessionRef.current)
              .map((q) => (
                <li key={q.id} className="msg from-overseer kind-clarification">
                  <img src={kantokuIcon} alt="" className="avatar avatar-img" aria-hidden="true" />
                  <div className="msg-content">
                    <ClarificationCard
                      question={q}
                      submitting={answeringQuestionId === q.id}
                      notifyEnabled={notifyEnabled}
                      onSubmit={(answers, skip) => void submitClarification(q.id, answers, skip)}
                    />
                  </div>
                </li>
              ))}
            {((busy && pending) || remoteOverseer || streamingText.length > 0) && (
              <li className="msg from-overseer pending" aria-label="応答を待っています">
                <img src={kantokuIcon} alt="" className="avatar avatar-img" aria-hidden="true" />
                <div className="msg-content">
                  <span className="msg-author">俯瞰エージェント</span>
                  {streamingText.length > 0 && (
                    <div className="reply streaming-reply" data-testid="streaming-reply">
                      <Markdown text={streamingText} />
                      <span className="stream-cursor" aria-hidden="true" />
                    </div>
                  )}
                  <ThinkingStatus
                    startedAt={
                      pending?.startedAt ??
                      (remoteOverseer ? Date.parse(remoteOverseer.started_at) || Date.now() : Date.now())
                    }
                    label={
                      streamingPhase ??
                      pending?.label ??
                      (streamingText.length > 0
                        ? "応答をストリーミング中…"
                        : remoteOverseer
                          ? `${remoteOverseer.task}…`
                          : undefined)
                    }
                    latest={latestLog ?? (remoteOverseer ? logs[logs.length - 1] ?? null : null)}
                    onOpenLogs={() => setLogsOpen(true)}
                  />
                </div>
              </li>
            )}
          </ol>
        )}
      </div>

      <div className="chat-dock">
        {plan && running && (
          <RunStatusBar
            plan={plan}
            activity={activity}
            verification={verification}
            correction={correction}
            daihonHeadline={daihonHeadline}
            onOpenPartsBoard={onOpenPartsBoard}
          />
        )}
        {notice && (
          <p className="banner info" role="status">
            {notice}
          </p>
        )}
        {error && (
          <div className="banner error" role="alert">
            <span>{error}</span>
            {failedDraft && !busy && (
              <button type="button" className="banner-action" onClick={() => void send(failedDraft)}>
                再送する
              </button>
            )}
          </div>
        )}
        <RuntimeLogDrawer
          open={logsOpen}
          logs={logs}
          activeAgents={activeAgents}
          roleFilter={logRoleFilter}
          onRoleFilterChange={setLogRoleFilter}
          agentIdFilter={logAgentId}
          onAgentIdFilterChange={setLogAgentId}
          onClose={() => setLogsOpen(false)}
          onClear={() => void clearLogs()}
        />
        <Composer
          value={input}
          onChange={setInput}
          onSubmit={() => void send()}
          busy={busy}
          attachments={pendingAttachments}
          onAttachFiles={(files) => void attachFiles(files)}
          onPasteEmptyClipboard={() => void pasteEmptyClipboard()}
          onRemoveAttachment={removeAttachment}
          attaching={attaching}
          accessory={
            <RuntimeLogToggle open={logsOpen} errorCount={errorCount} onToggle={() => setLogsOpen((v) => !v)} />
          }
          placeholder="作りたい物や質問を入力（⌘V でスクショ貼付・ドラッグ＆ドロップでファイル共有も可）"
        />
      </div>
      {lightboxImage && (
        <ImageLightbox
          src={lightboxImage.src}
          name={lightboxImage.name}
          onClose={() => setLightboxImage(null)}
        />
      )}
    </section>
  );
}

function MessageAttachments({
  api,
  attachments,
  previewCache,
  onCachePreview,
  onOpenImage,
}: {
  api: KantokuApi;
  attachments: ParsedAttachment[];
  previewCache: Record<string, string>;
  onCachePreview: (path: string, src: string) => void;
  onOpenImage: (src: string, name: string) => void;
}) {
  useEffect(() => {
    let cancelled = false;
    for (const att of attachments) {
      if (!att.isImage || previewCache[att.path]) continue;
      api
        .readAttachmentDataUrl(att.path)
        .then((url) => {
          if (!cancelled && url) onCachePreview(att.path, url);
        })
        .catch(() => {
          /* fallback chip will stay visible */
        });
    }
    return () => {
      cancelled = true;
    };
  }, [api, attachments, previewCache, onCachePreview]);

  return (
    <div className="msg-attachments" data-testid="message-attachments">
      {attachments.map((att, i) => {
        const src = att.isImage ? previewCache[att.path] : undefined;
        if (att.isImage && src) {
          return (
            <button
              key={`${att.path}-${i}`}
              type="button"
              className="msg-att-img-btn"
              onClick={() => onOpenImage(src, att.name)}
              title={`${att.name} を拡大表示`}
              data-testid="message-attachment-image"
            >
              <img src={src} alt={att.name} className="msg-att-img" />
              <span className="msg-att-caption truncate">
                {att.name} ({att.sizeLabel})
              </span>
            </button>
          );
        }
        return (
          <div key={`${att.path}-${i}`} className="msg-att-file" title={att.path} data-testid="message-attachment-file">
            {att.isImage ? <ImageIcon size={14} aria-hidden="true" /> : <FileText size={14} aria-hidden="true" />}
            <span className="truncate">{att.name}</span>
            <span className="msg-att-size">{att.sizeLabel}</span>
          </div>
        );
      })}
    </div>
  );
}

function ImageLightbox({ src, name, onClose }: { src: string; name: string; onClose: () => void }) {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  return createPortal(
    <div
      className="modal-backdrop image-lightbox-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label={`画像プレビュー: ${name}`}
      data-testid="image-lightbox"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="image-lightbox-panel">
        <header className="image-lightbox-head">
          <span className="truncate">{name}</span>
          <button type="button" className="icon-btn" aria-label="閉じる" onClick={onClose}>
            <X size={16} aria-hidden="true" />
          </button>
        </header>
        <div className="image-lightbox-body">
          <img src={src} alt={name} />
        </div>
      </div>
    </div>,
    document.body,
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

/** Progress / course-correction messages folded into one quiet row that opens a readable modal. */
function ActivityLog({ messages }: { messages: Message[] }) {
  const [open, setOpen] = useState(false);
  const last = messages[messages.length - 1];
  const corrections = messages.filter((m) => m.kind === "course_correction").length;
  return (
    <li className="activity-log" data-testid="activity-log">
      <button
        type="button"
        className="activity-toggle"
        aria-haspopup="dialog"
        aria-expanded={open}
        onClick={() => setOpen(true)}
      >
        <ScrollText size={13} className="activity-toggle-icon" aria-hidden="true" />
        <span className="activity-count">作業ログ {messages.length} 件</span>
        {corrections > 0 && (
          <span className="note-badge correction">
            <Compass size={11} aria-hidden="true" /> 軌道修正 {corrections}
          </span>
        )}
        <span className="activity-last truncate">{activityPreviewLine(last)}</span>
        <span className="activity-open-hint">
          開く <Maximize2 size={11} aria-hidden="true" />
        </span>
      </button>
      <ActivityLogModal open={open} messages={messages} onClose={() => setOpen(false)} />
    </li>
  );
}

/** Merge runtime log entries by id (oldest first, capped like the backend). */
function mergeLogs(a: RuntimeLogEntry[], b: RuntimeLogEntry[]): RuntimeLogEntry[] {
  const byId = new Map<number, RuntimeLogEntry>();
  for (const e of [...a, ...b]) byId.set(e.id, e);
  const merged = [...byId.values()].sort((x, y) => x.id - y.id);
  return merged.length > RUNTIME_LOG_CAPACITY ? merged.slice(merged.length - RUNTIME_LOG_CAPACITY) : merged;
}

function findLastIndex<T>(arr: T[], pred: (v: T) => boolean): number {
  for (let i = arr.length - 1; i >= 0; i -= 1) if (pred(arr[i])) return i;
  return -1;
}
