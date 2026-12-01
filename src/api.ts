import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

// ---------------------------------------------------------------------------
// Types mirrored from the Rust IPC layer (src-tauri/src/commands.rs and the
// structs it serialises). Optional fields are ones the UI tolerates missing.
// ---------------------------------------------------------------------------

export interface Project {
  id: string;
  name: string;
  root_path: string | null;
  description: string | null;
  created_at?: string;
  updated_at?: string;
}

export interface Session {
  id: string;
  project_id: string;
  title: string | null;
  started_at: string;
  ended_at: string | null;
}

/** `chat`, `qa`, `plan`, `progress`, `course_correction` or `report`. */
export interface Message {
  id: string;
  project_id?: string;
  session_id: string;
  role: "user" | "assistant" | string;
  kind: string;
  content: string;
  created_at: string;
}

export interface AttachmentRef {
  id: string;
  name: string;
  path: string;
  mime_type: string;
  size_bytes: number;
  is_image: boolean;
}

export interface SaveAttachmentInput {
  name: string;
  mimeType?: string | null;
  dataBase64?: string | null;
  sourcePath?: string | null;
}

export type WorkerKind = "claude" | "codex" | "agy";

export interface PlanStep {
  id: string;
  plan_id?: string;
  position: number;
  title: string;
  status: string;
  assigned_agent: string | null;
  routing_reason: string | null;
  kind?: string | null;
  instructions?: string | null;
  expected_paths?: string[];
  result_summary?: string | null;
  attempts?: number;
  updated_at?: string;
}

export interface Plan {
  id: string;
  project_id: string;
  session_id?: string | null;
  goal: string;
  status: string;
  request?: string | null;
  summary?: string | null;
  approach: string | null;
  details_json?: string | null;
  steps: PlanStep[];
  created_at?: string;
  updated_at?: string;
}

export interface VerificationResult {
  command: string;
  purpose: string;
  exit_code: number | null;
  success: boolean;
  stdout_tail: string;
  stderr_tail: string;
  duration_ms: number;
}

export interface StepOutcome {
  position: number;
  title: string;
  worker: string | null;
  summary: string;
  attempts: number;
  changed_files: string[];
}

export interface FinalReport {
  plan_id: string;
  status: "verified" | "needs_attention" | "unverified" | string;
  goal: string;
  overview: string;
  deliverable: string | null;
  workdir: string | null;
  verified_commands: VerificationResult[];
  failed_commands: VerificationResult[];
  skipped_commands?: string[];
  usage_commands: string[];
  usage_steps: string[];
  steps: StepOutcome[];
  course_corrections: string[];
  daihon_watch: string | null;
  markdown: string;
}

export type ExecutionStrategy = "sequential" | "parallel_parts";

export type PartStatus =
  | "pending"
  | "running"
  | "verifying"
  | "review_pending"
  | "needs_input"
  | "approved"
  | "revising"
  | "merging"
  | "merged"
  | "failed";

export type CapabilityStatus = "unstarted" | "in_progress" | "verify_pending" | "passed" | "stuck";
export type CapabilityOrigin = "daihon" | "proposed";

export interface CapabilityItem {
  daihon_check_id: string;
  daihon_scenario_id?: string | null;
  title: string;
  mode: "auto" | "manual" | string;
  origin: CapabilityOrigin;
  status: CapabilityStatus;
  latest_note?: string | null;
  verify_pending_since?: string | null;
  verify_requested_at?: string | null;
  last_linked_merge_at?: string | null;
  last_verified_at?: string | null;
  needs_reverify?: boolean;
  /** Step-by-step human verification instructions for `mode === "manual"` checks. */
  manual_steps?: string[];
  /** Copy-pasteable commands to run when verifying a `mode === "manual"` check. */
  manual_commands?: string[];
}

export interface TaskProgressReport {
  id: string;
  part_key: string;
  part_title: string;
  worker: string | null;
  capability_ids: string[];
  /** Worker self-report (`KANTOKU_ACHIEVED:`) — distinct from Daihon verification. */
  achieved_self_report: string;
  decisions: string[];
  spec_changes: string[];
  created_at: string;
}

export interface PartState {
  step_id: string;
  part_key: string;
  title: string;
  wave: number;
  depends_on: string[];
  capability_ids?: string[];
  acceptance_criteria: string[];
  verification_commands: string[];
  status: PartStatus;
  assigned_agent: string | null;
  worktree_path: string | null;
  branch_name: string | null;
  attempts: number;
  summary: string | null;
  last_achieved?: string | null;
  last_decisions?: string[];
  last_spec_changes?: string[];
  changed_files: ChangedFile[];
  verification_results: VerificationResult[];
  review_feedback: string | null;
  pending_question_id?: string | null;
  blocker_question?: string | null;
  error: string | null;
  started_at: string | null;
  finished_at: string | null;
}

export interface ClarificationOption {
  label: string;
  recommended: boolean;
  detail?: string | null;
}

export interface ClarificationQuestion {
  id: string;
  question: string;
  why?: string | null;
  options: ClarificationOption[];
}

export type PendingQuestionKind = "pre_plan" | "execution_blocker";

export interface PendingQuestion {
  id: string;
  kind: PendingQuestionKind;
  project_id: string;
  session_id: string;
  plan_id?: string | null;
  part_key?: string | null;
  original_request: string;
  intro?: string | null;
  questions: ClarificationQuestion[];
  created_at: string;
  created_unix: number;
  status: "open" | "answered" | "skipped" | string;
  answers_summary?: string | null;
  answered_via?: "ui" | "chat" | "ntfy" | string | null;
}

export interface ClarificationAnswerInput {
  question_id: string;
  answer: string;
}

export interface PlanDetails {
  verification_commands?: string[];
  usage_commands?: string[];
  /** Command → what it is meant to check (one sentence). Missing in older plans. */
  command_purposes?: Record<string, string>;
  deliverable?: string | null;
  memory_references?: string[];
  brain?: string;
  final_report?: FinalReport | null;
  /** Existing unpassed Daihon scenario this plan continues (set at planning time). */
  target_scenario_id?: string | null;
  /** Daihon scenario / togaki this plan was registered as on approval. */
  daihon_scenario_id?: string | null;
  /** Execution strategy: classic sequential pipeline or parallel isolated parts. */
  execution_strategy?: ExecutionStrategy;
  /** Maximum worker agents running concurrently in parallel-parts mode. */
  max_parallel_workers?: number;
  /** Actual concurrency used at runtime (may be capped to 1 when worktree isolation is unavailable). */
  effective_parallel_workers?: number | null;
  /** Human-readable explanation when runtime concurrency had to fall back below max_parallel_workers. */
  parallel_fallback_reason?: string | null;
  /** Pause each part in `review_pending` after unit tests pass for user review. */
  require_part_approval?: boolean;
  /** Decomposed parts with live status, dependencies and per-part test results. */
  parts?: PartState[];
  /** User-observable "できること" capability checklist (Daihon source-of-truth). */
  capabilities?: CapabilityItem[];
  /** Per-part micro progress reports emitted on every merge. */
  progress_reports?: TaskProgressReport[];
  /** Explicit minor assumptions the overseer made while drafting the plan. */
  assumptions?: string[];
}

export type HitKind = "term" | "decision" | "project" | "message";

export interface Citation {
  record_id: string;
  kind: HitKind;
  project_id: string;
  project_name: string;
  session_id: string | null;
  title: string;
  source_ref: string;
  recorded_at: string;
}

export interface QaAnswer {
  found: boolean;
  answer: string;
  citations: Citation[];
  projects: string[];
  unknown_project: string | null;
}

export interface Decision {
  id: string;
  project_id: string;
  session_id: string | null;
  title: string;
  conclusion: string;
  rationale: string | null;
  tradeoffs: string | null;
  source_ref: string | null;
  created_at: string;
}

export interface GlossaryTerm {
  id: string;
  project_id: string;
  session_id: string | null;
  term: string;
  meaning: string;
  context: string | null;
  source_ref: string | null;
  created_at: string;
  updated_at: string;
}

export interface NewDecision {
  project_id: string;
  session_id: string | null;
  title: string;
  conclusion: string;
  rationale: string | null;
  tradeoffs: string | null;
  source_ref: string | null;
}

export interface NewTerm {
  project_id: string;
  session_id: string | null;
  term: string;
  meaning: string;
  context: string | null;
  source_ref: string | null;
}

export interface InvestigationRequest {
  project_id: string;
  session_id: string;
  topic: string;
  worker: WorkerKind;
}

export interface ChatResponse {
  session_id: string;
  intent: string;
  user_message: Message;
  reply: Message;
  plan: Plan | null;
  qa?: QaAnswer | null;
  extracted_decisions?: Decision[];
  extracted_terms?: GlossaryTerm[];
  notices?: string[];
  investigation?: InvestigationRequest | null;
  pending_question?: PendingQuestion | null;
}

export interface RunStarted {
  plan_id: string;
  started: boolean;
  message: string;
}

export interface PlanRunState {
  plan_id: string;
  status: string;
  running: boolean;
  runner_mode: "in_app" | "daemon" | "idle" | string;
  can_resume: boolean;
  completed_steps: number;
  total_steps: number;
}

export type ExecutionMode = "in_app" | "daemon";

export interface DaemonStatus {
  execution_mode: ExecutionMode;
  supported: boolean;
  installed: boolean;
  running: boolean;
  pid: number | null;
  socket_path: string;
  plist_path: string | null;
  log_path: string;
  binary_path: string | null;
  running_plans: string[];
  last_error: string | null;
  /** True when the running daemon was started from an older Kantoku binary. */
  stale_binary?: boolean;
}

export interface ChangedFile {
  path: string;
  /** `added`, `modified`, `deleted`, ... */
  change: string;
}

export interface WorkerRun {
  id: string;
  project_id: string;
  plan_step_id: string | null;
  agent: string;
  prompt: string;
  status: string;
  exit_code: number | null;
  output_summary: string | null;
  started_at: string;
  finished_at: string | null;
  workdir?: string | null;
  command?: string | null;
  changed_files?: ChangedFile[];
  duration_ms?: number | null;
  routing_reason?: string | null;
  attempt?: number;
}

export interface SearchHit {
  kind: HitKind;
  id: string;
  project_id: string;
  project_name: string;
  session_id: string | null;
  title: string;
  body: string;
  context: string | null;
  tradeoffs: string | null;
  source_ref: string;
  score: number;
  matched_keywords: string[];
  recorded_at: string;
}

export interface OverseerContext {
  project_id: string;
  project_name: string;
  plan_id: string;
  plan_status: string;
  original_request: string;
  [key: string]: unknown;
}

// -- Daihon -----------------------------------------------------------------

export type CheckState = "pending" | "passed" | "failed" | "skipped";

/** Who recorded a check's current result and on what grounds (v2 `state/`). */
export interface CheckEvidence {
  state: string;
  /** script / judge / model / yakusha / human / legacy */
  by: string;
  actor?: string | null;
  at?: string | null;
  summary?: string | null;
  script?: string | null;
  exit_code?: number | null;
  log?: string | null;
  probability?: string | null;
  rehearsal?: string | null;
  env?: string | null;
  device?: string | null;
}

export interface CheckItem {
  id: string;
  mode: "auto" | "manual" | "other";
  state: CheckState;
  description: string;
  reason: string | null;
  /** v2: the grounds of the current result (absent before the first record). */
  evidence?: CheckEvidence | null;
  /** v2: recorded for an older definition of the check. */
  stale?: boolean;
}

export interface ScenarioStep {
  number: number;
  title: string;
  status: string;
  failed_check: string | null;
  checks: CheckItem[];
}

export interface DriftInfo {
  scenario_id: string;
  is_drifting: boolean;
  consecutive_same_stop: number;
  code_changes_without_progress: number;
  stopped_step: number | null;
  stopped_check: string | null;
  reason: string | null;
}

export interface ScenarioState {
  id: string;
  title: string;
  kind: "scenario" | "togaki";
  parent: string | null;
  blocked_by_parent: string | null;
  priority: string;
  status: string;
  summary: string | null;
  tags: string[];
  path: string | null;
  passed_steps: number;
  total_steps: number;
  stopped_step: number | null;
  failed_check: string | null;
  drift: DriftInfo | null;
  last_checked_at: string | null;
  last_checked_by: string | null;
  steps: ScenarioStep[];
  /** v2: personas of the scenario's line (primary first). */
  personas?: string[];
  /** v2: dependencies still waited for (`session-start`, `spike:x`). */
  blocked_by?: string[];
  group?: string | null;
  passed_checks?: number;
  total_checks?: number;
}

export interface DeclinedScenario {
  id: string;
  summary: string;
  priority: string | null;
  personas: string[];
  reason: string | null;
}

export interface PersonaInfo {
  id: string;
  name: string;
}

export interface DriftWarning {
  scenario_id: string;
  title: string;
  priority: string;
  stopped_step: number | null;
  stopped_check: string | null;
  failed_check_text: string | null;
  consecutive_same_stop: number;
  code_changes_without_progress: number;
  reason: string | null;
}

export interface NextTask {
  scenario_id: string | null;
  scenario_title: string | null;
  priority: string | null;
  stopped_step: number | null;
  stopped_step_title: string | null;
  failed_check_id: string | null;
  failed_check_text: string | null;
  failed_reason: string | null;
  drift_detected: boolean;
  [key: string]: unknown;
}

export interface DaihonSnapshot {
  project_root: string;
  source: "cli" | "files";
  scenarios: ScenarioState[];
  next_task: NextTask | null;
  latest_runs: unknown[];
  drift_warnings: DriftWarning[];
  stale_scenarios?: string[];
  cli_error: string | null;
  captured_at: string;
  /** "v1" / "v2" (null when the repository has no script). */
  script_version?: string | null;
  /** v2: scenarios the script decided not to do, with the reason. */
  declined?: DeclinedScenario[];
  personas?: PersonaInfo[];
}

export type WatchVerdict = "passed" | "failed" | "not_connected" | "error";

/** One check's outcome in a watch run (Kantoku's own daihon-core watch). */
export interface WatchCheckOutcome {
  scenario: string;
  check: string;
  /** passed / failed / skipped / needs_model / stale_script / kept / error */
  result: string;
  /** script / judge / model / none */
  via: string;
  recorded_by?: string | null;
  exit_code?: number | null;
  summary?: string | null;
  script?: string | null;
}

export interface WatchStatusChange {
  scenario_id: string;
  title: string;
  from: string | null;
  to: string;
}

/** Result of `run_daihon_watch` (the in-app watch; no `daihon` command involved). */
export interface WatchOutcome {
  /** The watch ran to the end and examined the code. */
  completed: boolean;
  /** null when the run was skipped (another watch running / code unchanged). */
  verdict: WatchVerdict | null;
  summary: string;
  runner: string;
  scenario: string | null;
  report: {
    started_at: string;
    finished_at: string;
    verify?: { checks: WatchCheckOutcome[]; model_calls: number } | null;
  } | null;
  changes: WatchStatusChange[];
  started_at: string;
}

// -- Context graph ----------------------------------------------------------

export type NodeKind = "project" | "decision" | "term" | "daihon_scenario";
export type EdgeKind = "belongs_to" | "parent_of" | "references" | "informed_by" | "derived_from";

export interface GraphNode {
  id: string;
  kind: NodeKind;
  label: string;
  project_id: string | null;
  metadata: Record<string, unknown>;
}

export interface GraphEdge {
  id: string;
  source: string;
  target: string;
  kind: EdgeKind;
  origin: "structural" | "explicit" | "inferred";
}

export interface ContextGraph {
  nodes: GraphNode[];
  edges: GraphEdge[];
}

export interface GraphFilter {
  kinds?: NodeKind[] | null;
  project_ids?: string[] | null;
  keyword?: string | null;
  include_neighbors?: boolean;
}

// -- Settings ---------------------------------------------------------------

export type ProviderKind = "cli" | "anthropic_api" | "openai_api" | "deterministic";
export type KeySource = "settings" | "env" | "none";

export interface BrainSettings {
  provider: ProviderKind;
  cli_kind: "claude" | "codex" | "agy" | "custom";
  cli_binary: string;
  cli_model: string;
  cli_effort: string;
  cli_permission_mode: string;
  cli_extra_args: string[];
  cli_timeout_secs: number;
  anthropic_api_key: string | null;
  anthropic_model: string;
  anthropic_base_url: string;
  openai_api_key: string | null;
  openai_model: string;
  openai_base_url: string;
  api_effort: string;
  api_timeout_secs: number;
  fallback_to_deterministic: boolean;
  /** Optional dedicated model for stuck diagnosis (defaults to overseer / Claude Opus). */
  diagnosis_model?: string | null;
  /** Optional dedicated model for parallel-race diff judgement (defaults to overseer / Claude Opus). */
  judge_model?: string | null;
}

export interface WorkerSettings {
  claude_binary: string;
  claude_model: string;
  claude_effort: string;
  codex_binary: string;
  codex_model: string | null;
  codex_effort: string | null;
  agy_binary: string;
  agy_model: string | null;
  agy_effort: string | null;
  /** Default worker for implementation tasks (`agy` = Gemini by default). */
  default_implementer?: WorkerKind;
  enabled: WorkerKind[];
  timeout_secs: number;
}

export interface NotifySettings {
  enabled: boolean;
  ntfy_url: string;
  topic: string | null;
  reply_topic: string | null;
  token: string | null;
  on_question: boolean;
  on_part_review: boolean;
  on_daihon_pass: boolean;
}

export interface KantokuSettings {
  brain: BrainSettings;
  workers: WorkerSettings;
  /** Where autonomous plan runs execute (`in_app` vs background `daemon`). */
  execution_mode: ExecutionMode;
  daihon_watch_after_plan: boolean;
  /** Initialise Daihon and register approved plans as scenarios / togaki automatically. */
  daihon_auto_sync: boolean;
  max_course_corrections: number;
  verify_timeout_secs: number;
  /** Experimental: decompose scenarios into parts and develop them in parallel worktrees. */
  parallel_parts_mode?: boolean;
  /** Maximum worker agents running concurrently in parallel-parts mode (parts count is unbounded). */
  max_parallel_workers?: number;
  /** Default for pausing each part in `review_pending` after unit tests pass. */
  require_part_approval?: boolean;
  /** Ask high-impact clarification questions before drafting a plan (no cap on count). */
  clarify_before_plan?: boolean;
  /** Unified Daihon & Kantoku smartphone notification settings (`ntfy`). */
  notify?: NotifySettings;
  current_project_id: string | null;
}

export interface SettingsView {
  settings: KantokuSettings;
  anthropic_key_source: KeySource;
  openai_key_source: KeySource;
  notify_topic_source?: KeySource;
  notify_token_source?: KeySource;
}

export interface ModelOption {
  id: string;
  label: string;
  source: "cli" | "cache" | "builtin" | string;
  /** Supported `--effort` levels when known (`[]` = fixed by the model). */
  efforts?: string[] | null;
}

export interface ModelCatalog {
  claude: ModelOption[];
  codex: ModelOption[];
  agy: ModelOption[];
}

/** Deep-partial settings document accepted by `update_settings`. */
export type SettingsPatch = {
  [K in keyof KantokuSettings]?: NonNullable<KantokuSettings[K]> extends object
    ? Partial<NonNullable<KantokuSettings[K]>>
    : KantokuSettings[K];
};

// -- Behind-the-scenes runtime log -------------------------------------------

export type RuntimeLogLevel = "info" | "warn" | "error";

/** One line of what the overseer brain / workers / `daihon` are doing right now. */
export interface RuntimeLogEntry {
  id: number;
  /** RFC 3339. */
  timestamp: string;
  level: RuntimeLogLevel;
  /** `overseer/cli:claude`, `worker:codex`, `subagent:agy`, `daihon`, `verify`, `orchestrator`, ... */
  source: string;
  message: string;
  elapsed_secs?: number | null;
  /** Unique ID of the live agent instance that produced this log line. */
  agent_id?: string | null;
  /** Canonical non-overlapping role (`overseer`, `worker`, `subagent`, `verify`, `daihon`). */
  agent_role?: AgentRole | string | null;
  /** Human-readable instance label (e.g. `[作業 / claude] Step 1/6「設計」`). */
  agent_label?: string | null;
}

export type AgentRole = "overseer" | "worker" | "subagent" | "verify" | "daihon";

/** One live agent or sub-process currently executing under Kantoku. */
export interface ActiveAgent {
  id: string;
  role: AgentRole;
  agent: string;
  log_source: string;
  project_id: string | null;
  project_name: string | null;
  task: string;
  runner_mode: "in_app" | "daemon" | string;
  started_at: string;
  last_activity_at?: string | null;
  last_activity?: string | null;
}

/** The app keeps at most this many runtime log entries. */
export const RUNTIME_LOG_CAPACITY = 200;

// -- Real-time events ---------------------------------------------------------

export interface CourseCorrection {
  id: string;
  plan_id: string;
  step_id: string;
  step_position: number;
  attempt: number;
  deviations: {
    kind: "daihon_drift" | "off_track_changes" | "worker_failed" | "no_progress" | "overseer_judgement";
    detail: string;
    files: string[];
    scenario_id: string | null;
  }[];
  instruction: string;
  offending_files: string[];
  previous_worker: WorkerKind;
  created_at: string;
}

export type OrchestratorEvent =
  | { type: "message_added"; message: Message }
  | { type: "plan_updated"; plan: Plan }
  | {
      type: "step_started";
      plan_id: string;
      step_id: string;
      position: number;
      title: string;
      worker: WorkerKind;
      routing_reason: string;
      attempt: number;
    }
  | { type: "step_finished"; plan_id: string; step_id: string; position: number; summary: string }
  | { type: "daihon_checked"; plan_id: string; headline: string; drift_warnings: number }
  | {
      type: "daihon_synced";
      plan_id: string;
      scenario_id: string;
      scenario_path: string;
      is_togaki: boolean;
      initialized: boolean;
      created: boolean;
    }
  | { type: "daihon_sync_failed"; plan_id: string; reason: string }
  | { type: "course_correction_issued"; correction: CourseCorrection }
  | {
      type: "verification_command_started";
      plan_id: string;
      index: number;
      total: number;
      command: string;
      purpose: string;
    }
  | {
      type: "verification_command_finished";
      plan_id: string;
      index: number;
      total: number;
      result: VerificationResult;
    }
  | { type: "verification_finished"; plan_id: string; results: VerificationResult[] }
  | { type: "plan_completed"; plan_id: string; report: FinalReport }
  | { type: "plan_failed"; plan_id: string; reason: string }
  | { type: "runtime_log"; entry: RuntimeLogEntry }
  | { type: "active_agents_changed"; agents: ActiveAgent[] }
  | { type: "part_updated"; plan_id: string; part: PartState }
  | { type: "question_opened"; question: PendingQuestion }
  | { type: "question_resolved"; question_id: string; project_id: string; answered_via: string }
  | { type: "progress_report_added"; plan_id: string; report: TaskProgressReport }
  | {
      type: "capability_verify_requested";
      plan_id: string;
      scenario_id: string | null;
      capability_ids: string[];
    }
  | {
      type: "chat_stream_delta";
      session_id: string;
      delta: string;
      reset?: boolean;
      phase?: string | null;
    };

export const ORCHESTRATOR_EVENT = "kantoku://orchestrator";

// ---------------------------------------------------------------------------
// API surface: one method per IPC command (32) plus the event subscription.
// ---------------------------------------------------------------------------

export interface KantokuApi {
  /** `tauri` inside the desktop app, `mock` for browser previews and tests. */
  readonly mode: "tauri" | "mock";
  // projects
  listProjects(): Promise<Project[]>;
  createProject(name: string, rootPath: string | null, description?: string | null): Promise<Project>;
  selectProject(projectId: string): Promise<Project>;
  // sessions & chat
  listSessions(projectId: string): Promise<Session[]>;
  createSession(projectId: string, title?: string | null): Promise<Session>;
  getMessages(sessionId: string): Promise<Message[]>;
  sendMessage(
    projectId: string,
    sessionId: string | null,
    content: string,
    attachments?: AttachmentRef[] | null,
  ): Promise<ChatResponse>;
  saveAttachment(projectId: string, input: SaveAttachmentInput): Promise<AttachmentRef>;
  readAttachmentDataUrl(path: string): Promise<string>;
  pasteClipboardAttachments(projectId: string): Promise<AttachmentRef[]>;
  // plans & autonomous execution
  getActivePlan(projectId: string): Promise<Plan | null>;
  listPlans(projectId: string): Promise<Plan[]>;
  approvePlan(planId: string, autoRun: boolean): Promise<Plan>;
  runPlanAutonomous(planId: string): Promise<RunStarted>;
  getPlanRunState(planId: string): Promise<PlanRunState>;
  getWorkerRuns(projectId: string, planId?: string | null): Promise<WorkerRun[]>;
  getOverseerContext(planId: string): Promise<OverseerContext>;
  updatePlanOptions(
    planId: string,
    executionStrategy?: ExecutionStrategy | null,
    maxParallelWorkers?: number | null,
    requirePartApproval?: boolean | null,
  ): Promise<Plan>;
  updatePlanCapabilities(planId: string, capabilities: CapabilityItem[]): Promise<Plan>;
  markManualCapability(
    planId: string,
    daihonCheckId: string,
    passed: boolean,
    reason?: string | null,
  ): Promise<Plan>;
  generateManualGuide(planId: string, daihonCheckId: string): Promise<Plan>;
  approvePart(planId: string, partKey: string): Promise<Plan>;
  requestPartRevision(planId: string, partKey: string, feedback: string): Promise<Plan>;
  getPartDiff(planId: string, partKey: string): Promise<string>;
  // clarifications & notifications
  listPendingQuestions(projectId?: string | null): Promise<PendingQuestion[]>;
  answerClarification(
    questionId: string,
    answers: ClarificationAnswerInput[],
    skip?: boolean,
  ): Promise<Plan | null>;
  sendTestNotification(): Promise<string>;
  // memory & Q&A
  searchMemory(query: string, projectHint?: string | null, limit?: number): Promise<SearchHit[]>;
  recordDecision(input: NewDecision): Promise<Decision>;
  recordTerm(input: NewTerm): Promise<GlossaryTerm>;
  listDecisions(projectId?: string | null): Promise<Decision[]>;
  listTerms(projectId?: string | null): Promise<GlossaryTerm[]>;
  // Daihon & context graph
  getDaihonSnapshot(projectRoot: string): Promise<DaihonSnapshot>;
  runDaihonWatch(projectRoot: string, scenario?: string | null): Promise<WatchOutcome>;
  ensureDaihonWatch(projectId: string): Promise<boolean>;
  markDaihonCheck(
    projectId: string,
    scenarioId: string,
    checkId: string,
    passed: boolean,
    reason?: string | null,
  ): Promise<DaihonSnapshot>;
  getContextGraph(filter?: GraphFilter | null): Promise<ContextGraph>;
  // behind-the-scenes runtime log & active agents
  getRuntimeLogs(): Promise<RuntimeLogEntry[]>;
  clearRuntimeLogs(): Promise<void>;
  getActiveAgents(): Promise<ActiveAgent[]>;
  // settings & daemon
  getSettings(): Promise<SettingsView>;
  updateSettings(patch: SettingsPatch): Promise<SettingsView>;
  listAvailableModels(): Promise<ModelCatalog>;
  getDaemonStatus(): Promise<DaemonStatus>;
  installDaemon(): Promise<DaemonStatus>;
  uninstallDaemon(): Promise<DaemonStatus>;
  startDaemon(): Promise<DaemonStatus>;
  stopDaemon(): Promise<DaemonStatus>;
  // events
  onOrchestratorEvent(handler: (event: OrchestratorEvent) => void): Promise<UnlistenFn>;
}

export const tauriApi: KantokuApi = {
  mode: "tauri",
  listProjects: () => invoke("list_projects"),
  createProject: (name, rootPath, description = null) =>
    invoke("create_project", { name, rootPath, description }),
  selectProject: (projectId) => invoke("select_project", { projectId }),
  listSessions: (projectId) => invoke("list_sessions", { projectId }),
  createSession: (projectId, title = null) => invoke("create_session", { projectId, title }),
  getMessages: (sessionId) => invoke("get_messages", { sessionId }),
  sendMessage: (projectId, sessionId, content, attachments = null) =>
    invoke(
      "send_message",
      attachments && attachments.length > 0
        ? { projectId, sessionId, content, attachments }
        : { projectId, sessionId, content },
    ),
  saveAttachment: (projectId, input) =>
    invoke("save_attachment", {
      projectId,
      name: input.name,
      mimeType: input.mimeType ?? null,
      dataBase64: input.dataBase64 ?? null,
      sourcePath: input.sourcePath ?? null,
    }),
  readAttachmentDataUrl: (path) => invoke("read_attachment_data_url", { path }),
  pasteClipboardAttachments: (projectId) => invoke("paste_clipboard_attachments", { projectId }),
  getActivePlan: (projectId) => invoke("get_active_plan", { projectId }),
  listPlans: (projectId) => invoke("list_plans", { projectId }),
  approvePlan: (planId, autoRun) => invoke("approve_plan", { planId, autoRun }),
  runPlanAutonomous: (planId) => invoke("run_plan_autonomous", { planId }),
  getPlanRunState: (planId) => invoke("get_plan_run_state", { planId }),
  getWorkerRuns: (projectId, planId = null) => invoke("get_worker_runs", { projectId, planId }),
  getOverseerContext: (planId) => invoke("get_overseer_context", { planId }),
  updatePlanOptions: (planId, executionStrategy = null, maxParallelWorkers = null, requirePartApproval = null) =>
    invoke("update_plan_options", { planId, executionStrategy, maxParallelWorkers, requirePartApproval }),
  updatePlanCapabilities: (planId, capabilities) => invoke("update_plan_capabilities", { planId, capabilities }),
  markManualCapability: (planId, daihonCheckId, passed, reason = null) =>
    invoke("mark_manual_capability", { planId, daihonCheckId, passed, reason }),
  generateManualGuide: (planId, daihonCheckId) => invoke("generate_manual_guide", { planId, daihonCheckId }),
  approvePart: (planId, partKey) => invoke("approve_part", { planId, partKey }),
  requestPartRevision: (planId, partKey, feedback) => invoke("request_part_revision", { planId, partKey, feedback }),
  getPartDiff: (planId, partKey) => invoke("get_part_diff", { planId, partKey }),
  listPendingQuestions: (projectId = null) => invoke("list_pending_questions", { projectId }),
  answerClarification: (questionId, answers, skip = false) =>
    invoke("answer_clarification", { questionId, answers, skip }),
  sendTestNotification: () => invoke("send_test_notification"),
  searchMemory: (query, projectHint = null, limit = 20) =>
    invoke("search_memory", { query, projectHint, limit }),
  recordDecision: (input) => invoke("record_decision", { input }),
  recordTerm: (input) => invoke("record_term", { input }),
  listDecisions: (projectId = null) => invoke("list_decisions", { projectId }),
  listTerms: (projectId = null) => invoke("list_terms", { projectId }),
  getDaihonSnapshot: (projectRoot) => invoke("get_daihon_snapshot", { projectRoot }),
  runDaihonWatch: (projectRoot, scenario = null) => invoke("run_daihon_watch", { projectRoot, scenario }),
  ensureDaihonWatch: (projectId) => invoke("ensure_daihon_watch", { projectId }),
  markDaihonCheck: (projectId, scenarioId, checkId, passed, reason = null) =>
    invoke("mark_daihon_check", { projectId, scenarioId, checkId, passed, reason }),
  getContextGraph: (filter = null) => invoke("get_context_graph", { filter }),
  getRuntimeLogs: () => invoke("get_runtime_logs"),
  clearRuntimeLogs: () => invoke("clear_runtime_logs"),
  getActiveAgents: () => invoke("get_active_agents"),
  getSettings: () => invoke("get_settings"),
  updateSettings: (patch) => invoke("update_settings", { patch }),
  listAvailableModels: () => invoke("list_available_models"),
  getDaemonStatus: () => invoke("get_daemon_status"),
  installDaemon: () => invoke("install_daemon"),
  uninstallDaemon: () => invoke("uninstall_daemon"),
  startDaemon: () => invoke("start_daemon"),
  stopDaemon: () => invoke("stop_daemon"),
  onOrchestratorEvent: (handler) =>
    listen<OrchestratorEvent>(ORCHESTRATOR_EVENT, (e) => handler(e.payload)),
};

/** True when running inside the Tauri webview (IPC bridge present). */
export function isTauri(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

// ---------------------------------------------------------------------------
// Small helpers shared by views
// ---------------------------------------------------------------------------

/** Events after which Daihon scenarios (and the graph built from them) changed. */
export function changesDaihonScenarios(event: OrchestratorEvent): boolean {
  return event.type === "daihon_synced" || event.type === "daihon_checked";
}

export function planDetails(plan: Plan | null | undefined): PlanDetails {
  if (!plan?.details_json) return {};
  try {
    return JSON.parse(plan.details_json) as PlanDetails;
  } catch {
    return {};
  }
}

export function errorText(e: unknown): string {
  if (e instanceof Error) return e.message;
  if (typeof e === "string") return e;
  try {
    return JSON.stringify(e);
  } catch {
    return String(e);
  }
}

/** Short label of the overseer brain, e.g. `CLI: claude opus (high)`. */
export function brainLabel(view: SettingsView | null): string {
  if (!view) return "Offline";
  const b = view.settings.brain;
  switch (b.provider) {
    case "cli":
      return `CLI: ${b.cli_binary} ${b.cli_model} (${b.cli_effort})`;
    case "anthropic_api":
      return `API: ${b.anthropic_model}`;
    case "openai_api":
      return `API: ${b.openai_model}`;
    case "deterministic":
      return "Offline: 決定論モード";
    default:
      return String(b.provider);
  }
}
