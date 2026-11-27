import { useEffect, useState, type FormEvent } from "react";
import { Bot, Cloud, Cpu, KeyRound, Loader2, Save, Terminal, Workflow, WifiOff } from "lucide-react";
import {
  errorText,
  type KantokuApi,
  type KantokuSettings,
  type ProviderKind,
  type SettingsPatch,
  type SettingsView,
  type WorkerKind,
  type WorkerSettings,
} from "../api";

interface Props {
  api: KantokuApi;
  onSaved?: (view: SettingsView) => void;
}

const MASK = "********";
const EFFORTS = ["low", "medium", "high", "xhigh", "max"] as const;
const CODEX_EFFORTS = ["low", "medium", "high", "xhigh"] as const;

const WORKER_META: Record<WorkerKind, { role: string; modelPlaceholder: string; efforts: readonly string[] }> = {
  claude: { role: "設計・複数ファイル実装", modelPlaceholder: "opus（空欄で CLI 既定）", efforts: EFFORTS },
  codex: { role: "テスト・検証・差分修正", modelPlaceholder: "CLI 既定（例: gpt-5.4）", efforts: CODEX_EFFORTS },
  agy: { role: "定型生成・調査・文書", modelPlaceholder: "CLI 既定", efforts: EFFORTS },
};

function workerCommandPreview(w: WorkerKind, workers: WorkerSettings): string {
  if (w === "claude") {
    const parts = [workers.claude_binary.trim() || "claude", "-p", "--permission-mode", "acceptEdits"];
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
  const parts = [workers.agy_binary.trim() || "agy", "--disable-slash-commands", "--mode", "accept-edits"];
  if (workers.agy_model?.trim()) parts.push("--model", workers.agy_model.trim());
  if (workers.agy_effort?.trim()) parts.push("--effort", workers.agy_effort.trim());
  return parts.join(" ");
}

const PROVIDERS: { id: ProviderKind; title: string; sub: string; icon: typeof Terminal }[] = [
  { id: "cli", title: "ローカル CLI", sub: "claude --model opus --effort high（既定）", icon: Terminal },
  { id: "anthropic_api", title: "Anthropic API", sub: "API キーで Claude を直接呼び出す", icon: Cloud },
  { id: "openai_api", title: "OpenAI API", sub: "API キーで OpenAI モデルを呼び出す", icon: Bot },
  { id: "deterministic", title: "オフライン", sub: "LLM を使わない決定論モード（検証用）", icon: WifiOff },
];

const SOURCE_LABEL = { settings: "設定に保存済み", env: "環境変数から取得", none: "未設定" } as const;

/** Overseer brain (CLI vs API), worker CLIs and Daihon settings. */
export default function SettingsScreen({ api, onSaved }: Props) {
  const [view, setView] = useState<SettingsView | null>(null);
  const [draft, setDraft] = useState<KantokuSettings | null>(null);
  const [anthropicKey, setAnthropicKey] = useState("");
  const [openaiKey, setOpenaiKey] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [saved, setSaved] = useState(false);

  function adopt(v: SettingsView) {
    setView(v);
    setDraft(structuredCloneSafe(v.settings));
    setAnthropicKey(v.settings.brain.anthropic_api_key ?? "");
    setOpenaiKey(v.settings.brain.openai_api_key ?? "");
  }

  useEffect(() => {
    api
      .getSettings()
      .then(adopt)
      .catch((e) => setError(errorText(e)));
  }, [api]);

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
  const setBrain = (patch: Partial<KantokuSettings["brain"]>) => {
    setSaved(false);
    setDraft((d) => (d ? { ...d, brain: { ...d.brain, ...patch } } : d));
  };
  const setWorkers = (patch: Partial<KantokuSettings["workers"]>) => {
    setSaved(false);
    setDraft((d) => (d ? { ...d, workers: { ...d.workers, ...patch } } : d));
  };
  const setTop = (patch: Partial<KantokuSettings>) => {
    setSaved(false);
    setDraft((d) => (d ? { ...d, ...patch } : d));
  };

  function keyPatch(value: string, source: string): string | null | undefined {
    if (value === MASK) return undefined; // unchanged
    if (!value.trim()) return source === "settings" ? null : undefined;
    return value.trim();
  }

  async function save(e: FormEvent) {
    e.preventDefault();
    if (!draft || !view) return;
    setBusy(true);
    setError(null);
    try {
      const brain: Partial<KantokuSettings["brain"]> = { ...draft.brain };
      delete brain.anthropic_api_key;
      delete brain.openai_api_key;
      const ak = keyPatch(anthropicKey, view.anthropic_key_source);
      const ok = keyPatch(openaiKey, view.openai_key_source);
      if (ak !== undefined) brain.anthropic_api_key = ak;
      if (ok !== undefined) brain.openai_api_key = ok;
      const opt = (v: string | null | undefined) => {
        const trimmed = (v ?? "").trim();
        return trimmed ? trimmed : null;
      };
      const workers: WorkerSettings = {
        ...draft.workers,
        claude_binary: draft.workers.claude_binary.trim() || "claude",
        claude_model: draft.workers.claude_model.trim(),
        claude_effort: draft.workers.claude_effort.trim(),
        codex_binary: draft.workers.codex_binary.trim() || "codex",
        codex_model: opt(draft.workers.codex_model),
        codex_effort: opt(draft.workers.codex_effort),
        agy_binary: draft.workers.agy_binary.trim() || "agy",
        agy_model: opt(draft.workers.agy_model),
        agy_effort: opt(draft.workers.agy_effort),
      };
      const patch: SettingsPatch = {
        brain,
        workers,
        daihon_binary: draft.daihon_binary,
        daihon_watch_after_plan: draft.daihon_watch_after_plan,
        daihon_auto_sync: draft.daihon_auto_sync,
        max_course_corrections: draft.max_course_corrections,
        verify_timeout_secs: draft.verify_timeout_secs,
      };
      const next = await api.updateSettings(patch);
      adopt(next);
      setSaved(true);
      onSaved?.(next);
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  }

  const cliPreview = [b.cli_binary, "--model", b.cli_model, "--effort", b.cli_effort, ...b.cli_extra_args].join(" ");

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
              <span>CLI コマンド</span>
              <input aria-label="CLI コマンド" value={b.cli_binary} onChange={(e) => setBrain({ cli_binary: e.target.value })} />
            </label>
            <label>
              <span>モデル</span>
              <input aria-label="CLI モデル" value={b.cli_model} onChange={(e) => setBrain({ cli_model: e.target.value })} />
            </label>
            <label>
              <span>effort</span>
              <select aria-label="CLI effort" value={b.cli_effort} onChange={(e) => setBrain({ cli_effort: e.target.value })}>
                {EFFORTS.map((x) => (
                  <option key={x} value={x}>
                    {x}
                  </option>
                ))}
              </select>
            </label>
            <label>
              <span>タイムアウト（秒）</span>
              <input
                type="number"
                min={10}
                value={b.cli_timeout_secs}
                onChange={(e) => setBrain({ cli_timeout_secs: Number(e.target.value) || 0 })}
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
              <input aria-label="Anthropic モデル" value={b.anthropic_model} onChange={(e) => setBrain({ anthropic_model: e.target.value })} />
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
              <input aria-label="OpenAI モデル" value={b.openai_model} onChange={(e) => setBrain({ openai_model: e.target.value })} />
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

        <label className="check-row">
          <input
            type="checkbox"
            checked={b.fallback_to_deterministic}
            onChange={(e) => setBrain({ fallback_to_deterministic: e.target.checked })}
          />
          脳が応答しないときは決定論モードで続行する
        </label>
      </section>

      <section className="settings-card">
        <header>
          <Bot size={16} aria-hidden="true" />
          <div>
            <h3>作業エージェント</h3>
            <p className="muted">俯瞰エージェントがタスクを振り分ける CLI とモデル・effort を設定します。</p>
          </div>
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
            const effortOptions =
              effortValue && !meta.efforts.includes(effortValue) ? [effortValue, ...meta.efforts] : meta.efforts;
            const setModel = (value: string) => {
              if (w === "claude") setWorkers({ claude_model: value });
              else if (w === "codex") setWorkers({ codex_model: value || null });
              else setWorkers({ agy_model: value || null });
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
                  <input
                    aria-label={`${w} のモデル`}
                    placeholder={meta.modelPlaceholder}
                    value={modelValue}
                    onChange={(e) => setModel(e.target.value)}
                  />
                </label>
                <label className="worker-field">
                  <span>effort</span>
                  <select aria-label={`${w} の effort`} value={effortValue} onChange={(e) => setEffort(e.target.value)}>
                    <option value="">CLI 既定</option>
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
            <span>作業エージェントのタイムアウト（秒）</span>
            <input
              type="number"
              min={30}
              aria-label="作業エージェントのタイムアウト（秒）"
              value={draft.workers.timeout_secs}
              onChange={(e) => setWorkers({ timeout_secs: Number(e.target.value) || 0 })}
            />
          </label>
        </div>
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

      <div className="settings-actions">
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
    </form>
  );
}

function structuredCloneSafe<T>(v: T): T {
  return JSON.parse(JSON.stringify(v)) as T;
}
