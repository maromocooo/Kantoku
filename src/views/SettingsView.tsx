import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";
import {
  Bell,
  Bot,
  Check,
  Cloud,
  Cpu,
  Download,
  KeyRound,
  Laptop,
  Layers,
  Loader2,
  Play,
  RefreshCw,
  Save,
  Send,
  Server,
  Smartphone,
  Square,
  Terminal,
  Trash2,
  Workflow,
  WifiOff,
} from "lucide-react";
import {
  errorText,
  type BrainSettings,
  type DaemonStatus,
  type ExecutionMode,
  type KantokuApi,
  type KantokuSettings,
  type ModelCatalog,
  type NotifySettings,
  type ProviderKind,
  type SettingsPatch,
  type SettingsView,
  type WorkerKind,
  type WorkerSettings,
} from "../api";
import ModelSelect, { BUILTIN_MODEL_CATALOG, claudeApiModels } from "../components/ModelSelect";

interface Props {
  api: KantokuApi;
  onSaved?: (view: SettingsView) => void;
}

const MASK = "********";
const EFFORTS = ["low", "medium", "high", "xhigh", "max"] as const;
const CODEX_EFFORTS = ["low", "medium", "high", "xhigh"] as const;

const WORKER_META: Record<WorkerKind, { role: string; customPlaceholder: string; efforts: readonly string[] }> = {
  claude: { role: "設計・複数ファイル実装", customPlaceholder: "例: claude-opus-5-5", efforts: EFFORTS },
  codex: { role: "テスト・検証・差分修正", customPlaceholder: "例: gpt-6.1-sol", efforts: CODEX_EFFORTS },
  agy: { role: "定型生成・調査・文書", customPlaceholder: "例: gemini-4-neon", efforts: EFFORTS },
};

/** Effort choices for a selected model (`fixed: true` when the model disallows `--effort`). */
function effortsForModel(
  modelId: string,
  options: { id: string; efforts?: string[] | null }[],
  fallback: readonly string[],
): { fixed: boolean; choices: readonly string[] } {
  const found = options.find((o) => o.id === modelId);
  if (found && Array.isArray(found.efforts)) {
    return { fixed: found.efforts.length === 0, choices: found.efforts };
  }
  return { fixed: false, choices: fallback };
}

function brainCliPreview(b: BrainSettings): string {
  const bin = b.cli_binary.trim() || b.cli_kind;
  const model = b.cli_model.trim();
  const effort = b.cli_effort.trim();
  if (b.cli_kind === "codex") {
    const parts = [bin, "exec", "-s", "read-only"];
    if (model) parts.push("-m", model);
    if (effort) parts.push("-c", `model_reasoning_effort=${effort}`);
    return [...parts, ...b.cli_extra_args].join(" ");
  }
  if (b.cli_kind === "agy") {
    const parts = [bin, "--disable-slash-commands", "--mode", "plan"];
    if (model) parts.push("--model", model);
    if (effort) parts.push("--effort", effort);
    return [...parts, ...b.cli_extra_args].join(" ");
  }
  if (b.cli_kind === "custom") {
    return [bin, ...b.cli_extra_args].join(" ");
  }
  const parts = [bin];
  if (model) parts.push("--model", model);
  if (effort) parts.push("--effort", effort);
  return [...parts, ...b.cli_extra_args].join(" ");
}

function workerCommandPreview(w: WorkerKind, workers: WorkerSettings): string {
  if (w === "claude") {
    const parts = [workers.claude_binary.trim() || "claude", "-p", "--permission-mode", "acceptEdits", "--allowedTools", "Bash"];
    if (workers.claude_model.trim()) parts.push("--model", workers.claude_model.trim());
    if (workers.claude_effort.trim()) parts.push("--effort", workers.claude_effort.trim());
    return parts.join(" ");
  }
  if (w === "codex") {
    const parts = [workers.codex_binary.trim() || "codex", "exec", "-s", "workspace-write"];
    if (workers.codex_model?.trim()) parts.push("-m", workers.codex_model.trim());
    if (workers.codex_effort?.trim()) parts.push("-c", `model_reasoning_effort=${workers.codex_effort.trim()}`);
    return parts.join(" ");
  }
  const parts = [workers.agy_binary.trim() || "agy", "--disable-slash-commands", "--sandbox", "--dangerously-skip-permissions"];
  if (workers.agy_model?.trim()) parts.push("--model", workers.agy_model.trim());
  if (workers.agy_effort?.trim()) parts.push("--effort", workers.agy_effort.trim());
  return parts.join(" ");
}

function normalizeWorkers(w: WorkerSettings): WorkerSettings {
  const opt = (v: string | null | undefined) => {
    const trimmed = (v ?? "").trim();
    return trimmed ? trimmed : null;
  };
  return {
    ...w,
    claude_binary: w.claude_binary.trim() || "claude",
    claude_model: w.claude_model.trim(),
    claude_effort: w.claude_effort.trim(),
    codex_binary: w.codex_binary.trim() || "codex",
    codex_model: opt(w.codex_model),
    codex_effort: opt(w.codex_effort),
    agy_binary: w.agy_binary.trim() || "agy",
    agy_model: opt(w.agy_model),
    agy_effort: opt(w.agy_effort),
    default_implementer: w.default_implementer ?? "agy",
    enabled: [...w.enabled].sort(),
  };
}

function defaultNotify(): NotifySettings {
  return {
    enabled: false,
    ntfy_url: "https://ntfy.sh",
    topic: null,
    reply_topic: null,
    token: null,
    on_question: true,
    on_part_review: true,
    on_daihon_pass: true,
  };
}

function normalizeNotify(n?: NotifySettings | null): NotifySettings {
  const base = n ?? defaultNotify();
  const opt = (v: string | null | undefined) => {
    const trimmed = (v ?? "").trim();
    return trimmed ? trimmed : null;
  };
  return {
    enabled: Boolean(base.enabled),
    ntfy_url: base.ntfy_url.trim() || "https://ntfy.sh",
    topic: opt(base.topic),
    reply_topic: opt(base.reply_topic),
    token: null,
    on_question: base.on_question ?? true,
    on_part_review: base.on_part_review ?? true,
    on_daihon_pass: base.on_daihon_pass ?? true,
  };
}

function comparableSettings(s: KantokuSettings): KantokuSettings {
  const opt = (v: string | null | undefined) => {
    const trimmed = (v ?? "").trim();
    return trimmed ? trimmed : null;
  };
  return {
    ...s,
    brain: {
      ...s.brain,
      anthropic_api_key: null,
      openai_api_key: null,
      diagnosis_model: opt(s.brain.diagnosis_model),
      judge_model: opt(s.brain.judge_model),
    },
    workers: normalizeWorkers(s.workers),
    clarify_before_plan: s.clarify_before_plan ?? true,
    notify: normalizeNotify(s.notify),
  };
}

const PROVIDERS: { id: ProviderKind; title: string; sub: string; icon: typeof Terminal }[] = [
  { id: "cli", title: "ローカル CLI", sub: "claude --model claude-opus-5-5 --effort high（既定）", icon: Terminal },
  { id: "anthropic_api", title: "Anthropic API", sub: "API キーで Claude を直接呼び出す", icon: Cloud },
  { id: "openai_api", title: "OpenAI API", sub: "API キーで OpenAI モデルを呼び出す", icon: Bot },
  { id: "deterministic", title: "オフライン", sub: "LLM を使わない決定論モード（検証用）", icon: WifiOff },
];

const SOURCE_LABEL = { settings: "設定に保存済み", env: "環境変数から取得", none: "未設定" } as const;

/** Overseer brain (CLI vs API), worker CLIs and Daihon settings. */
export default function SettingsScreen({ api, onSaved }: Props) {
  const [view, setView] = useState<SettingsView | null>(null);
  const [draft, setDraft] = useState<KantokuSettings | null>(null);
  const [catalog, setCatalog] = useState<ModelCatalog>(BUILTIN_MODEL_CATALOG);
  const [loadingModels, setLoadingModels] = useState(false);
  const [daemon, setDaemon] = useState<DaemonStatus | null>(null);
  const [daemonBusy, setDaemonBusy] = useState<string | null>(null);
  const [daemonError, setDaemonError] = useState<string | null>(null);
  const [anthropicKey, setAnthropicKey] = useState("");
  const [openaiKey, setOpenaiKey] = useState("");
  const [notifyToken, setNotifyToken] = useState("");
  const [notifyTesting, setNotifyTesting] = useState(false);
  const [notifyTestMsg, setNotifyTestMsg] = useState<{ ok: boolean; text: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [saved, setSaved] = useState(false);
  const [savedToast, setSavedToast] = useState(false);
  const [actionsVisible, setActionsVisible] = useState(true);
  const actionsRef = useRef<HTMLDivElement | null>(null);
  const loaded = Boolean(draft && view);

  const refreshDaemon = useCallback(() => {
    api
      .getDaemonStatus()
      .then((st) => {
        setDaemon(st);
        setDaemonError(st.last_error);
      })
      .catch(() => {
        /* ignore if unavailable */
      });
  }, [api]);

  async function runDaemonAction(kind: string, fn: () => Promise<DaemonStatus>) {
    setDaemonBusy(kind);
    setDaemonError(null);
    try {
      const next = await fn();
      setDaemon(next);
    } catch (err) {
      setDaemonError(errorText(err));
    } finally {
      setDaemonBusy(null);
    }
  }

  const refreshModels = useCallback(() => {
    setLoadingModels(true);
    api
      .listAvailableModels()
      .then((c) => {
        if (c && c.claude && c.codex && c.agy) setCatalog(c);
      })
      .catch(() => {
        /* keep built-in numbered catalog */
      })
      .finally(() => setLoadingModels(false));
  }, [api]);

  function adopt(v: SettingsView) {
    setView(v);
    setDraft(structuredCloneSafe(v.settings));
    setAnthropicKey(v.settings.brain.anthropic_api_key ?? "");
    setOpenaiKey(v.settings.brain.openai_api_key ?? "");
    setNotifyToken(v.settings.notify?.token ?? "");
  }

  useEffect(() => {
    api
      .getSettings()
      .then(adopt)
      .catch((e) => setError(errorText(e)));
    refreshModels();
    refreshDaemon();
  }, [api, refreshModels, refreshDaemon]);

  useEffect(() => {
    if (!loaded || typeof IntersectionObserver === "undefined") return;
    const el = actionsRef.current;
    if (!el) return;
    const observer = new IntersectionObserver(
      (entries) => {
        const entry = entries[entries.length - 1];
        if (entry) setActionsVisible(entry.isIntersecting);
      },
      { root: el.closest(".main-body"), threshold: 0.2 },
    );
    observer.observe(el);
    return () => observer.disconnect();
  }, [loaded]);

  useEffect(() => {
    if (!savedToast) return;
    const timer = window.setTimeout(() => setSavedToast(false), 2500);
    return () => window.clearTimeout(timer);
  }, [savedToast]);

  useEffect(() => {
    if (actionsVisible && savedToast) setSavedToast(false);
  }, [actionsVisible, savedToast]);

  if (!draft || !view) {
    return (
      <section className="settings-view" aria-label="設定">
        {error ? (
          <p className="banner error" role="alert">
            {error}
          </p>
        ) : (
          <p className="muted">読み込み中…</p>
        )}
      </section>
    );
  }

  const b = draft.brain;
  const notify = draft.notify ?? defaultNotify();
  const setBrain = (patch: Partial<KantokuSettings["brain"]>) => {
    setSaved(false);
    setSavedToast(false);
    setDraft((d) => (d ? { ...d, brain: { ...d.brain, ...patch } } : d));
  };
  const setWorkers = (patch: Partial<KantokuSettings["workers"]>) => {
    setSaved(false);
    setSavedToast(false);
    setDraft((d) => (d ? { ...d, workers: { ...d.workers, ...patch } } : d));
  };
  const setNotify = (patch: Partial<NotifySettings>) => {
    setSaved(false);
    setSavedToast(false);
    setNotifyTestMsg(null);
    setDraft((d) => (d ? { ...d, notify: { ...(d.notify ?? defaultNotify()), ...patch } } : d));
  };
  const setTop = (patch: Partial<KantokuSettings>) => {
    setSaved(false);
    setSavedToast(false);
    setDraft((d) => (d ? { ...d, ...patch } : d));
  };

  const isDirty =
    JSON.stringify(comparableSettings(draft)) !== JSON.stringify(comparableSettings(view.settings)) ||
    anthropicKey !== (view.settings.brain.anthropic_api_key ?? "") ||
    openaiKey !== (view.settings.brain.openai_api_key ?? "") ||
    notifyToken !== (view.settings.notify?.token ?? "");
  const showFloatingBar = !actionsVisible && (isDirty || savedToast || Boolean(error));

  function keyPatch(value: string, source: string): string | null | undefined {
    if (value === MASK) return undefined; // unchanged
    if (!value.trim()) return source === "settings" ? null : undefined;
    return value.trim();
  }

  function buildNotifyPatch(): Partial<NotifySettings> {
    const clean = normalizeNotify(notify);
    const out: Partial<NotifySettings> = {
      enabled: clean.enabled,
      ntfy_url: clean.ntfy_url,
      topic: clean.topic,
      reply_topic: clean.reply_topic,
      on_question: clean.on_question,
      on_part_review: clean.on_part_review,
      on_daihon_pass: clean.on_daihon_pass,
    };
    const tk = keyPatch(notifyToken, view?.notify_token_source ?? "none");
    if (tk !== undefined) out.token = tk;
    return out;
  }

  async function sendTestNotify() {
    if (!draft || !view) return;
    setNotifyTesting(true);
    setNotifyTestMsg(null);
    try {
      const savedView = await api.updateSettings({ notify: buildNotifyPatch() });
      setView(savedView);
      setDraft((d) => (d ? { ...d, notify: structuredCloneSafe(savedView.settings.notify ?? defaultNotify()) } : d));
      setNotifyToken(savedView.settings.notify?.token ?? "");
      onSaved?.(savedView);
      const msg = await api.sendTestNotification();
      setNotifyTestMsg({ ok: true, text: msg });
    } catch (err) {
      setNotifyTestMsg({ ok: false, text: errorText(err) });
    } finally {
      setNotifyTesting(false);
    }
  }

  async function save(e: FormEvent) {
    e.preventDefault();
    if (!draft || !view) return;
    setBusy(true);
    setError(null);
    try {
      const brain: Partial<KantokuSettings["brain"]> = {
        ...draft.brain,
        diagnosis_model: draft.brain.diagnosis_model?.trim() ? draft.brain.diagnosis_model.trim() : null,
        judge_model: draft.brain.judge_model?.trim() ? draft.brain.judge_model.trim() : null,
      };
      delete brain.anthropic_api_key;
      delete brain.openai_api_key;
      const ak = keyPatch(anthropicKey, view.anthropic_key_source);
      const ok = keyPatch(openaiKey, view.openai_key_source);
      if (ak !== undefined) brain.anthropic_api_key = ak;
      if (ok !== undefined) brain.openai_api_key = ok;
      const workers: WorkerSettings = {
        ...normalizeWorkers(draft.workers),
        enabled: draft.workers.enabled,
      };
      const patch: SettingsPatch = {
        brain,
        workers,
        execution_mode: draft.execution_mode ?? "in_app",
        daihon_binary: draft.daihon_binary,
        daihon_watch_after_plan: draft.daihon_watch_after_plan,
        daihon_auto_sync: draft.daihon_auto_sync,
        max_course_corrections: draft.max_course_corrections,
        verify_timeout_secs: draft.verify_timeout_secs,
        parallel_parts_mode: draft.parallel_parts_mode ?? true,
        max_parallel_workers: Math.max(1, Math.min(16, Number(draft.max_parallel_workers) || 3)),
        require_part_approval: draft.require_part_approval ?? false,
        clarify_before_plan: draft.clarify_before_plan ?? true,
        notify: buildNotifyPatch(),
      };
      const next = await api.updateSettings(patch);
      adopt(next);
      setSaved(true);
      if (!actionsVisible) setSavedToast(true);
      refreshDaemon();
      onSaved?.(next);
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  }

  const cliPreview = brainCliPreview(b);
  const cliModelOptions =
    b.cli_kind === "codex" ? catalog.codex : b.cli_kind === "agy" ? catalog.agy : catalog.claude;
  const cliEffortSpec = effortsForModel(
    b.cli_model,
    cliModelOptions,
    b.cli_kind === "codex" ? CODEX_EFFORTS : EFFORTS,
  );
  const cliEffortOptions =
    !cliEffortSpec.fixed && b.cli_effort && !cliEffortSpec.choices.includes(b.cli_effort)
      ? [b.cli_effort, ...cliEffortSpec.choices]
      : cliEffortSpec.choices;

  function setCliModel(model: string) {
    const spec = effortsForModel(model, cliModelOptions, b.cli_kind === "codex" ? CODEX_EFFORTS : EFFORTS);
    const patch: Partial<BrainSettings> = { cli_model: model };
    if (spec.fixed || (b.cli_effort && !spec.choices.includes(b.cli_effort))) {
      patch.cli_effort = "";
    }
    setBrain(patch);
  }

  function setCliKind(kind: BrainSettings["cli_kind"]) {
    const patch: Partial<BrainSettings> = { cli_kind: kind };
    if (["claude", "codex", "agy"].includes(b.cli_binary.trim()) && kind !== "custom") {
      patch.cli_binary = kind;
    }
    if (kind === "claude") patch.cli_model = catalog.claude[0]?.id ?? "claude-opus-5-5";
    else if (kind === "codex") patch.cli_model = catalog.codex[0]?.id ?? "gpt-6.1-sol";
    else if (kind === "agy") patch.cli_model = catalog.agy[0]?.id ?? "gemini-4-neon";
    setBrain(patch);
  }

  return (
    <form className="settings-view" aria-label="設定" onSubmit={save}>
      <section className="settings-card">
        <header>
          <Cpu size={16} aria-hidden="true" />
          <div>
            <h3>俯瞰エージェントの脳</h3>
            <p className="muted">プランニング・レビュー・完了報告を担うモデルを選びます。</p>
          </div>
        </header>
        <div className="provider-grid" role="radiogroup" aria-label="脳のプロバイダ">
          {PROVIDERS.map((p) => {
            const Icon = p.icon;
            const on = b.provider === p.id;
            return (
              <label key={p.id} className={on ? "provider-card on" : "provider-card"}>
                <input type="radio" name="provider" value={p.id} checked={on} onChange={() => setBrain({ provider: p.id })} />
                <Icon size={18} aria-hidden="true" />
                <span className="provider-title">{p.title}</span>
                <span className="provider-sub">{p.sub}</span>
              </label>
            );
          })}
        </div>

        {b.provider === "cli" && (
          <div className="form-grid">
            <label>
              <span>CLI 種別</span>
              <select
                aria-label="CLI 種別"
                value={b.cli_kind}
                onChange={(e) => setCliKind(e.target.value as BrainSettings["cli_kind"])}
              >
                <option value="claude">claude（Claude Code）</option>
                <option value="codex">codex（Codex CLI）</option>
                <option value="agy">agy（Antigravity CLI）</option>
                <option value="custom">custom</option>
              </select>
            </label>
            <label>
              <span>CLI コマンド</span>
              <input aria-label="CLI コマンド" value={b.cli_binary} onChange={(e) => setBrain({ cli_binary: e.target.value })} />
            </label>
            <label>
              <span>モデル</span>
              <ModelSelect
                ariaLabel="CLI モデル"
                value={b.cli_model}
                options={cliModelOptions}
                allowDefault={true}
                defaultLabel="CLI 既定"
                customPlaceholder="例: claude-opus-5-5"
                onChange={setCliModel}
              />
            </label>
            <label>
              <span>effort</span>
              <select
                aria-label="CLI effort"
                value={cliEffortSpec.fixed ? "" : b.cli_effort}
                disabled={cliEffortSpec.fixed}
                onChange={(e) => setBrain({ cli_effort: e.target.value })}
              >
                <option value="">{cliEffortSpec.fixed ? "モデル固定（指定不可）" : "CLI 既定"}</option>
                {cliEffortOptions.map((x) => (
                  <option key={x} value={x}>
                    {x}
                  </option>
                ))}
              </select>
            </label>
            <label>
              <span>無応答タイムアウト（秒・0で無制限）</span>
              <input
                type="number"
                min={0}
                value={b.cli_timeout_secs}
                onChange={(e) => setBrain({ cli_timeout_secs: Math.max(0, Number(e.target.value) || 0) })}
              />
            </label>
            <p className="wide command-preview">
              実行コマンド: <code data-testid="cli-preview">{cliPreview}</code>
            </p>
          </div>
        )}

        {b.provider === "anthropic_api" && (
          <div className="form-grid">
            <label className="wide">
              <span>
                <KeyRound size={12} aria-hidden="true" /> Anthropic API キー
                <em className={`key-source src-${view.anthropic_key_source}`}>{SOURCE_LABEL[view.anthropic_key_source]}</em>
              </span>
              <input
                type="password"
                aria-label="Anthropic API キー"
                autoComplete="off"
                placeholder="sk-ant-...（空欄なら環境変数 ANTHROPIC_API_KEY）"
                value={anthropicKey}
                onChange={(e) => setAnthropicKey(e.target.value)}
              />
            </label>
            <label>
              <span>モデル</span>
              <ModelSelect
                ariaLabel="Anthropic モデル"
                value={b.anthropic_model}
                options={claudeApiModels(catalog.claude)}
                customPlaceholder="例: claude-opus-5-5"
                onChange={(v) => setBrain({ anthropic_model: v })}
              />
            </label>
            <label>
              <span>effort</span>
              <select value={b.api_effort} onChange={(e) => setBrain({ api_effort: e.target.value })}>
                {EFFORTS.map((x) => (
                  <option key={x} value={x}>
                    {x}
                  </option>
                ))}
              </select>
            </label>
          </div>
        )}

        {b.provider === "openai_api" && (
          <div className="form-grid">
            <label className="wide">
              <span>
                <KeyRound size={12} aria-hidden="true" /> OpenAI API キー
                <em className={`key-source src-${view.openai_key_source}`}>{SOURCE_LABEL[view.openai_key_source]}</em>
              </span>
              <input
                type="password"
                aria-label="OpenAI API キー"
                autoComplete="off"
                placeholder="sk-...（空欄なら環境変数 OPENAI_API_KEY）"
                value={openaiKey}
                onChange={(e) => setOpenaiKey(e.target.value)}
              />
            </label>
            <label>
              <span>モデル</span>
              <ModelSelect
                ariaLabel="OpenAI モデル"
                value={b.openai_model}
                options={catalog.codex}
                customPlaceholder="例: gpt-6.1-sol"
                onChange={(v) => setBrain({ openai_model: v })}
              />
            </label>
            <label>
              <span>effort</span>
              <select value={b.api_effort} onChange={(e) => setBrain({ api_effort: e.target.value })}>
                {EFFORTS.map((x) => (
                  <option key={x} value={x}>
                    {x}
                  </option>
                ))}
              </select>
            </label>
          </div>
        )}

        <div className="form-grid">
          <label>
            <span>診断役モデル（詰まりカードの診断）</span>
            <ModelSelect
              ariaLabel="診断役モデル"
              value={b.diagnosis_model ?? ""}
              options={catalog.claude}
              allowDefault={true}
              defaultLabel="俯瞰モデル（既定: Claude Opus）を使用"
              customPlaceholder="例: claude-opus-5-5"
              onChange={(v) => setBrain({ diagnosis_model: v.trim() ? v : null })}
            />
          </label>
          <label>
            <span>判定役モデル（並列レースの差分審査）</span>
            <ModelSelect
              ariaLabel="判定役モデル"
              value={b.judge_model ?? ""}
              options={catalog.claude}
              allowDefault={true}
              defaultLabel="俯瞰モデル（既定: Claude Opus）を使用"
              customPlaceholder="例: claude-opus-5-5"
              onChange={(v) => setBrain({ judge_model: v.trim() ? v : null })}
            />
          </label>
        </div>

        <label className="check-row">
          <input
            type="checkbox"
            checked={b.fallback_to_deterministic}
            onChange={(e) => setBrain({ fallback_to_deterministic: e.target.checked })}
          />
          脳が応答しないときは決定論モードで続行する
        </label>
        <label className="check-row">
          <input
            type="checkbox"
            checked={draft.clarify_before_plan ?? true}
            onChange={(e) => setTop({ clarify_before_plan: e.target.checked })}
          />
          設計前に曖昧な仕様・大きな分岐があれば選択肢付きで事前確認する（質問数の上限なし）
        </label>
        <p className="muted check-hint">
          オンにすると、開発依頼の仕様に解釈の余地があるときだけプラン作成前にヒアリングし、回答を設計判断として自動記録します（毎回「スキップしてお任せ」も可能）。
        </p>
      </section>

      <section className="settings-card">
        <header className="settings-card-head-split">
          <div className="settings-card-head-main">
            <Bot size={16} aria-hidden="true" />
            <div>
              <h3>作業エージェント</h3>
              <p className="muted">俯瞰エージェントがタスクを振り分ける CLI とモデル・effort を設定します。</p>
            </div>
          </div>
          <button
            type="button"
            className="btn ghost sm"
            onClick={refreshModels}
            disabled={loadingModels}
            title="ローカル CLI（agy models / Codex キャッシュ）から最新モデル一覧を取得"
          >
            <RefreshCw size={13} className={loadingModels ? "spin" : undefined} aria-hidden="true" />
            モデル一覧を再取得
          </button>
        </header>
        <div className="worker-toggles">
          {(["claude", "codex", "agy"] as WorkerKind[]).map((w) => {
            const on = draft.workers.enabled.includes(w);
            const meta = WORKER_META[w];
            const binKey = `${w}_binary` as const;
            const modelValue =
              w === "claude"
                ? draft.workers.claude_model
                : w === "codex"
                  ? (draft.workers.codex_model ?? "")
                  : (draft.workers.agy_model ?? "");
            const effortValue =
              w === "claude"
                ? draft.workers.claude_effort
                : w === "codex"
                  ? (draft.workers.codex_effort ?? "")
                  : (draft.workers.agy_effort ?? "");
            const effortSpec = effortsForModel(modelValue, catalog[w], meta.efforts);
            const effortOptions =
              !effortSpec.fixed && effortValue && !effortSpec.choices.includes(effortValue)
                ? [effortValue, ...effortSpec.choices]
                : effortSpec.choices;
            const setModel = (value: string) => {
              const nextSpec = effortsForModel(value, catalog[w], meta.efforts);
              const clearEffort = nextSpec.fixed || (effortValue !== "" && !nextSpec.choices.includes(effortValue));
              if (w === "claude") {
                setWorkers(clearEffort ? { claude_model: value, claude_effort: "" } : { claude_model: value });
              } else if (w === "codex") {
                setWorkers(
                  clearEffort ? { codex_model: value || null, codex_effort: null } : { codex_model: value || null },
                );
              } else {
                setWorkers(
                  clearEffort ? { agy_model: value || null, agy_effort: null } : { agy_model: value || null },
                );
              }
            };
            const setEffort = (value: string) => {
              if (w === "claude") setWorkers({ claude_effort: value });
              else if (w === "codex") setWorkers({ codex_effort: value || null });
              else setWorkers({ agy_effort: value || null });
            };
            return (
              <div key={w} className={on ? "worker-toggle on" : "worker-toggle"}>
                <div className="worker-head">
                  <label className="check-row">
                    <input
                      type="checkbox"
                      aria-label={`${w} を有効にする`}
                      checked={on}
                      onChange={(e) =>
                        setWorkers({
                          enabled: e.target.checked
                            ? [...draft.workers.enabled, w]
                            : draft.workers.enabled.filter((x) => x !== w),
                        })
                      }
                    />
                    <span className={`agent-badge agent-${w}`}>
                      <span className="agent-dot" aria-hidden="true" />
                      {w}
                    </span>
                  </label>
                  <span className="worker-role">{meta.role}</span>
                </div>
                <label className="worker-field">
                  <span>コマンド</span>
                  <input
                    aria-label={`${w} のコマンド`}
                    value={draft.workers[binKey]}
                    onChange={(e) => setWorkers({ [binKey]: e.target.value } as Partial<KantokuSettings["workers"]>)}
                  />
                </label>
                <label className="worker-field">
                  <span>モデル</span>
                  <ModelSelect
                    ariaLabel={`${w} のモデル`}
                    value={modelValue}
                    options={catalog[w]}
                    allowDefault={true}
                    defaultLabel="CLI 既定"
                    customPlaceholder={meta.customPlaceholder}
                    onChange={setModel}
                  />
                </label>
                <label className="worker-field">
                  <span>effort</span>
                  <select
                    aria-label={`${w} の effort`}
                    value={effortSpec.fixed ? "" : effortValue}
                    disabled={effortSpec.fixed}
                    onChange={(e) => setEffort(e.target.value)}
                  >
                    <option value="">{effortSpec.fixed ? "モデル固定（指定不可）" : "CLI 既定"}</option>
                    {effortOptions.map((x) => (
                      <option key={x} value={x}>
                        {x}
                      </option>
                    ))}
                  </select>
                </label>
                <p className="worker-preview">
                  <code data-testid={`worker-preview-${w}`}>{workerCommandPreview(w, draft.workers)}</code>
                </p>
              </div>
            );
          })}
        </div>
        <div className="form-grid worker-extra-grid">
          <label>
            <span>実装ワーカー既定</span>
            <select
              aria-label="実装ワーカー既定"
              value={draft.workers.default_implementer ?? "agy"}
              onChange={(e) => setWorkers({ default_implementer: e.target.value as WorkerKind })}
            >
              <option value="agy">agy（Gemini・既定）</option>
              <option value="claude">claude（Claude Code）</option>
              <option value="codex">codex（Codex CLI）</option>
            </select>
          </label>
          <label>
            <span>無応答タイムアウト（秒・出力中は上限なし／0で無制限）</span>
            <input
              type="number"
              min={0}
              aria-label="作業エージェントのタイムアウト（秒）"
              value={draft.workers.timeout_secs}
              onChange={(e) => setWorkers({ timeout_secs: Math.max(0, Number(e.target.value) || 0) })}
            />
          </label>
        </div>
      </section>

      <section className="settings-card">
        <header className="settings-card-head-split">
          <div className="settings-card-head-main">
            <Server size={16} aria-hidden="true" />
            <div>
              <h3>実行モード・バックグラウンド常駐</h3>
              <p className="muted">アプリを閉じても自律開発を止めずに回し続けたい場合は、バックグラウンド常駐（デーモン）へ切り替えられます。</p>
            </div>
          </div>
          <button
            type="button"
            className="btn ghost sm"
            onClick={refreshDaemon}
            disabled={daemonBusy !== null}
            title="デーモンの稼働状態を更新"
          >
            <RefreshCw size={13} aria-hidden="true" />
            状態を更新
          </button>
        </header>
        <div className="execution-mode-grid" role="radiogroup" aria-label="自律実行モード">
          {(
            [
              {
                id: "in_app" as ExecutionMode,
                title: "アプリ内実行（既定）",
                sub: "Kantoku.app 内で実行します。終了時に子プロセスも安全終了し、次回起動時に途中から再開できます。",
                icon: Laptop,
              },
              {
                id: "daemon" as ExecutionMode,
                title: "バックグラウンド常駐（デーモン）",
                sub: "裏の常駐プロセス（kantoku --daemon）で実行します。アプリを閉じたり落ちたりしても作業が止まらず、再起動で進捗に再接続します。",
                icon: Server,
              },
            ] as const
          ).map((m) => {
            const Icon = m.icon;
            const on = (draft.execution_mode ?? "in_app") === m.id;
            return (
              <label key={m.id} className={on ? "provider-card on" : "provider-card"}>
                <input
                  type="radio"
                  name="execution_mode"
                  value={m.id}
                  checked={on}
                  onChange={() => setTop({ execution_mode: m.id })}
                />
                <Icon size={18} aria-hidden="true" />
                <span className="provider-title">{m.title}</span>
                <span className="provider-sub">{m.sub}</span>
              </label>
            );
          })}
        </div>

        {daemon && (
          <div className="daemon-panel" data-testid="daemon-panel">
            <div className="daemon-status-row">
              <span className={`daemon-pill ${daemon.running ? "on" : "off"}`} data-testid="daemon-running-badge">
                <span className="daemon-dot" aria-hidden="true" />
                {daemon.running ? `稼働中${daemon.pid ? ` (PID ${daemon.pid})` : ""}` : "停止中"}
              </span>
              <span className={`daemon-pill ${daemon.installed ? "installed" : "off"}`} data-testid="daemon-installed-badge">
                {daemon.installed ? "launchd 登録済み（ログイン時自動起動）" : "launchd 未インストール"}
              </span>
              {daemon.running && daemon.stale_binary && (
                <span className="daemon-pill warn" data-testid="daemon-stale-badge">
                  古いバイナリで稼働中（再起動推奨）
                </span>
              )}
              {daemon.running && (
                <span className="muted daemon-plans-count">実行中プラン: {daemon.running_plans.length} 件</span>
              )}
            </div>
            <div className="daemon-actions">
              {daemon.running && daemon.stale_binary && (
                <button
                  type="button"
                  className="btn primary sm"
                  disabled={daemonBusy !== null}
                  onClick={() =>
                    void runDaemonAction("start", async () => {
                      await api.stopDaemon();
                      return api.startDaemon();
                    })
                  }
                >
                  {daemonBusy === "start" ? (
                    <Loader2 size={13} className="spin" aria-hidden="true" />
                  ) : (
                    <RefreshCw size={13} aria-hidden="true" />
                  )}
                  最新バイナリで再起動
                </button>
              )}
              {!daemon.installed ? (
                <button
                  type="button"
                  className={(draft.execution_mode ?? "in_app") === "daemon" ? "btn primary sm" : "btn sm"}
                  disabled={daemonBusy !== null || !daemon.supported}
                  onClick={() => void runDaemonAction("install", () => api.installDaemon())}
                >
                  {daemonBusy === "install" ? (
                    <Loader2 size={13} className="spin" aria-hidden="true" />
                  ) : (
                    <Download size={13} aria-hidden="true" />
                  )}
                  デーモンをインストールして起動（launchd）
                </button>
              ) : (
                <button
                  type="button"
                  className="btn ghost sm"
                  disabled={daemonBusy !== null}
                  onClick={() => void runDaemonAction("uninstall", () => api.uninstallDaemon())}
                >
                  {daemonBusy === "uninstall" ? (
                    <Loader2 size={13} className="spin" aria-hidden="true" />
                  ) : (
                    <Trash2 size={13} aria-hidden="true" />
                  )}
                  launchd からアンインストール
                </button>
              )}
              {!daemon.running ? (
                <button
                  type="button"
                  className="btn sm"
                  disabled={daemonBusy !== null || !daemon.supported}
                  onClick={() => void runDaemonAction("start", () => api.startDaemon())}
                >
                  {daemonBusy === "start" ? (
                    <Loader2 size={13} className="spin" aria-hidden="true" />
                  ) : (
                    <Play size={13} aria-hidden="true" />
                  )}
                  {daemon.installed ? "デーモンを起動" : "一時起動（launchd 登録なし）"}
                </button>
              ) : (
                <button
                  type="button"
                  className="btn ghost sm"
                  disabled={daemonBusy !== null}
                  onClick={() => void runDaemonAction("stop", () => api.stopDaemon())}
                >
                  {daemonBusy === "stop" ? (
                    <Loader2 size={13} className="spin" aria-hidden="true" />
                  ) : (
                    <Square size={13} aria-hidden="true" />
                  )}
                  デーモンを停止
                </button>
              )}
            </div>
            {daemonError && (
              <p className="form-error" role="alert">
                {daemonError}
              </p>
            )}
            <p className="daemon-paths muted">
              ログ: <code>{daemon.log_path}</code>
              {daemon.plist_path && (
                <>
                  {" / "}launchd: <code>{daemon.plist_path}</code>
                </>
              )}
            </p>
          </div>
        )}
      </section>

      <section className="settings-card" data-testid="parallel-parts-settings">
        <header>
          <Layers size={16} aria-hidden="true" />
          <div>
            <h3>パーツ並列開発（実験機能）</h3>
            <p className="muted">
              シナリオを細かくパーツに自動分割し、git worktree
              で隔離しながら並列に実装＆単体テスト→全パーツ完了後にシナリオテストを実行します。
            </p>
          </div>
        </header>
        <label className="check-row">
          <input
            type="checkbox"
            checked={draft.parallel_parts_mode ?? true}
            onChange={(e) => setTop({ parallel_parts_mode: e.target.checked })}
          />
          新規プランでパーツ並列開発を既定で有効にする
        </label>
        <div className="form-grid">
          <label>
            <span>エージェントの最大並列数（1〜16）</span>
            <input
              type="number"
              min={1}
              max={16}
              aria-label="エージェントの最大並列数"
              value={draft.max_parallel_workers ?? 3}
              onChange={(e) => setTop({ max_parallel_workers: Math.max(1, Math.min(16, Number(e.target.value) || 1)) })}
            />
          </label>
        </div>
        <p className="muted check-hint">
          同時に動かすエージェント数の上限です。分割されるパーツ数自体に上限はありません（承認前のプランカードでも個別に変更できます）。
        </p>
        <label className="check-row">
          <input
            type="checkbox"
            checked={draft.require_part_approval ?? false}
            onChange={(e) => setTop({ require_part_approval: e.target.checked })}
          />
          パーツごとにユーザー確認（OK／修正指示）を挟む（既定）
        </label>
        <p className="muted check-hint">
          オンにすると、各パーツの単体テスト通過後に「パーツボード」で確認待ちになります。確認中も独立した他パーツは止まらず並列開発が続きます。
        </p>
      </section>

      <section className="settings-card">
        <header>
          <Workflow size={16} aria-hidden="true" />
          <div>
            <h3>Daihon</h3>
            <p className="muted">シナリオ駆動の開発ハーネスとの連携設定です。</p>
          </div>
        </header>
        <div className="form-grid">
          <label className="wide">
            <span>daihon コマンドのパス</span>
            <input aria-label="daihon コマンドのパス" value={draft.daihon_binary} onChange={(e) => setTop({ daihon_binary: e.target.value })} />
          </label>
          <label>
            <span>軌道修正の上限回数</span>
            <input
              type="number"
              min={0}
              max={10}
              value={draft.max_course_corrections}
              onChange={(e) => setTop({ max_course_corrections: Number(e.target.value) || 0 })}
            />
          </label>
          <label>
            <span>検証コマンドのタイムアウト（秒）</span>
            <input
              type="number"
              min={10}
              value={draft.verify_timeout_secs}
              onChange={(e) => setTop({ verify_timeout_secs: Number(e.target.value) || 0 })}
            />
          </label>
        </div>
        <label className="check-row">
          <input
            type="checkbox"
            checked={draft.daihon_auto_sync ?? true}
            onChange={(e) => setTop({ daihon_auto_sync: e.target.checked })}
          />
          プラン承認時に Daihon を自動初期化・台本（シナリオ／ト書き）へ自動登録する
        </label>
        <p className="muted check-hint">
          既存の .daihon.toml やシナリオファイルは変更しません。オンのときは daihon register を別途実行する必要はありません。
        </p>
        <label className="check-row">
          <input
            type="checkbox"
            checked={draft.daihon_watch_after_plan}
            onChange={(e) => setTop({ daihon_watch_after_plan: e.target.checked })}
          />
          自律実行の完了後に daihon watch を自動実行する
        </label>
      </section>

      <section className="settings-card" data-testid="notify-settings">
        <header>
          <Bell size={16} aria-hidden="true" />
          <div>
            <h3>通知・スマホ連携（Daihon ＆ Kantoku / ntfy）</h3>
            <p className="muted">
              設計前の質問・パーツ確認待ち・Daihon の全ステップ通過通知をスマホの ntfy アプリへ送り、そのまま返信で回答・承認できます。
            </p>
          </div>
        </header>
        <label className="check-row">
          <input
            type="checkbox"
            aria-label="ntfy スマホ通知を有効にする"
            checked={notify.enabled}
            onChange={(e) => setNotify({ enabled: e.target.checked })}
          />
          ntfy でスマホ通知・返信連携を有効にする
        </label>
        <div className="form-grid">
          <label>
            <span>ntfy サーバー URL</span>
            <input
              aria-label="ntfy サーバー URL"
              placeholder="https://ntfy.sh"
              value={notify.ntfy_url}
              onChange={(e) => setNotify({ ntfy_url: e.target.value })}
            />
          </label>
          <label>
            <span>
              <Smartphone size={12} aria-hidden="true" /> トピック名（DAIHON_NTFY_TOPIC と共有）
              <em className={`key-source src-${view.notify_topic_source ?? "none"}`}>
                {SOURCE_LABEL[view.notify_topic_source ?? "none"]}
              </em>
            </span>
            <input
              aria-label="ntfy トピック名"
              placeholder="例: my-secret-daihon-topic（空欄なら環境変数 DAIHON_NTFY_TOPIC）"
              value={notify.topic ?? ""}
              onChange={(e) => setNotify({ topic: e.target.value || null })}
            />
          </label>
          <label>
            <span>返信受信用トピック（任意）</span>
            <input
              aria-label="返信受信用トピック"
              placeholder="空欄なら上のトピックで送受信（既定）"
              value={notify.reply_topic ?? ""}
              onChange={(e) => setNotify({ reply_topic: e.target.value || null })}
            />
          </label>
          <label>
            <span>
              <KeyRound size={12} aria-hidden="true" /> 認証トークン（任意）
              <em className={`key-source src-${view.notify_token_source ?? "none"}`}>
                {SOURCE_LABEL[view.notify_token_source ?? "none"]}
              </em>
            </span>
            <input
              type="password"
              aria-label="ntfy 認証トークン"
              autoComplete="off"
              placeholder="tk_...（自前サーバーや保護トピック用・空欄なら不要）"
              value={notifyToken}
              onChange={(e) => {
                setNotifyToken(e.target.value);
                setSaved(false);
                setSavedToast(false);
                setNotifyTestMsg(null);
              }}
            />
          </label>
        </div>
        <div className="notify-event-checks">
          <label className="check-row">
            <input
              type="checkbox"
              checked={notify.on_question}
              onChange={(e) => setNotify({ on_question: e.target.checked })}
            />
            設計前の確認質問・作業中のブロッカー質問をスマホへ通知する（スマホから返信で回答可能）
          </label>
          <label className="check-row">
            <input
              type="checkbox"
              checked={notify.on_part_review}
              onChange={(e) => setNotify({ on_part_review: e.target.checked })}
            />
            パーツ確認待ち（OK／修正指示）をスマホへ通知する
          </label>
          <label className="check-row">
            <input
              type="checkbox"
              checked={notify.on_daihon_pass}
              onChange={(e) => setNotify({ on_daihon_pass: e.target.checked })}
            />
            Daihon シナリオが全ステップ通過したときに通知する（このトピックを DAIHON_NTFY_TOPIC として引き継ぎ）
          </label>
        </div>
        <div className="notify-test-bar">
          <button
            type="button"
            className="btn ghost sm"
            data-testid="send-test-notify"
            disabled={notifyTesting || busy}
            onClick={() => void sendTestNotify()}
          >
            {notifyTesting ? <Loader2 size={13} className="spin" aria-hidden="true" /> : <Send size={13} aria-hidden="true" />}
            テスト通知を送る
          </button>
          <span className="muted small">
            スマホの ntfy アプリで同じトピックを購読すると通知が届き、そのままメッセージ送信するだけで回答できます（例: <code>おすすめ</code> / <code>1, 2</code> / <code>OK</code>）。
          </span>
        </div>
        {notifyTestMsg && (
          <p className={notifyTestMsg.ok ? "saved-note" : "form-error"} role="status" data-testid="notify-test-result">
            {notifyTestMsg.text}
          </p>
        )}
      </section>

      <div className="settings-actions" ref={actionsRef}>
        {error && (
          <p className="form-error" role="alert">
            {error}
          </p>
        )}
        {saved && (
          <p className="saved-note" role="status">
            保存しました
          </p>
        )}
        <button type="submit" className="btn primary" disabled={busy}>
          {busy ? <Loader2 size={14} className="spin" aria-hidden="true" /> : <Save size={14} aria-hidden="true" />}
          設定を保存
        </button>
      </div>

      {showFloatingBar && (
        <div className="settings-floating-save" role="region" aria-label="未保存の設定" data-testid="floating-save-bar">
          {error ? (
            <p className="form-error" role="alert">
              {error}
            </p>
          ) : isDirty ? (
            <span className="unsaved-indicator">
              <span className="unsaved-dot" aria-hidden="true" />
              未保存の変更があります
            </span>
          ) : (
            <span className="saved-note floating-saved" role="status">
              <Check size={14} aria-hidden="true" />
              保存しました
            </span>
          )}
          {(isDirty || Boolean(error)) && (
            <button type="submit" className="btn primary" disabled={busy}>
              {busy ? <Loader2 size={14} className="spin" aria-hidden="true" /> : <Save size={14} aria-hidden="true" />}
              設定を保存
            </button>
          )}
        </div>
      )}
    </form>
  );
}

function structuredCloneSafe<T>(v: T): T {
  return JSON.parse(JSON.stringify(v)) as T;
}
