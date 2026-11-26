import { useCallback, useEffect, useState, type FormEvent } from "react";
import { BookA, Loader2, Plus, Scale, Search, X } from "lucide-react";
import { errorText, type Decision, type GlossaryTerm, type KantokuApi, type Project, type SearchHit } from "../api";
import { formatDate } from "../components/CitationCards";

interface Props {
  api: KantokuApi;
  projects: Project[];
  currentProjectId: string | null;
}

const HIT_LABEL: Record<string, string> = { term: "用語", decision: "設計判断", project: "プロジェクト", message: "会話" };

type Tab = "decisions" | "terms";
type FormKind = "decision" | "term" | null;

/** Cross-project memory: live search with provenance, ADR list, glossary, manual entries. */
export default function MemoryView({ api, projects, currentProjectId }: Props) {
  const [query, setQuery] = useState("");
  const [hits, setHits] = useState<SearchHit[] | null>(null);
  const [searching, setSearching] = useState(false);
  const [scope, setScope] = useState<string>("");
  const [tab, setTab] = useState<Tab>("decisions");
  const [decisions, setDecisions] = useState<Decision[]>([]);
  const [terms, setTerms] = useState<GlossaryTerm[]>([]);
  const [form, setForm] = useState<FormKind>(null);
  const [error, setError] = useState<string | null>(null);
  const [saved, setSaved] = useState<string | null>(null);

  const projectName = (id: string) => projects.find((p) => p.id === id)?.name ?? id;

  const reload = useCallback(async () => {
    try {
      const pid = scope || null;
      const [d, t] = await Promise.all([api.listDecisions(pid), api.listTerms(pid)]);
      setDecisions(d);
      setTerms(t);
    } catch (e) {
      setError(errorText(e));
    }
  }, [api, scope]);

  useEffect(() => {
    void reload();
  }, [reload]);

  // Live search (debounced).
  useEffect(() => {
    const q = query.trim();
    if (!q) {
      setHits(null);
      return;
    }
    let cancelled = false;
    setSearching(true);
    const timer = setTimeout(async () => {
      try {
        const res = await api.searchMemory(q, currentProjectId, 20);
        if (!cancelled) setHits(res);
      } catch (e) {
        if (!cancelled) setError(errorText(e));
      } finally {
        if (!cancelled) setSearching(false);
      }
    }, 180);
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [api, query, currentProjectId]);

  return (
    <section className="memory-view" aria-label="記憶と用語">
      <div className="memory-search">
        <Search size={16} aria-hidden="true" />
        <input
          type="search"
          aria-label="記憶を横断検索"
          placeholder="用語・設計判断・会話をプロジェクト横断で検索（例: ト書き、SQLite）"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
        />
        {searching && <Loader2 size={15} className="spin" aria-hidden="true" />}
      </div>

      {error && (
        <p className="banner error" role="alert">
          {error}
        </p>
      )}
      {saved && (
        <p className="banner success" role="status">
          {saved}
        </p>
      )}

      {hits !== null && (
        <section className="search-results" aria-label="検索結果">
          <h3 className="section-title">検索結果（{hits.length} 件）</h3>
          {hits.length === 0 && <p className="muted">該当する記録はありません。</p>}
          <ul className="card-list">
            {hits.map((h) => (
              <li key={`${h.kind}:${h.id}`} className="memory-card" data-testid="search-hit">
                <div className="memory-card-head">
                  <span className={`chip chip-kind kind-${h.kind}`}>{HIT_LABEL[h.kind] ?? h.kind}</span>
                  <strong>{h.title}</strong>
                  <span className="chip chip-project">{h.project_name}</span>
                </div>
                <p>{h.body}</p>
                {h.context && <p className="memory-context">背景: {h.context}</p>}
                {h.tradeoffs && <p className="memory-context">トレードオフ: {h.tradeoffs}</p>}
                <p className="memory-source">
                  出典: <code>{h.source_ref}</code> · {formatDate(h.recorded_at)}
                </p>
              </li>
            ))}
          </ul>
        </section>
      )}

      <div className="memory-toolbar">
        <div className="segmented" role="tablist" aria-label="記録の種類">
          <button type="button" role="tab" aria-selected={tab === "decisions"} className={tab === "decisions" ? "on" : ""} onClick={() => setTab("decisions")}>
            <Scale size={13} aria-hidden="true" /> 設計判断（{decisions.length}）
          </button>
          <button type="button" role="tab" aria-selected={tab === "terms"} className={tab === "terms" ? "on" : ""} onClick={() => setTab("terms")}>
            <BookA size={13} aria-hidden="true" /> 用語辞典（{terms.length}）
          </button>
        </div>
        <select aria-label="表示するプロジェクト" value={scope} onChange={(e) => setScope(e.target.value)}>
          <option value="">全プロジェクト</option>
          {projects.map((p) => (
            <option key={p.id} value={p.id}>
              {p.name}
            </option>
          ))}
        </select>
        <div className="spacer" />
        <button type="button" className="btn" onClick={() => setForm(form === "decision" ? null : "decision")}>
          <Plus size={14} aria-hidden="true" /> 設計判断を追加
        </button>
        <button type="button" className="btn" onClick={() => setForm(form === "term" ? null : "term")}>
          <Plus size={14} aria-hidden="true" /> 用語を追加
        </button>
      </div>

      {form && (
        <EntryForm
          kind={form}
          projects={projects}
          defaultProjectId={currentProjectId ?? projects[0]?.id ?? ""}
          onCancel={() => setForm(null)}
          onSubmit={async (v) => {
            if (form === "decision") {
              await api.recordDecision({
                project_id: v.projectId,
                session_id: null,
                title: v.title,
                conclusion: v.body,
                rationale: v.context || null,
                tradeoffs: v.extra || null,
                source_ref: v.sourceRef || "manual",
              });
              setSaved(`設計判断「${v.title}」を記録しました`);
              setTab("decisions");
            } else {
              await api.recordTerm({
                project_id: v.projectId,
                session_id: null,
                term: v.title,
                meaning: v.body,
                context: v.context || null,
                source_ref: v.sourceRef || "manual",
              });
              setSaved(`用語「${v.title}」を記録しました`);
              setTab("terms");
            }
            setForm(null);
            await reload();
          }}
        />
      )}

      {tab === "decisions" ? (
        <ul className="card-list" aria-label="設計判断一覧">
          {decisions.length === 0 && <li className="muted">設計判断はまだ記録されていません。</li>}
          {decisions.map((d) => (
            <li key={d.id} className="memory-card adr" data-testid="decision-card">
              <div className="memory-card-head">
                <span className="chip chip-kind kind-decision">ADR</span>
                <strong>{d.title}</strong>
                <span className="chip chip-project">{projectName(d.project_id)}</span>
              </div>
              <dl className="adr-fields">
                <div>
                  <dt>結論</dt>
                  <dd>{d.conclusion}</dd>
                </div>
                {d.rationale && (
                  <div>
                    <dt>理由</dt>
                    <dd>{d.rationale}</dd>
                  </div>
                )}
                {d.tradeoffs && (
                  <div>
                    <dt>トレードオフ</dt>
                    <dd>{d.tradeoffs}</dd>
                  </div>
                )}
              </dl>
              <p className="memory-source">
                {d.source_ref && (
                  <>
                    出典: <code>{d.source_ref}</code> ·{" "}
                  </>
                )}
                {formatDate(d.created_at)}
              </p>
            </li>
          ))}
        </ul>
      ) : (
        <ul className="card-list glossary" aria-label="用語一覧">
          {terms.length === 0 && <li className="muted">用語はまだ記録されていません。</li>}
          {terms.map((t) => (
            <li key={t.id} className="memory-card" data-testid="term-card">
              <div className="memory-card-head">
                <span className="chip chip-kind kind-term">用語</span>
                <strong>{t.term}</strong>
                <span className="chip chip-project">{projectName(t.project_id)}</span>
              </div>
              <p>{t.meaning}</p>
              {t.context && <p className="memory-context">背景: {t.context}</p>}
              <p className="memory-source">
                {t.source_ref && (
                  <>
                    出典: <code>{t.source_ref}</code> ·{" "}
                  </>
                )}
                {formatDate(t.updated_at)}
              </p>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

interface EntryValues {
  projectId: string;
  title: string;
  body: string;
  context: string;
  extra: string;
  sourceRef: string;
}

function EntryForm({
  kind,
  projects,
  defaultProjectId,
  onSubmit,
  onCancel,
}: {
  kind: "decision" | "term";
  projects: Project[];
  defaultProjectId: string;
  onSubmit: (v: EntryValues) => Promise<void>;
  onCancel: () => void;
}) {
  const [v, setV] = useState<EntryValues>({ projectId: defaultProjectId, title: "", body: "", context: "", extra: "", sourceRef: "" });
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const set = (k: keyof EntryValues) => (e: { target: { value: string } }) => setV((p) => ({ ...p, [k]: e.target.value }));
  const isDecision = kind === "decision";

  async function submit(e: FormEvent) {
    e.preventDefault();
    if (!v.projectId || !v.title.trim() || !v.body.trim()) {
      setError(isDecision ? "プロジェクト・タイトル・結論は必須です" : "プロジェクト・用語・意味は必須です");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await onSubmit({ ...v, title: v.title.trim(), body: v.body.trim() });
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <form className="entry-form card" onSubmit={submit} aria-label={isDecision ? "設計判断の追加" : "用語の追加"}>
      <header>
        <h3>{isDecision ? "設計判断（ADR）を追加" : "用語を追加"}</h3>
        <button type="button" className="icon-btn" aria-label="フォームを閉じる" onClick={onCancel}>
          <X size={14} aria-hidden="true" />
        </button>
      </header>
      <div className="form-grid">
        <label>
          <span>プロジェクト</span>
          <select value={v.projectId} onChange={set("projectId")}>
            {projects.map((p) => (
              <option key={p.id} value={p.id}>
                {p.name}
              </option>
            ))}
          </select>
        </label>
        <label>
          <span>{isDecision ? "タイトル" : "用語"}</span>
          <input value={v.title} onChange={set("title")} />
        </label>
        <label className="wide">
          <span>{isDecision ? "結論" : "意味"}</span>
          <textarea rows={2} value={v.body} onChange={set("body")} />
        </label>
        <label className="wide">
          <span>{isDecision ? "理由・背景" : "背景・文脈"}</span>
          <textarea rows={2} value={v.context} onChange={set("context")} />
        </label>
        {isDecision && (
          <label className="wide">
            <span>トレードオフ</span>
            <input value={v.extra} onChange={set("extra")} />
          </label>
        )}
        <label className="wide">
          <span>参照元（任意。例: scenario:xxx / decision:yyy / ファイルパス）</span>
          <input value={v.sourceRef} onChange={set("sourceRef")} />
        </label>
      </div>
      {error && (
        <p className="form-error" role="alert">
          {error}
        </p>
      )}
      <div className="form-actions">
        <button type="button" className="btn ghost" onClick={onCancel}>
          キャンセル
        </button>
        <button type="submit" className="btn primary" disabled={busy}>
          {busy && <Loader2 size={14} className="spin" aria-hidden="true" />}
          記録する
        </button>
      </div>
    </form>
  );
}
