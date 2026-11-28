import { useState } from "react";
import {
  Database,
  FolderGit2,
  Layers,
  MessageSquare,
  MessagesSquare,
  Network,
  Plus,
  Settings,
  SquarePen,
  Workflow,
} from "lucide-react";
import type { Project, Session } from "../api";
import kantokuLogo from "../assets/kantoku-logo.png";
import kantokuLogoDark from "../assets/kantoku-logo-dark.png";
import ProjectForm from "./ProjectForm";

export type ViewId = "chat" | "parts" | "graph" | "memory" | "daihon" | "settings";

export interface NavItem {
  id: ViewId;
  label: string;
  sub: string;
  icon: typeof MessageSquare;
  description: string;
}

export const NAV_ITEMS: NavItem[] = [
  {
    id: "chat",
    label: "俯瞰チャット",
    sub: "Chat",
    icon: MessageSquare,
    description: "唯一の対話窓口。要望を伝えるとプランニングから自律開発・完了報告まで進めます。",
  },
  {
    id: "parts",
    label: "パーツボード",
    sub: "Parts Board",
    icon: Layers,
    description: "シナリオを分解した各パーツの並列開発・単体検証・ユーザー確認の進捗をひと目で管理します。",
  },
  {
    id: "graph",
    label: "コンテキストグラフ",
    sub: "Context Graph",
    icon: Network,
    description: "プロジェクト・設計決定・用語・Daihon シナリオの繋がりを探索します。",
  },
  {
    id: "memory",
    label: "記憶＆用語",
    sub: "Memory",
    icon: Database,
    description: "プロジェクト横断の設計判断と用語を出典付きで検索・追記します。",
  },
  {
    id: "daihon",
    label: "Daihon＆作業状況",
    sub: "Daihon & Workers",
    icon: Workflow,
    description: "シナリオとト書きの進捗、ドリフト警告、作業エージェントの実行履歴を確認します。",
  },
  {
    id: "settings",
    label: "設定",
    sub: "Settings",
    icon: Settings,
    description: "俯瞰エージェントの脳・並列開発・Daihon の設定を変更します。",
  },
];

interface Props {
  view: ViewId;
  onView: (v: ViewId) => void;
  brain: string;
  connection: "online" | "offline" | "mock";
  projects: Project[];
  currentProjectId: string | null;
  onSelectProject: (id: string) => void;
  onCreateProject: (name: string, rootPath: string | null) => Promise<void>;
  sessions: Session[];
  currentSessionId: string | null;
  onSelectSession: (id: string) => void;
  onNewSession: () => void;
  partsBadge?: { running: number; reviewPending: number };
}

export default function Sidebar(props: Props) {
  const [adding, setAdding] = useState(false);
  const recentSessions = [...props.sessions].reverse().slice(0, 12);
  return (
    <aside className="sidebar" aria-label="サイドバー">
      <div className="sidebar-drag" data-tauri-drag-region />
      <div className="brand-row">
        <h1 className="brand">
          <picture className="brand-logo-picture">
            <source srcSet={kantokuLogoDark} media="(prefers-color-scheme: dark)" />
            <img src={kantokuLogo} alt="Kantoku" className="brand-logo" />
          </picture>
        </h1>
        <span
          className={`conn-badge conn-${props.connection}`}
          data-testid="brain-badge"
          title={
            props.connection === "mock"
              ? `ブラウザプレビュー（モック）: ${props.brain}`
              : `俯瞰エージェント: ${props.brain}`
          }
        >
          <span className="conn-dot" aria-hidden="true" />
          {props.brain}
        </span>
      </div>

      <nav aria-label="ビュー切替">
        <ul className="nav-list">
          {NAV_ITEMS.map((item) => {
            const Icon = item.icon;
            const active = item.id === props.view;
            return (
              <li key={item.id}>
                <button
                  type="button"
                  className={active ? "nav-item active" : "nav-item"}
                  aria-pressed={active}
                  onClick={() => props.onView(item.id)}
                >
                  <Icon size={16} aria-hidden="true" />
                  <span>{item.label}</span>
                  {item.id === "parts" && props.partsBadge && props.partsBadge.reviewPending > 0 ? (
                    <span className="nav-badge badge-review" data-testid="nav-parts-review-badge">
                      確認 {props.partsBadge.reviewPending}
                    </span>
                  ) : item.id === "parts" && props.partsBadge && props.partsBadge.running > 0 ? (
                    <span className="nav-badge badge-running" data-testid="nav-parts-running-badge">
                      並列 {props.partsBadge.running}
                    </span>
                  ) : null}
                </button>
              </li>
            );
          })}
        </ul>
      </nav>

      <section className="side-section" aria-label="プロジェクト">
        <header className="side-head">
          <span>プロジェクト</span>
          <button
            type="button"
            className="icon-btn"
            aria-label="新規プロジェクト"
            title="新規プロジェクト"
            onClick={() => setAdding((v) => !v)}
          >
            <Plus size={14} aria-hidden="true" />
          </button>
        </header>
        {adding && (
          <ProjectForm
            compact
            onCancel={() => setAdding(false)}
            onCreate={async (name, root) => {
              await props.onCreateProject(name, root);
              setAdding(false);
            }}
          />
        )}
        <ul className="side-list">
          {props.projects.map((p) => (
            <li key={p.id}>
              <button
                type="button"
                className={p.id === props.currentProjectId ? "side-item active" : "side-item"}
                aria-current={p.id === props.currentProjectId ? "true" : undefined}
                onClick={() => props.onSelectProject(p.id)}
                title={p.root_path ?? undefined}
              >
                <FolderGit2 size={14} aria-hidden="true" />
                <span className="truncate">{p.name}</span>
              </button>
            </li>
          ))}
          {props.projects.length === 0 && !adding && <li className="side-empty">まだプロジェクトがありません</li>}
        </ul>
      </section>

      {props.currentProjectId && (
        <section className="side-section grow" aria-label="セッション">
          <header className="side-head">
            <span>セッション</span>
            <button type="button" className="icon-btn" aria-label="新規セッション" title="新規セッション" onClick={props.onNewSession}>
              <SquarePen size={14} aria-hidden="true" />
            </button>
          </header>
          <ul className="side-list">
            {recentSessions.map((s) => (
              <li key={s.id}>
                <button
                  type="button"
                  className={s.id === props.currentSessionId ? "side-item active" : "side-item"}
                  aria-current={s.id === props.currentSessionId ? "true" : undefined}
                  onClick={() => props.onSelectSession(s.id)}
                >
                  <MessagesSquare size={14} aria-hidden="true" />
                  <span className="truncate">{s.title || "新しい会話"}</span>
                </button>
              </li>
            ))}
            {recentSessions.length === 0 && <li className="side-empty">最初のメッセージで会話が始まります</li>}
          </ul>
        </section>
      )}
    </aside>
  );
}
