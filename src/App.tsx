import { useState } from "react";
import { MessageSquare, Network, Database } from "lucide-react";
import ChatView from "./ChatView";
import { tauriApi, type KantokuApi } from "./api";

export type ViewId = "chat" | "graph" | "memory";

interface NavItem {
  id: ViewId;
  label: string;
  icon: typeof MessageSquare;
  description: string;
}

const NAV_ITEMS: NavItem[] = [
  {
    id: "chat",
    label: "俯瞰エージェント",
    icon: MessageSquare,
    description: "唯一の対話窓口。要望を伝えるとプランニングから自律開発まで進めます。",
  },
  {
    id: "graph",
    label: "コンテキストグラフ",
    icon: Network,
    description: "プロジェクト・設計判断・用語・Daihon シナリオの繋がりを探索します。",
  },
  {
    id: "memory",
    label: "記憶",
    icon: Database,
    description: "プロジェクト横断の設計判断と用語を出典付きで参照します。",
  },
];

/**
 * App shell. The chat view talks to the overseer through the IPC commands;
 * the graph and memory views are built in the next milestone.
 */
export default function App({ api = tauriApi }: { api?: KantokuApi }) {
  const [view, setView] = useState<ViewId>("chat");
  const active = NAV_ITEMS.find((item) => item.id === view) ?? NAV_ITEMS[0];

  return (
    <div className="app-shell">
      <aside className="sidebar" aria-label="ナビゲーション">
        <h1 className="brand">Kantoku</h1>
        <nav>
          <ul>
            {NAV_ITEMS.map((item) => {
              const Icon = item.icon;
              return (
                <li key={item.id}>
                  <button
                    type="button"
                    className={item.id === view ? "nav-item active" : "nav-item"}
                    aria-pressed={item.id === view}
                    onClick={() => setView(item.id)}
                  >
                    <Icon size={16} aria-hidden="true" />
                    <span>{item.label}</span>
                  </button>
                </li>
              );
            })}
          </ul>
        </nav>
      </aside>
      <main className="main" aria-labelledby="view-title">
        <h2 id="view-title">{active.label}</h2>
        <p className="view-description">{active.description}</p>
        {view === "chat" && <ChatView api={api} />}
      </main>
    </div>
  );
}
