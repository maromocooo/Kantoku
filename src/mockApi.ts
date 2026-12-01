/**
 * In-memory stand-in for the Tauri IPC layer. Used when the UI is opened in
 * a plain browser (`npm run dev` outside Tauri) and by the UI tests. It keeps
 * the same contract as the Rust commands closely enough that every screen
 * works: projects, sessions, overseer chat (plans, cross-project Q&A with
 * citations), a simulated autonomous run with progress events, memory,
 * Daihon snapshots, the context graph and settings.
 */
import type {
  ActiveAgent,
  AttachmentRef,
  CapabilityItem,
  ChatResponse,
  Citation,
  ClarificationAnswerInput,
  ContextGraph,
  DaemonStatus,
  DaihonSnapshot,
  Decision,
  ExecutionStrategy,
  FinalReport,
  GlossaryTerm,
  GraphEdge,
  GraphFilter,
  GraphNode,
  KantokuApi,
  KantokuSettings,
  Message,
  OrchestratorEvent,
  PartState,
  PendingQuestion,
  Plan,
  PlanDetails,
  PlanStep,
  Project,
  ScenarioState,
  SearchHit,
  Session,
  SettingsPatch,
  SettingsView,
  WorkerKind,
  WorkerRun,
  RuntimeLogEntry,
  RuntimeLogLevel,
} from "./api";
import { RUNTIME_LOG_CAPACITY } from "./api";
import { appendAttachmentBlock, isImageMime } from "./components/attachmentFormat";
import { BUILTIN_MODEL_CATALOG } from "./components/ModelSelect";

export interface MockOptions {
  /** Delay between simulated autonomous-run events (ms). */
  stepDelayMs?: number;
  /** Start without any data (first launch). */
  empty?: boolean;
}

export interface MockData {
  projects: Project[];
  sessions: Session[];
  messages: Message[];
  plans: Plan[];
  decisions: Decision[];
  terms: GlossaryTerm[];
  scenarios: Record<string, ScenarioState[]>;
  workerRuns: WorkerRun[];
  pendingQuestions?: PendingQuestion[];
  settings: KantokuSettings;
}

const NOW = "2026-11-27T09:00:00Z";

let counter = 0;
function uid(prefix: string): string {
  counter += 1;
  return `${prefix}-${Date.now().toString(36)}-${counter}`;
}

function iso(): string {
  return new Date().toISOString();
}

export function defaultSettings(): KantokuSettings {
  return {
    brain: {
      provider: "cli",
      cli_kind: "claude",
      cli_binary: "claude",
      cli_model: "claude-opus-5-5",
      cli_effort: "high",
      cli_permission_mode: "plan",
      cli_extra_args: [],
      cli_timeout_secs: 600,
      anthropic_api_key: null,
      anthropic_model: "claude-opus-5-5",
      anthropic_base_url: "https://api.anthropic.com",
      openai_api_key: null,
      openai_model: "gpt-6.1-sol",
      openai_base_url: "https://api.openai.com",
      api_effort: "high",
      api_timeout_secs: 600,
      fallback_to_deterministic: true,
      diagnosis_model: null,
      judge_model: null,
    },
    workers: {
      claude_binary: "claude",
      claude_model: "claude-opus-5-5",
      claude_effort: "high",
      codex_binary: "codex",
      codex_model: null,
      codex_effort: null,
      agy_binary: "agy",
      agy_model: null,
      agy_effort: null,
      default_implementer: "agy",
      enabled: ["claude", "codex", "agy"],
      timeout_secs: 1800,
    },
    execution_mode: "in_app",
    daihon_binary: "daihon",
    daihon_watch_after_plan: false,
    daihon_auto_sync: true,
    max_course_corrections: 2,
    verify_timeout_secs: 600,
    parallel_parts_mode: true,
    max_parallel_workers: 3,
    require_part_approval: false,
    clarify_before_plan: true,
    notify: {
      enabled: false,
      ntfy_url: "https://ntfy.sh",
      topic: null,
      reply_topic: null,
      token: null,
      on_question: true,
      on_part_review: true,
      on_daihon_pass: true,
    },
    current_project_id: null,
  };
}

function check(
  id: string,
  state: "pending" | "passed" | "failed",
  description: string,
  reason: string | null = null,
) {
  return { id, mode: "auto" as const, state, description, reason };
}

/** Demo data: two projects with decisions, terms and Daihon scenarios. */
export function demoData(): MockData {
  const projects: Project[] = [
    {
      id: "p-kantoku",
      name: "kantoku",
      root_path: "/Users/demo/kantoku",
      description: "俯瞰エージェントによる自律開発デスクトップアプリ",
      created_at: NOW,
      updated_at: NOW,
    },
    {
      id: "p-daihon",
      name: "daihon",
      root_path: "/Users/demo/daihon",
      description: "シナリオ駆動の開発ハーネス",
      created_at: NOW,
      updated_at: NOW,
    },
  ];
  const decisions: Decision[] = [
    {
      id: "d-sqlite",
      project_id: "p-kantoku",
      session_id: null,
      title: "記憶はローカル SQLite に保存する",
      conclusion: "対話・設計判断・用語は rusqlite でローカル DB に永続化する。",
      rationale: "オフラインでも使え、プロジェクト横断検索を高速に行えるため。",
      tradeoffs: "複数端末での同期はできない。",
      source_ref: "scenario:kantoku-overseer-e2e-dev-persistent-memory",
      created_at: NOW,
    },
    {
      id: "d-graph",
      project_id: "p-kantoku",
      session_id: null,
      title: "グラフ描画は自前の SVG で行う",
      conclusion: "外部グラフライブラリに頼らず、力学レイアウトの SVG ビューを自作する。",
      rationale: "依存を減らし、テストで検証しやすくするため。",
      tradeoffs: "大規模グラフ（数千ノード）では性能に限界がある。",
      source_ref: "decision:d-sqlite",
      created_at: NOW,
    },
    {
      id: "d-togaki",
      project_id: "p-daihon",
      session_id: null,
      title: "ト書きは親シナリオ通過後に検証する",
      conclusion: "ト書き（Togaki）は親シナリオが PASS するまで「親待ち」として扱う。",
      rationale: "枝葉の条件より本筋の開通を優先し、ドリフトを防ぐため。",
      tradeoffs: "親が長く止まるとト書きの検証が遅れる。",
      source_ref: null,
      created_at: NOW,
    },
  ];
  const terms: GlossaryTerm[] = [
    {
      id: "t-togaki",
      project_id: "p-daihon",
      session_id: null,
      term: "ト書き",
      meaning: "親シナリオに紐づく枝葉の条件や派生ユースケース。",
      context: "台本のト書きになぞらえ、本筋（親シナリオ）を補う注記として導入された。",
      source_ref: "decision:d-togaki",
      created_at: NOW,
      updated_at: NOW,
    },
    {
      id: "t-drift",
      project_id: "p-daihon",
      session_id: null,
      term: "DRIFT",
      meaning: "同じステップで停止が続き、開発が本筋から逸れている状態の警告。",
      context: "開発役エージェントが単体部品に没頭して P0 シナリオが進まない問題への対策。",
      source_ref: null,
      created_at: NOW,
      updated_at: NOW,
    },
    {
      id: "t-overseer",
      project_id: "p-kantoku",
      session_id: null,
      term: "俯瞰エージェント",
      meaning: "ユーザーの唯一の対話窓口。プランを立て作業エージェントへ振り分ける。",
      context: "コピペ仲介をなくすため、全体文脈を保持する単一の窓口として設計された。",
      source_ref: "scenario:kantoku-overseer-e2e-dev",
      created_at: NOW,
      updated_at: NOW,
    },
  ];
  const scenarios: Record<string, ScenarioState[]> = {
    "p-kantoku": [
      {
        id: "kantoku-overseer-e2e-dev",
        title: "俯瞰エージェントに要望を伝え自律開発から完成報告まで完走できる",
        kind: "scenario",
        parent: null,
        blocked_by_parent: null,
        priority: "P0",
        status: "failed",
        summary: "要望 → プラン → 自律開発 → 完了報告までを 1 つの窓口で完走する。",
        tags: ["e2e"],
        path: "scenarios/01-kantoku-overseer-e2e-dev.md",
        passed_steps: 1,
        total_steps: 5,
        stopped_step: 2,
        failed_check: "s2-c1",
        drift: {
          scenario_id: "kantoku-overseer-e2e-dev",
          is_drifting: true,
          consecutive_same_stop: 3,
          code_changes_without_progress: 2,
          stopped_step: 2,
          stopped_check: "s2-c1",
          reason: "同じ停止箇所が 3 回続いています",
        },
        last_checked_at: NOW,
        last_checked_by: "codex",
        steps: [
          {
            number: 1,
            title: "macOS アプリ起動と俯瞰エージェントとのプランニング",
            status: "passed",
            failed_check: null,
            checks: [check("s1-c1", "passed", "チャット入力から俯瞰エージェントへ送受信できる")],
          },
          {
            number: 2,
            title: "作業エージェントへの自動タスク振り分けと実行",
            status: "failed",
            failed_check: "s2-c1",
            checks: [
              check("s2-c1", "failed", "タスク内容に応じて作業エージェントを自動選定できる", "選定ログがない"),
              check("s2-c2", "pending", "各作業エージェントの CLI を自動起動し結果を回収できる"),
            ],
          },
          {
            number: 3,
            title: "コピペ仲介なしでの自動継続と全体文脈の保持",
            status: "pending",
            failed_check: null,
            checks: [check("s3-c1", "pending", "2 ステップ以上を連続実行できる")],
          },
        ],
      },
      {
        id: "kantoku-overseer-e2e-dev-context-graph",
        title: "コンテキストグラフで閲覧・探索できる",
        kind: "togaki",
        parent: "kantoku-overseer-e2e-dev",
        blocked_by_parent: "kantoku-overseer-e2e-dev",
        priority: "P1",
        status: "pending",
        summary: "プロジェクト・設計決定・用語・Daihon シナリオの関連を可視化する。",
        tags: ["ui"],
        path: "scenarios/04-kantoku-overseer-e2e-dev-context-graph.md",
        passed_steps: 0,
        total_steps: 3,
        stopped_step: null,
        failed_check: null,
        drift: null,
        last_checked_at: null,
        last_checked_by: null,
        steps: [
          {
            number: 1,
            title: "グラフデータ構築",
            status: "pending",
            failed_check: null,
            checks: [check("s1-c1", "pending", "4 種別のノードとエッジを構築できる")],
          },
        ],
      },
    ],
    "p-daihon": [
      {
        id: "daihon-watch-loop",
        title: "見張り役がシナリオを検証し停止箇所を報告できる",
        kind: "scenario",
        parent: null,
        blocked_by_parent: null,
        priority: "P0",
        status: "passed",
        summary: "別エージェントがシナリオの [auto] チェックを検証する。",
        tags: [],
        path: "scenarios/01-watch.md",
        passed_steps: 2,
        total_steps: 2,
        stopped_step: null,
        failed_check: null,
        drift: null,
        last_checked_at: NOW,
        last_checked_by: "claude",
        steps: [
          {
            number: 1,
            title: "watch 実行",
            status: "passed",
            failed_check: null,
            checks: [check("s1-c1", "passed", "見張りが完走する")],
          },
          {
            number: 2,
            title: "停止箇所の報告",
            status: "passed",
            failed_check: null,
            checks: [check("s2-c1", "passed", "NEXT_TASK.md に停止箇所が書かれる")],
          },
        ],
      },
    ],
  };
  const workerRuns: WorkerRun[] = [
    {
      id: "wr-1",
      project_id: "p-kantoku",
      plan_step_id: null,
      agent: "claude",
      prompt: "チャット UI を実装する",
      status: "succeeded",
      exit_code: 0,
      output_summary: "ChatView を実装し 5 件のテストが通過",
      started_at: NOW,
      finished_at: NOW,
      changed_files: [
        { path: "src/ChatView.tsx", change: "added" },
        { path: "src/styles.css", change: "modified" },
      ],
      duration_ms: 84_000,
      routing_reason: "UI 実装は claude が得意",
      attempt: 1,
    },
  ];
  return {
    projects,
    sessions: [],
    messages: [],
    plans: [],
    decisions,
    terms,
    scenarios,
    workerRuns,
    settings: { ...defaultSettings(), current_project_id: "p-kantoku" },
  };
}

function emptyData(): MockData {
  return {
    projects: [],
    sessions: [],
    messages: [],
    plans: [],
    decisions: [],
    terms: [],
    scenarios: {},
    workerRuns: [],
    settings: defaultSettings(),
  };
}

// ---------------------------------------------------------------------------
// Graph construction (mirrors src-tauri/src/graph)
// ---------------------------------------------------------------------------

export function buildMockGraph(data: MockData): ContextGraph {
  const nodes = new Map<string, GraphNode>();
  const edges = new Map<string, GraphEdge>();
  const name = (pid: string) => data.projects.find((p) => p.id === pid)?.name ?? pid;
  const addEdge = (source: string, target: string, kind: GraphEdge["kind"], origin: GraphEdge["origin"]) => {
    if (!nodes.has(source) || !nodes.has(target) || source === target) return;
    const id = `${kind}:${source}->${target}`;
    if (!edges.has(id)) edges.set(id, { id, source, target, kind, origin });
  };
  for (const p of data.projects) {
    nodes.set(`project:${p.id}`, {
      id: `project:${p.id}`,
      kind: "project",
      label: p.name,
      project_id: p.id,
      metadata: { name: p.name, root_path: p.root_path, description: p.description },
    });
  }
  for (const d of data.decisions) {
    nodes.set(`decision:${d.id}`, {
      id: `decision:${d.id}`,
      kind: "decision",
      label: d.title,
      project_id: d.project_id,
      metadata: {
        project_name: name(d.project_id),
        conclusion: d.conclusion,
        rationale: d.rationale,
        tradeoffs: d.tradeoffs,
        source_ref: d.source_ref,
        created_at: d.created_at,
      },
    });
  }
  for (const t of data.terms) {
    nodes.set(`term:${t.id}`, {
      id: `term:${t.id}`,
      kind: "term",
      label: t.term,
      project_id: t.project_id,
      metadata: {
        project_name: name(t.project_id),
        meaning: t.meaning,
        context: t.context,
        source_ref: t.source_ref,
        updated_at: t.updated_at,
      },
    });
  }
  for (const [pid, list] of Object.entries(data.scenarios)) {
    for (const s of list) {
      const stopped = s.steps.find((st) => st.number === s.stopped_step);
      const failed = stopped?.checks.find((c) => c.id === s.failed_check);
      nodes.set(`scenario:${pid}:${s.id}`, {
        id: `scenario:${pid}:${s.id}`,
        kind: "daihon_scenario",
        label: s.title,
        project_id: pid,
        metadata: {
          project_name: name(pid),
          scenario_id: s.id,
          is_togaki: s.kind === "togaki",
          parent: s.parent,
          blocked_by_parent: s.blocked_by_parent,
          status: s.status,
          priority: s.priority,
          passed_steps: s.passed_steps,
          total_steps: s.total_steps,
          stopped_step: s.stopped_step,
          stopped_step_title: stopped?.title ?? null,
          failed_check: s.failed_check,
          failed_check_text: failed?.description ?? null,
          is_drifting: s.drift?.is_drifting ?? false,
          consecutive_same_stop: s.drift?.consecutive_same_stop ?? 0,
          summary: s.summary,
        },
      });
    }
  }
  // structural edges
  for (const n of nodes.values()) {
    if (n.kind !== "project" && n.project_id) addEdge(n.id, `project:${n.project_id}`, "belongs_to", "structural");
  }
  for (const [pid, list] of Object.entries(data.scenarios)) {
    for (const s of list) {
      if (s.parent) addEdge(`scenario:${pid}:${s.parent}`, `scenario:${pid}:${s.id}`, "parent_of", "structural");
    }
  }
  // provenance edges
  const provenance = (from: string, ref: string | null, pid: string) => {
    if (!ref) return;
    const [kind, id] = ref.split(":");
    if (kind === "scenario") addEdge(from, `scenario:${pid}:${id}`, "informed_by", "explicit");
    if (kind === "decision") addEdge(from, `decision:${id}`, "derived_from", "explicit");
  };
  for (const d of data.decisions) provenance(`decision:${d.id}`, d.source_ref, d.project_id);
  for (const t of data.terms) provenance(`term:${t.id}`, t.source_ref, t.project_id);
  // text references to terms (cross-project)
  for (const t of data.terms) {
    for (const n of nodes.values()) {
      if (n.kind === "term" || n.kind === "project") continue;
      const text = [n.label, ...Object.values(n.metadata).filter((v) => typeof v === "string")].join(" ");
      if (text.includes(t.term)) addEdge(n.id, `term:${t.id}`, "references", "inferred");
    }
  }
  return { nodes: [...nodes.values()], edges: [...edges.values()] };
}

export function applyGraphFilter(g: ContextGraph, f: GraphFilter | null | undefined): ContextGraph {
  if (!f) return g;
  const kw = f.keyword?.trim().toLowerCase();
  const keep = new Set(
    g.nodes
      .filter((n) => !f.kinds || f.kinds.includes(n.kind))
      .filter((n) => !f.project_ids || (n.project_id !== null && f.project_ids.includes(n.project_id)))
      .filter((n) => !kw || n.label.toLowerCase().includes(kw))
      .map((n) => n.id),
  );
  if (f.include_neighbors) {
    for (const e of g.edges) {
      if (keep.has(e.source)) keep.add(e.target);
      else if (keep.has(e.target)) keep.add(e.source);
    }
  }
  return {
    nodes: g.nodes.filter((n) => keep.has(n.id)),
    edges: g.edges.filter((e) => keep.has(e.source) && keep.has(e.target)),
  };
}

// ---------------------------------------------------------------------------
// Overseer behaviour (simplified deterministic brain)
// ---------------------------------------------------------------------------

function routeWorker(title: string): { worker: WorkerKind; reason: string } {
  if (/テスト|検証|リファクタ/.test(title)) return { worker: "codex", reason: "テストと厳密な修正は codex が得意" };
  if (/調査|ドキュメント|README/.test(title)) return { worker: "agy", reason: "調査・文書化は agy に任せる" };
  return { worker: "claude", reason: "設計を伴う実装は claude が得意" };
}

function makePlan(projectId: string, sessionId: string, request: string, settings?: KantokuSettings): Plan {
  const id = uid("plan");
  const specs = [
    {
      key: "foundation",
      title: "要件と構成を整理し雛形を作る",
      wave: 0,
      deps: [] as string[],
      criteria: ["各パーツ間のインターフェースと配置が決まっている"],
      verify: ["npm run build"],
    },
    {
      key: "core-impl",
      title: "中核機能を実装する",
      wave: 1,
      deps: ["foundation"],
      criteria: ["コア処理が仕様どおり動作し単体テストが通る"],
      verify: ["npm test"],
    },
    {
      key: "docs-guide",
      title: "README に使い方をまとめる",
      wave: 1,
      deps: ["foundation"],
      criteria: ["概要と起動手順が README に記載されている"],
      verify: [] as string[],
    },
    {
      key: "integration-tests",
      title: "テストを追加して検証する",
      wave: 2,
      deps: ["core-impl", "docs-guide"],
      criteria: ["結合テストとシナリオチェックが全件通過する"],
      verify: ["npm test"],
    },
  ];
  const steps: PlanStep[] = specs.map((sp, i) => {
    const r = routeWorker(sp.title);
    return {
      id: uid("step"),
      plan_id: id,
      position: i + 1,
      title: sp.title,
      status: "pending",
      assigned_agent: r.worker,
      routing_reason: r.reason,
      kind: null,
      instructions: null,
      expected_paths: [],
      result_summary: null,
      attempts: 0,
    };
  });
  const parts: PartState[] = specs.map((sp, i) => ({
    step_id: steps[i].id,
    part_key: sp.key,
    title: sp.title,
    wave: sp.wave,
    depends_on: sp.deps,
    acceptance_criteria: sp.criteria,
    verification_commands: sp.verify,
    status: "pending",
    assigned_agent: steps[i].assigned_agent,
    worktree_path: null,
    branch_name: null,
    attempts: 0,
    summary: null,
    changed_files: [],
    verification_results: [],
    review_feedback: null,
    error: null,
    started_at: null,
    finished_at: null,
  }));
  const parallel = settings?.parallel_parts_mode ?? true;
  const goal = request.replace(/[。！!？?]+$/, "").slice(0, 60);
  return {
    id,
    project_id: projectId,
    session_id: sessionId,
    goal,
    status: "planning",
    request,
    summary: `「${goal}」を ${steps.length} パーツで実装します。`,
    approach: "小さく動くパーツに分割して並列に開発・単体検証し、すべて統合後にシナリオテストで確かめます。",
    details_json: JSON.stringify({
      verification_commands: ["npm test", "npm run build"],
      usage_commands: ["npm start"],
      command_purposes: { "npm test": "追加したユニットテストがすべて通ることを確かめる" },
      deliverable: goal,
      execution_strategy: parallel ? "parallel_parts" : "sequential",
      max_parallel_workers: settings?.max_parallel_workers ?? 3,
      require_part_approval: settings?.require_part_approval ?? false,
      parts,
    }),
    steps,
    created_at: iso(),
    updated_at: iso(),
  };
}

function isQuestion(text: string): boolean {
  return /どういう意味|って何|とは[？?]|意味だっけ|教えて/.test(text);
}

function isDevRequest(text: string): boolean {
  return /欲しい|作って|作りたい|実装して|ほしい/.test(text);
}

function isApproval(text: string): boolean {
  return /^(承認|OK|ok|お願いします|進めて)/.test(text.trim());
}

// ---------------------------------------------------------------------------
// The mock API
// ---------------------------------------------------------------------------

export function createMockApi(options: MockOptions = {}, seed?: MockData): KantokuApi & { data: MockData } {
  const data: MockData = seed ?? (options.empty ? emptyData() : demoData());
  const delay = options.stepDelayMs ?? 700;
  const listeners = new Set<(e: OrchestratorEvent) => void>();
  const emit = (e: OrchestratorEvent) => listeners.forEach((l) => l(e));
  const later = (ms: number) => new Promise<void>((r) => setTimeout(r, ms));
  const clone = <T,>(v: T): T => JSON.parse(JSON.stringify(v)) as T;
  // Mirror of the backend's runtime-log ring buffer (`get_runtime_logs`).
  const runtimeLogs: RuntimeLogEntry[] = [];
  let runtimeLogId = 0;
  const activeRuns = new Set<string>();
  const attachmentDataUrls = new Map<string, string>();
  const daemonState = { installed: false, running: false, pid: null as number | null };
  const daemonStatus = (): DaemonStatus => ({
    execution_mode: data.settings.execution_mode ?? "in_app",
    supported: true,
    installed: daemonState.installed,
    running: daemonState.running,
    pid: daemonState.pid,
    socket_path: "/tmp/kantoku/state/kantokud.sock",
    plist_path: "/Users/demo/Library/LaunchAgents/com.kantoku.daemon.plist",
    log_path: "/tmp/kantoku/state/kantokud.log",
    binary_path: "/Applications/Kantoku.app/Contents/MacOS/kantoku",
    running_plans: daemonState.running ? [...activeRuns] : [],
    last_error: null,
  });
  const log = (level: RuntimeLogLevel, source: string, message: string, elapsed: number | null = null) => {
    runtimeLogId += 1;
    const entry: RuntimeLogEntry = { id: runtimeLogId, timestamp: iso(), level, source, message, elapsed_secs: elapsed };
    runtimeLogs.push(entry);
    while (runtimeLogs.length > RUNTIME_LOG_CAPACITY) runtimeLogs.shift();
    emit({ type: "runtime_log", entry: clone(entry) });
  };

  const project = (id: string) => {
    const p = data.projects.find((x) => x.id === id);
    if (!p) throw new Error(`プロジェクトが見つかりません: ${id}`);
    return p;
  };

  const ensureSession = (projectId: string, sessionId: string | null): Session => {
    const existing =
      (sessionId && data.sessions.find((s) => s.id === sessionId)) ||
      [...data.sessions].reverse().find((s) => s.project_id === projectId && !s.ended_at);
    if (existing) return existing;
    const s: Session = { id: uid("session"), project_id: projectId, title: null, started_at: iso(), ended_at: null };
    data.sessions.push(s);
    return s;
  };

  const post = (session: Session, role: string, kind: string, content: string): Message => {
    const m: Message = {
      id: uid("msg"),
      project_id: session.project_id,
      session_id: session.id,
      role,
      kind,
      content,
      created_at: iso(),
    };
    data.messages.push(m);
    if (!session.title && role === "user") session.title = content.slice(0, 24);
    return m;
  };

  /** Mirror of the backend's approval hook: register the plan in Daihon. */
  const syncToDaihon = (plan: Plan) => {
    const proj = project(plan.project_id);
    if (!data.settings.daihon_auto_sync || !proj.root_path) return;
    const details = JSON.parse(plan.details_json ?? "{}") as PlanDetails;
    if (details.daihon_scenario_id) return;
    const list = (data.scenarios[proj.id] ??= []);
    const initialized = list.length === 0;
    const parent = list.find((s) => s.kind !== "togaki") ?? null;
    const n = list.length + 1;
    const id = `kantoku-plan-${plan.id.replace(/[^a-z0-9]/gi, "").toLowerCase().slice(-8) || n}`;
    const path = `scenarios/${String(n).padStart(2, "0")}-${id}.md`;
    list.push({
      id,
      title: plan.goal,
      kind: parent ? "togaki" : "scenario",
      parent: parent?.id ?? null,
      blocked_by_parent: parent && parent.status !== "passed" ? parent.id : null,
      priority: parent ? "P1" : "P0",
      status: "pending",
      summary: plan.request ?? plan.goal,
      tags: ["kantoku-auto"],
      path,
      passed_steps: 0,
      total_steps: plan.steps.length,
      stopped_step: null,
      failed_check: null,
      drift: null,
      last_checked_at: null,
      last_checked_by: null,
      steps: plan.steps.map((s, i) => ({
        number: i + 1,
        title: s.title,
        status: "pending",
        failed_check: null,
        checks: [{ id: `s${i + 1}-c1`, mode: "auto", state: "pending", description: `『${s.title}』が完了している`, reason: null }],
      })),
    });
    plan.details_json = JSON.stringify({ ...details, daihon_scenario_id: id });
    const session = ensureSession(plan.project_id, plan.session_id ?? null);
    const what = parent ? `ト書き（親: \`${parent.id}\`）` : "本筋シナリオ";
    const m = post(session, "assistant", "progress", `Daihon 台本へ自動登録しました: \`${path}\`（${what}）`);
    emit({ type: "message_added", message: clone(m) });
    emit({ type: "daihon_synced", plan_id: plan.id, scenario_id: id, scenario_path: path, is_togaki: !!parent, initialized, created: true });
  };

  const touchPlan = (plan: Plan) => {
    plan.updated_at = iso();
    emit({ type: "plan_updated", plan: clone(plan) });
  };

  async function runPlan(plan: Plan) {
    activeRuns.add(plan.id);
    try {
      plan.status = "executing";
      touchPlan(plan);
      const session = ensureSession(plan.project_id, plan.session_id ?? null);
      for (const step of plan.steps) {
        if (step.status === "completed") continue;
        await later(delay);
      step.status = "running";
      step.attempts = (step.attempts ?? 0) + 1;
      emit({
        type: "step_started",
        plan_id: plan.id,
        step_id: step.id,
        position: step.position,
        title: step.title,
        worker: (step.assigned_agent ?? "claude") as WorkerKind,
        routing_reason: step.routing_reason ?? "",
        attempt: step.attempts,
      });
      log("info", `worker:${step.assigned_agent ?? "claude"}`, `作業エージェント ${step.assigned_agent ?? "claude"} 起動: Step ${step.position}/${plan.steps.length}「${step.title}」（試行 ${step.attempts}）`);
      touchPlan(plan);
      await later(delay);
      if (step.position === 2) {
        emit({
          type: "course_correction_issued",
          correction: {
            id: uid("cc"),
            plan_id: plan.id,
            step_id: step.id,
            step_position: step.position,
            attempt: 1,
            deviations: [
              { kind: "off_track_changes", detail: "想定外のファイル docs/notes.md を変更", files: ["docs/notes.md"], scenario_id: null },
            ],
            instruction: "docs/notes.md の変更を戻し、中核機能の実装に集中してください。",
            offending_files: ["docs/notes.md"],
            previous_worker: "claude",
            created_at: iso(),
          },
        });
        await later(delay);
      }
      step.status = "completed";
      step.result_summary = `${step.title} を完了`;
      log("info", `worker:${step.assigned_agent ?? "claude"}`, `作業エージェント ${step.assigned_agent ?? "claude"} 完了: exit Some(0)（${(delay / 1000).toFixed(1)}s）`, delay / 1000);
      const stepChanged = [{ path: `src/step${step.position}.ts`, change: "added" }];
      try {
        const d = JSON.parse(plan.details_json ?? "{}") as PlanDetails;
        const part = d.parts?.find((pt) => pt.step_id === step.id);
        if (part) {
          part.status = "merged";
          part.attempts = step.attempts ?? 1;
          part.summary = step.result_summary;
          part.changed_files = stepChanged;
          part.finished_at = iso();
          plan.details_json = JSON.stringify(d);
          emit({ type: "part_updated", plan_id: plan.id, part: clone(part) });
        }
      } catch {
        /* ignore */
      }
      data.workerRuns.push({
        id: uid("wr"),
        project_id: plan.project_id,
        plan_step_id: step.id,
        agent: step.assigned_agent ?? "claude",
        prompt: step.title,
        status: "succeeded",
        exit_code: 0,
        output_summary: step.result_summary,
        started_at: iso(),
        finished_at: iso(),
        changed_files: stepChanged,
        duration_ms: delay * 2,
        routing_reason: step.routing_reason,
        attempt: step.attempts,
      });
      emit({ type: "step_finished", plan_id: plan.id, step_id: step.id, position: step.position, summary: step.result_summary });
      touchPlan(plan);
    }
    plan.status = "verifying";
    touchPlan(plan);
    await later(delay);
    const results = ["npm test", "npm run build"].map((command) => ({
      command,
      purpose: command === "npm test" ? "テスト" : "ビルド",
      exit_code: 0,
      success: true,
      stdout_tail: "ok",
      stderr_tail: "",
      duration_ms: 1200,
    }));
    emit({ type: "verification_finished", plan_id: plan.id, results });
    const report: FinalReport = {
      plan_id: plan.id,
      status: "verified",
      goal: plan.goal,
      overview: `${plan.goal}が完成し、テストとビルドが通りました。`,
      deliverable: plan.goal,
      workdir: project(plan.project_id).root_path,
      verified_commands: results,
      failed_commands: [],
      skipped_commands: [],
      usage_commands: ["npm start"],
      usage_steps: ["依存を入れる: `npm install`", "起動する: `npm start`"],
      steps: plan.steps.map((s) => ({
        position: s.position,
        title: s.title,
        worker: s.assigned_agent,
        summary: s.result_summary ?? "",
        attempts: s.attempts ?? 1,
        changed_files: [],
      })),
      course_corrections: ["Step 2: 想定外のファイル変更を戻させました"],
      daihon_watch: null,
      markdown: `## ✅ 完了報告: ${plan.goal}`,
    };
    plan.status = "completed";
    const details = JSON.parse(plan.details_json ?? "{}");
    plan.details_json = JSON.stringify({ ...details, final_report: report });
    const m = post(session, "assistant", "report", report.markdown);
    emit({ type: "message_added", message: clone(m) });
      touchPlan(plan);
      emit({ type: "plan_completed", plan_id: plan.id, report });
    } finally {
      activeRuns.delete(plan.id);
    }
  }

  function answer(text: string): { body: string; qa: ChatResponse["qa"] } {
    const hits = search(text, 5).filter((h) => h.kind !== "message");
    if (!hits.length) {
      return {
        body: "該当する記録は見つかりませんでした。プロジェクト名や用語の表記を確認していただけますか？",
        qa: { found: false, answer: "", citations: [], projects: [], unknown_project: null },
      };
    }
    const top = hits[0];
    const citations: Citation[] = hits.slice(0, 3).map((h) => ({
      record_id: h.id,
      kind: h.kind,
      project_id: h.project_id,
      project_name: h.project_name,
      session_id: h.session_id,
      title: h.title,
      source_ref: h.source_ref,
      recorded_at: h.recorded_at,
    }));
    const body = [
      `**${top.title}**（${top.project_name} プロジェクト）`,
      "",
      `- 意味: ${top.body}`,
      top.context ? `- 背景: ${top.context}` : null,
      `- 出典: \`${top.source_ref}\``,
    ]
      .filter((x) => x !== null)
      .join("\n");
    return {
      body,
      qa: { found: true, answer: body, citations, projects: [...new Set(citations.map((c) => c.project_name))], unknown_project: null },
    };
  }

  function search(query: string, limit: number): SearchHit[] {
    const q = query.trim();
    if (!q) return [];
    const name = (pid: string) => data.projects.find((p) => p.id === pid)?.name ?? pid;
    const hits: SearchHit[] = [];
    const matches = (s: string | null) => {
      if (!s) return 0;
      if (q.includes(s) || s.includes(q)) return 2;
      const words = q.split(/[\s、。？?のってどういう意味だっけ]+/).filter((w) => w.length >= 2);
      return words.some((w) => s.includes(w)) ? 1 : 0;
    };
    for (const t of data.terms) {
      const score = matches(t.term) * 2 + matches(t.meaning);
      if (score > 0)
        hits.push({
          kind: "term",
          id: t.id,
          project_id: t.project_id,
          project_name: name(t.project_id),
          session_id: t.session_id,
          title: t.term,
          body: t.meaning,
          context: t.context,
          tradeoffs: null,
          source_ref: t.source_ref ?? `glossary:${t.id}`,
          score,
          matched_keywords: [t.term],
          recorded_at: t.updated_at,
        });
    }
    for (const d of data.decisions) {
      const score = matches(d.title) * 2 + matches(d.conclusion);
      if (score > 0)
        hits.push({
          kind: "decision",
          id: d.id,
          project_id: d.project_id,
          project_name: name(d.project_id),
          session_id: d.session_id,
          title: d.title,
          body: d.conclusion,
          context: d.rationale,
          tradeoffs: d.tradeoffs,
          source_ref: d.source_ref ?? `decisions:${d.id}`,
          score,
          matched_keywords: [],
          recorded_at: d.created_at,
        });
    }
    return hits.sort((a, b) => b.score - a.score).slice(0, limit);
  }

  const api: KantokuApi & { data: MockData } = {
    mode: "mock",
    data,
    async listProjects() {
      return clone(data.projects);
    },
    async createProject(name, rootPath, description = null) {
      if (!name.trim()) throw new Error("プロジェクト名を入力してください");
      const existing = data.projects.find((p) => p.name === name);
      if (existing) return clone(existing);
      const p: Project = { id: uid("p"), name, root_path: rootPath, description, created_at: iso(), updated_at: iso() };
      data.projects.push(p);
      return clone(p);
    },
    async selectProject(projectId) {
      const p = project(projectId);
      data.settings.current_project_id = p.id;
      return clone(p);
    },
    async listSessions(projectId) {
      return clone(data.sessions.filter((s) => s.project_id === projectId));
    },
    async createSession(projectId, title = null) {
      project(projectId);
      for (const s of data.sessions) if (s.project_id === projectId && !s.ended_at) s.ended_at = iso();
      const s: Session = { id: uid("session"), project_id: projectId, title, started_at: iso(), ended_at: null };
      data.sessions.push(s);
      return clone(s);
    },
    async getMessages(sessionId) {
      return clone(data.messages.filter((m) => m.session_id === sessionId));
    },
    async sendMessage(projectId, sessionId, content, attachments = null) {
      project(projectId);
      const fullContent =
        attachments && attachments.length > 0 ? appendAttachmentBlock(content, attachments) : content;
      const b = data.settings.brain;
      log("info", "orchestrator", "メッセージ受信: 俯瞰エージェントへ問い合わせます");
      if (b.provider === "cli") {
        log("info", `overseer/cli:${b.cli_kind}`, `CLI 起動: ${b.cli_binary} -p --model ${b.cli_model} --effort ${b.cli_effort}（タイムアウト: ${b.cli_timeout_secs}s）`);
        log("info", `overseer/cli:${b.cli_kind}`, "CLI 完了: exit 0（0.1s）", 0.1);
      }
      const session = ensureSession(projectId, sessionId);
      const pending = [...data.plans].reverse().find((p) => p.project_id === projectId && p.status === "planning");
      let intent = "chat";
      let kind = "chat";
      let body: string;
      let plan: Plan | null = null;
      let qa: ChatResponse["qa"] = null;
      const hasAtt = Boolean(attachments && attachments.length > 0);
      if (!hasAtt && isQuestion(content)) {
        intent = "memory_question";
        kind = "qa";
        ({ body, qa } = answer(content));
      } else if (!hasAtt && pending && isApproval(content)) {
        intent = "approve_plan";
        pending.status = "approved";
        syncToDaihon(pending);
        plan = pending;
        body = "プランを承認しました。作業エージェントへ順に振り分けて自律実行します。";
        void runPlan(pending);
      } else if (isDevRequest(content)) {
        intent = "dev_request";
        kind = "plan";
        if (pending) pending.status = "superseded";
        plan = makePlan(projectId, session.id, fullContent, data.settings);
        data.plans.push(plan);
        body = `## プラン案: ${plan.goal}\n\n${plan.summary}\n\n内容を確認し、よければ **承認して自律開発を開始** を押してください。`;
      } else if (hasAtt) {
        const names = (attachments ?? []).map((a) => a.name).join("、");
        body = `添付ファイル（${names}）を確認しました。この内容をもとに進めたい修正や要望があればお知らせください。`;
      } else {
        body = "俯瞰エージェントです。作りたい物を「〜が欲しい」と伝えてもらえれば、まずプランを一緒に整理します。";
      }
      const userMessage = post(session, "user", kind === "qa" ? "qa" : "chat", fullContent);
      const reply = post(session, "assistant", kind, body);
      return clone({
        session_id: session.id,
        intent,
        user_message: userMessage,
        reply,
        plan,
        qa,
        extracted_decisions: [],
        extracted_terms: [],
        notices: [],
        pending_question: null,
      });
    },
    async saveAttachment(projectId, input) {
      project(projectId);
      const id = uid("att");
      const name = input.name.trim() || "attachment.bin";
      const dataUrl = input.dataBase64?.startsWith("data:") ? input.dataBase64 : null;
      const inferredMime =
        input.mimeType?.trim() ||
        (dataUrl ? dataUrl.slice(5).split(";")[0] : "") ||
        (/\.(png)$/i.test(name)
          ? "image/png"
          : /\.(jpe?g)$/i.test(name)
            ? "image/jpeg"
            : /\.(webp)$/i.test(name)
              ? "image/webp"
              : /\.(gif)$/i.test(name)
                ? "image/gif"
                : "text/plain");
      const isImage = isImageMime(inferredMime);
      const path = `/tmp/kantoku/attachments/${projectId}/${id}-${name}`;
      const rawB64 = dataUrl ? (dataUrl.split(",")[1] ?? "") : (input.dataBase64 ?? "");
      const sizeBytes = rawB64 ? Math.max(1, Math.floor((rawB64.length * 3) / 4)) : 128;
      if (isImage) {
        attachmentDataUrls.set(path, dataUrl ?? `data:${inferredMime};base64,${rawB64}`);
      }
      const att: AttachmentRef = {
        id,
        name,
        path,
        mime_type: inferredMime,
        size_bytes: sizeBytes,
        is_image: isImage,
      };
      return clone(att);
    },
    async readAttachmentDataUrl(path) {
      const found = attachmentDataUrls.get(path);
      if (!found) throw new Error(`添付ファイルが見つかりません: ${path}`);
      return found;
    },
    async pasteClipboardAttachments() {
      return [];
    },
    async listPendingQuestions(projectId = null) {
      const list = data.pendingQuestions ?? [];
      return clone(list.filter((q) => !projectId || q.project_id === projectId));
    },
    async answerClarification(questionId, answers: ClarificationAnswerInput[], skip = false) {
      const list = (data.pendingQuestions ??= []);
      const idx = list.findIndex((q) => q.id === questionId);
      if (idx < 0) throw new Error(`未回答の質問が見つかりません: ${questionId}`);
      const [pq] = list.splice(idx, 1);
      const session = ensureSession(pq.project_id, pq.session_id);
      const summaryText = skip
        ? "お任せで進めてください（確認スキップ）"
        : answers.map((a, i) => `Q${i + 1}: ${a.answer}`).join(" / ");
      const userMessage = post(session, "user", "chat", summaryText);
      let plan: Plan | null = null;
      let replyBody = "回答を受け付けました。";
      if (pq.kind === "pre_plan") {
        if (!skip) {
          for (const a of answers) {
            const qItem = pq.questions.find((q) => q.id === a.question_id);
            data.decisions.push({
              id: uid("d"),
              project_id: pq.project_id,
              session_id: pq.session_id,
              title: (qItem?.question ?? a.question_id).slice(0, 60),
              conclusion: a.answer,
              rationale: "事前ヒアリングでの確認回答",
              tradeoffs: null,
              source_ref: `clarification:${pq.id}`,
              created_at: iso(),
            });
          }
        }
        plan = makePlan(pq.project_id, session.id, pq.original_request, data.settings);
        data.plans.push(plan);
        replyBody = `## プラン案: ${plan.goal}\n\n回答内容を設計判断として記憶し、プランを作成しました。`;
      } else if (pq.plan_id && pq.part_key) {
        const target = data.plans.find((p) => p.id === pq.plan_id);
        if (target) {
          const d = (target.details_json ? JSON.parse(target.details_json) : {}) as PlanDetails;
          const part = d.parts?.find((pt) => pt.part_key === pq.part_key);
          if (part) {
            part.status = "revising";
            part.pending_question_id = null;
            part.blocker_question = null;
            part.review_feedback = summaryText;
            target.details_json = JSON.stringify(d);
            emit({ type: "part_updated", plan_id: target.id, part: clone(part) });
            touchPlan(target);
          }
          plan = target;
        }
        replyBody = `パーツ \`${pq.part_key}\` の確認質問への回答を受け付け、作業を再開しました。`;
      }
      const reply = post(session, "assistant", pq.kind === "pre_plan" ? "plan" : "progress", replyBody);
      emit({ type: "message_added", message: clone(userMessage) });
      emit({ type: "message_added", message: clone(reply) });
      emit({ type: "question_resolved", question_id: pq.id, project_id: pq.project_id, answered_via: "ui" });
      return clone(plan);
    },
    async sendTestNotification() {
      const topic = data.settings.notify?.topic?.trim();
      if (!topic) {
        throw new Error("ntfy のトピック名を入力してください（または DAIHON_NTFY_TOPIC を設定してください）");
      }
      const url = data.settings.notify?.ntfy_url ?? "https://ntfy.sh";
      return `テスト通知を送信しました（${url}/${topic} ※モック実行）`;
    },
    async getActivePlan(projectId) {
      const p = [...data.plans].reverse().find((x) => x.project_id === projectId && x.status !== "superseded");
      return p ? clone(p) : null;
    },
    async listPlans(projectId) {
      return clone(data.plans.filter((p) => p.project_id === projectId));
    },
    async approvePlan(planId, autoRun) {
      const plan = data.plans.find((p) => p.id === planId);
      if (!plan) throw new Error(`プランが見つかりません: ${planId}`);
      plan.status = "approved";
      syncToDaihon(plan);
      touchPlan(plan);
      if (autoRun) void runPlan(plan);
      return clone(plan);
    },
    async runPlanAutonomous(planId) {
      const plan = data.plans.find((p) => p.id === planId);
      if (!plan) throw new Error(`プランが見つかりません: ${planId}`);
      if (activeRuns.has(planId)) return { plan_id: planId, started: false, message: "このプランは既に実行中です" };
      if (data.settings.execution_mode === "daemon" && !daemonState.running) {
        daemonState.running = true;
        daemonState.pid = 42420;
      }
      void runPlan(plan);
      return {
        plan_id: planId,
        started: true,
        message:
          data.settings.execution_mode === "daemon"
            ? "バックグラウンドデーモンで自律実行を開始しました"
            : "自律実行を開始しました",
      };
    },
    async getPlanRunState(planId) {
      const plan = data.plans.find((p) => p.id === planId);
      if (!plan) throw new Error(`プランが見つかりません: ${planId}`);
      const running = activeRuns.has(planId);
      const resumable = ["approved", "executing", "verifying", "failed", "needs_attention"].includes(plan.status);
      return {
        plan_id: plan.id,
        status: plan.status,
        running,
        runner_mode: running ? (data.settings.execution_mode === "daemon" ? "daemon" : "in_app") : "idle",
        can_resume: !running && resumable,
        completed_steps: plan.steps.filter((s) => s.status === "completed").length,
        total_steps: plan.steps.length,
      };
    },
    async getWorkerRuns(projectId, planId = null) {
      const stepIds = planId ? new Set(data.plans.find((p) => p.id === planId)?.steps.map((s) => s.id)) : null;
      return clone(
        data.workerRuns.filter((r) => r.project_id === projectId && (!stepIds || (r.plan_step_id && stepIds.has(r.plan_step_id)))),
      );
    },
    async getOverseerContext(planId) {
      const plan = data.plans.find((p) => p.id === planId);
      if (!plan) throw new Error(`プランが見つかりません: ${planId}`);
      return {
        project_id: plan.project_id,
        project_name: project(plan.project_id).name,
        plan_id: plan.id,
        plan_status: plan.status,
        original_request: plan.request ?? plan.goal,
      };
    },
    async updatePlanOptions(planId, executionStrategy = null, maxParallelWorkers = null, requirePartApproval = null) {
      const plan = data.plans.find((p) => p.id === planId);
      if (!plan) throw new Error(`プランが見つかりません: ${planId}`);
      const d = (plan.details_json ? JSON.parse(plan.details_json) : {}) as PlanDetails;
      if (executionStrategy) d.execution_strategy = executionStrategy as ExecutionStrategy;
      if (typeof maxParallelWorkers === "number") {
        d.max_parallel_workers = Math.max(1, Math.min(16, maxParallelWorkers));
      }
      if (typeof requirePartApproval === "boolean") d.require_part_approval = requirePartApproval;
      if (d.execution_strategy === "parallel_parts" && (!d.parts || d.parts.length === 0)) {
        d.parts = plan.steps.map((s, i) => ({
          step_id: s.id,
          part_key: `part-${i + 1}`,
          title: s.title,
          wave: i === 0 ? 0 : 1,
          depends_on: i === 0 ? [] : ["part-1"],
          acceptance_criteria: [],
          verification_commands: [],
          status: "pending",
          assigned_agent: s.assigned_agent,
          worktree_path: null,
          branch_name: null,
          attempts: 0,
          summary: null,
          changed_files: [],
          verification_results: [],
          review_feedback: null,
          error: null,
          started_at: null,
          finished_at: null,
        }));
      }
      plan.details_json = JSON.stringify(d);
      touchPlan(plan);
      return clone(plan);
    },
    async updatePlanCapabilities(planId, capabilities: CapabilityItem[]) {
      const plan = data.plans.find((p) => p.id === planId);
      if (!plan) throw new Error(`プランが見つかりません: ${planId}`);
      const d = (plan.details_json ? JSON.parse(plan.details_json) : {}) as PlanDetails;
      d.capabilities = clone(capabilities);
      plan.details_json = JSON.stringify(d);
      touchPlan(plan);
      return clone(plan);
    },
    async markManualCapability(planId, daihonCheckId, passed, reason = null) {
      const plan = data.plans.find((p) => p.id === planId);
      if (!plan) throw new Error(`プランが見つかりません: ${planId}`);
      const d = (plan.details_json ? JSON.parse(plan.details_json) : {}) as PlanDetails;
      const cap = d.capabilities?.find((c) => c.daihon_check_id === daihonCheckId);
      if (!cap) throw new Error(`項目が見つかりません: ${daihonCheckId}`);
      if (passed) {
        cap.status = "passed";
        cap.verify_pending_since = null;
        cap.needs_reverify = false;
        cap.last_verified_at = iso();
        cap.latest_note = null;
      } else {
        cap.status = "stuck";
        cap.verify_pending_since = null;
        cap.latest_note = reason?.trim() || "手動確認で NG が記録されました";
      }
      plan.details_json = JSON.stringify(d);
      touchPlan(plan);
      return clone(plan);
    },
    async generateManualGuide(planId, daihonCheckId) {
      const plan = data.plans.find((p) => p.id === planId);
      if (!plan) throw new Error(`プランが見つかりません: ${planId}`);
      const d = (plan.details_json ? JSON.parse(plan.details_json) : {}) as PlanDetails;
      const cap = d.capabilities?.find((c) => c.daihon_check_id === daihonCheckId);
      if (!cap) throw new Error(`項目が見つかりません: ${daihonCheckId}`);
      cap.manual_commands = d.usage_commands?.length ? [...d.usage_commands] : ["cargo install --path ."];
      cap.manual_steps = [
        "最新の成果物をビルド・起動します。",
        `実機で「${cap.title}」の操作を試します。`,
        "画面出力・ログに異常がなく期待どおりに動けば「確認OK」を押してください。",
      ];
      plan.details_json = JSON.stringify(d);
      touchPlan(plan);
      return clone(plan);
    },
    async approvePart(planId, partKey) {
      const plan = data.plans.find((p) => p.id === planId);
      if (!plan) throw new Error(`プランが見つかりません: ${planId}`);
      const d = (plan.details_json ? JSON.parse(plan.details_json) : {}) as PlanDetails;
      const part = d.parts?.find((pt) => pt.part_key === partKey);
      if (!part) throw new Error(`パーツが見つかりません: ${partKey}`);
      part.status = "merged";
      part.review_feedback = null;
      part.finished_at = iso();
      plan.details_json = JSON.stringify(d);
      emit({ type: "part_updated", plan_id: plan.id, part: clone(part) });
      touchPlan(plan);
      return clone(plan);
    },
    async requestPartRevision(planId, partKey, feedback) {
      const plan = data.plans.find((p) => p.id === planId);
      if (!plan) throw new Error(`プランが見つかりません: ${planId}`);
      const d = (plan.details_json ? JSON.parse(plan.details_json) : {}) as PlanDetails;
      const part = d.parts?.find((pt) => pt.part_key === partKey);
      if (!part) throw new Error(`パーツが見つかりません: ${partKey}`);
      part.status = "revising";
      part.review_feedback = feedback;
      plan.details_json = JSON.stringify(d);
      emit({ type: "part_updated", plan_id: plan.id, part: clone(part) });
      touchPlan(plan);
      return clone(plan);
    },
    async getPartDiff(planId, partKey) {
      const plan = data.plans.find((p) => p.id === planId);
      if (!plan) return "";
      const d = (plan.details_json ? JSON.parse(plan.details_json) : {}) as PlanDetails;
      const part = d.parts?.find((pt) => pt.part_key === partKey);
      if (!part) return "";
      return `+++ new file: src/${part.part_key}.ts\n+export function ${part.part_key.replace(/-/g, "_")}() {\n+  return true;\n+}\n`;
    },
    async searchMemory(query, projectHint = null, limit = 20) {
      const hits = search(query, limit);
      if (!projectHint) return hits;
      return hits.sort((a, b) => Number(b.project_id === projectHint) - Number(a.project_id === projectHint));
    },
    async recordDecision(input) {
      project(input.project_id);
      const d: Decision = { id: uid("d"), created_at: iso(), ...input };
      data.decisions.push(d);
      return clone(d);
    },
    async recordTerm(input) {
      project(input.project_id);
      const existing = data.terms.find((t) => t.project_id === input.project_id && t.term === input.term);
      if (existing) {
        Object.assign(existing, input, { updated_at: iso() });
        return clone(existing);
      }
      const t: GlossaryTerm = { id: uid("t"), created_at: iso(), updated_at: iso(), ...input };
      data.terms.push(t);
      return clone(t);
    },
    async listDecisions(projectId = null) {
      return clone(data.decisions.filter((d) => !projectId || d.project_id === projectId));
    },
    async listTerms(projectId = null) {
      return clone(data.terms.filter((t) => !projectId || t.project_id === projectId));
    },
    async getDaihonSnapshot(projectRoot) {
      const p = data.projects.find((x) => x.root_path === projectRoot);
      const scenarios = (p && data.scenarios[p.id]) || [];
      const drifting = scenarios.filter((s) => s.drift?.is_drifting);
      const stopped = scenarios.find((s) => s.status === "failed");
      const snapshot: DaihonSnapshot = {
        project_root: projectRoot,
        source: "files",
        scenarios: clone(scenarios),
        next_task: stopped
          ? {
              scenario_id: stopped.id,
              scenario_title: stopped.title,
              priority: stopped.priority,
              stopped_step: stopped.stopped_step,
              stopped_step_title: stopped.steps.find((s) => s.number === stopped.stopped_step)?.title ?? null,
              failed_check_id: stopped.failed_check,
              failed_check_text: null,
              failed_reason: null,
              drift_detected: drifting.length > 0,
            }
          : null,
        latest_runs: [],
        drift_warnings: drifting.map((s) => ({
          scenario_id: s.id,
          title: s.title,
          priority: s.priority,
          stopped_step: s.drift?.stopped_step ?? null,
          stopped_check: s.drift?.stopped_check ?? null,
          failed_check_text: null,
          consecutive_same_stop: s.drift?.consecutive_same_stop ?? 0,
          code_changes_without_progress: s.drift?.code_changes_without_progress ?? 0,
          reason: s.drift?.reason ?? null,
        })),
        cli_error: null,
        captured_at: iso(),
      };
      return snapshot;
    },
    async runDaihonWatch(projectRoot, scenario = null) {
      await later(Math.min(delay, 300));
      return {
        completed: true,
        verdict: "passed",
        summary: `見張り${scenario ? `（${scenario}）` : ""}（${projectRoot}）: ブラウザプレビューのため模擬実行しました`,
        runner: "daihon-core",
        scenario,
        report: null,
        changes: [],
        started_at: iso(),
      };
    },
    async ensureDaihonWatch() {
      return false;
    },
    async markDaihonCheck(projectId, scenarioId, checkId, passed, reason = null) {
      const p = project(projectId);
      const scenarios = data.scenarios[projectId] || [];
      for (const sc of scenarios) {
        if (sc.id !== scenarioId) continue;
        for (const st of sc.steps) {
          for (const ch of st.checks) {
            if (ch.id === checkId) {
              ch.state = passed ? "passed" : "failed";
              ch.reason = passed ? null : reason?.trim() || "手動確認で NG";
            }
          }
        }
        const allChecks = sc.steps.flatMap((st) => st.checks);
        if (allChecks.some((c) => c.state === "failed")) sc.status = "failed";
        else if (allChecks.length > 0 && allChecks.every((c) => c.state === "passed")) sc.status = "passed";
      }
      return api.getDaihonSnapshot(p.root_path ?? "");
    },
    async getContextGraph(filter = null) {
      return applyGraphFilter(buildMockGraph(data), filter);
    },
    async getRuntimeLogs() {
      return clone(runtimeLogs);
    },
    async clearRuntimeLogs() {
      runtimeLogs.length = 0;
    },
    async getActiveAgents(): Promise<ActiveAgent[]> {
      return [];
    },
    async getSettings() {
      return view(data.settings);
    },
    async listAvailableModels() {
      return clone(BUILTIN_MODEL_CATALOG);
    },
    async getDaemonStatus() {
      return daemonStatus();
    },
    async installDaemon() {
      daemonState.installed = true;
      daemonState.running = true;
      daemonState.pid = 42420;
      return daemonStatus();
    },
    async uninstallDaemon() {
      daemonState.installed = false;
      daemonState.running = false;
      daemonState.pid = null;
      return daemonStatus();
    },
    async startDaemon() {
      daemonState.running = true;
      daemonState.pid = 42420;
      return daemonStatus();
    },
    async stopDaemon() {
      daemonState.running = false;
      daemonState.pid = null;
      return daemonStatus();
    },
    async updateSettings(patch: SettingsPatch) {
      const next = clone(data.settings) as unknown as Record<string, unknown>;
      for (const [k, v] of Object.entries(patch)) {
        if (v && typeof v === "object" && !Array.isArray(v)) {
          const cleaned = { ...(v as Record<string, unknown>) };
          for (const key of ["anthropic_api_key", "openai_api_key", "token"]) {
            if (cleaned[key] === MASK) delete cleaned[key];
          }
          next[k] = { ...(next[k] as Record<string, unknown>), ...cleaned };
        } else {
          next[k] = v;
        }
      }
      data.settings = next as unknown as KantokuSettings;
      return view(data.settings);
    },
    async onOrchestratorEvent(handler) {
      listeners.add(handler);
      return () => {
        listeners.delete(handler);
      };
    },
  };
  return api;
}

const MASK = "********";

function view(s: KantokuSettings): SettingsView {
  const masked = JSON.parse(JSON.stringify(s)) as KantokuSettings;
  if (masked.brain.anthropic_api_key) masked.brain.anthropic_api_key = MASK;
  if (masked.brain.openai_api_key) masked.brain.openai_api_key = MASK;
  if (masked.notify?.token) masked.notify.token = MASK;
  return {
    settings: masked,
    anthropic_key_source: s.brain.anthropic_api_key ? "settings" : "none",
    openai_key_source: s.brain.openai_api_key ? "settings" : "none",
    notify_topic_source: s.notify?.topic ? "settings" : "none",
    notify_token_source: s.notify?.token ? "settings" : "none",
  };
}
