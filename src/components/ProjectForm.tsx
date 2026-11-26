import { useState, type FormEvent } from "react";
import { FolderPlus, Loader2 } from "lucide-react";

interface Props {
  onCreate: (name: string, rootPath: string | null) => Promise<void>;
  onCancel?: () => void;
  compact?: boolean;
}

/** Name + local repository path form used by the sidebar and onboarding. */
export default function ProjectForm({ onCreate, onCancel, compact = false }: Props) {
  const [name, setName] = useState("");
  const [root, setRoot] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function submit(e: FormEvent) {
    e.preventDefault();
    if (!name.trim()) {
      setError("プロジェクト名を入力してください");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await onCreate(name.trim(), root.trim() || null);
      setName("");
      setRoot("");
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <form className={compact ? "project-form compact" : "project-form"} onSubmit={submit} aria-label="新規プロジェクト">
      <label>
        <span>プロジェクト名</span>
        <input value={name} onChange={(e) => setName(e.target.value)} placeholder="my-app" autoFocus={compact} />
      </label>
      <label>
        <span>ローカルリポジトリのパス</span>
        <input value={root} onChange={(e) => setRoot(e.target.value)} placeholder="/Users/you/src/my-app" />
      </label>
      {error && (
        <p className="form-error" role="alert">
          {error}
        </p>
      )}
      <div className="form-actions">
        {onCancel && (
          <button type="button" className="btn ghost" onClick={onCancel}>
            キャンセル
          </button>
        )}
        <button type="submit" className="btn primary" disabled={busy}>
          {busy ? <Loader2 size={14} className="spin" aria-hidden="true" /> : <FolderPlus size={14} aria-hidden="true" />}
          追加
        </button>
      </div>
    </form>
  );
}
