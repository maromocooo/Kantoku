import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent, type PointerEvent } from "react";
import {
  ArrowRight,
  BookA,
  Clapperboard,
  FolderGit2,
  Maximize2,
  Minus,
  Plus,
  RefreshCw,
  Scale,
  Search,
  X,
} from "lucide-react";
import { changesDaihonScenarios, errorText, type ContextGraph, type GraphNode, type KantokuApi, type NodeKind, type Project } from "../api";
import {
  EDGE_JA,
  EDGE_LABEL,
  KIND_META,
  NODE_KINDS,
  filterGraph,
  neighbourhood,
  relatedNodes,
  scenarioBadge,
} from "../graph/model";
import { boundsOf, layoutGraph, type Point } from "../graph/layout";

interface Props {
  api: KantokuApi;
  projects: Project[];
  currentProjectId: string | null;
}

interface ViewTransform {
  k: number;
  x: number;
  y: number;
}

const MIN_K = 0.2;
const MAX_K = 4;
const ZOOM_STEP = 1.25;
const FALLBACK_SIZE = { w: 960, h: 620 };

const KIND_ICON: Record<NodeKind, typeof FolderGit2> = {
  project: FolderGit2,
  decision: Scale,
  term: BookA,
  daihon_scenario: Clapperboard,
};

const clampK = (k: number) => Math.min(MAX_K, Math.max(MIN_K, k));
const round = (n: number) => Math.round(n * 1000) / 1000;

function truncate(s: string, n: number): string {
  return s.length > n ? `${s.slice(0, n - 1)}…` : s;
}

function NodeShape({ kind, r }: { kind: NodeKind; r: number }) {
  switch (kind) {
    case "project":
      return <rect className="node-shape" x={-r} y={-r} width={r * 2} height={r * 2} rx={r * 0.38} />;
    case "decision":
      return <polygon className="node-shape" points={`0,${-r * 1.25} ${r * 1.25},0 0,${r * 1.25} ${-r * 1.25},0`} />;
    case "term":
      return <circle className="node-shape" r={r} />;
    case "daihon_scenario": {
      const pts = Array.from({ length: 6 }, (_, i) => {
        const a = (Math.PI / 3) * i + Math.PI / 6;
        return `${round(Math.cos(a) * r * 1.12)},${round(Math.sin(a) * r * 1.12)}`;
      }).join(" ");
      return <polygon className="node-shape" points={pts} />;
    }
  }
}

/**
 * Interactive context graph: a home-grown SVG view with a hybrid
 * hierarchical / force layout, wheel + button zoom, drag panning, node
 * dragging, kind / project / keyword filters, neighbour highlighting and an
 * inspector with hop-to-neighbour navigation.
 */
export default function GraphView({ api, projects, currentProjectId }: Props) {
  const [graph, setGraph] = useState<ContextGraph>({ nodes: [], edges: [] });
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [kinds, setKinds] = useState<Set<NodeKind>>(() => new Set(NODE_KINDS));
  const [projectId, setProjectId] = useState<string | null>(null);
  const [keyword, setKeyword] = useState("");
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [focusId, setFocusId] = useState<string | null>(null);
  const [overrides, setOverrides] = useState<Map<string, Point>>(() => new Map());
  const [t, setT] = useState<ViewTransform>({ k: 1, x: FALLBACK_SIZE.w / 2, y: FALLBACK_SIZE.h / 2 });
  const [animate, setAnimate] = useState(false);
  const [size, setSize] = useState(FALLBACK_SIZE);
  const svgRef = useRef<SVGSVGElement>(null);
  const wrapRef = useRef<HTMLDivElement>(null);
  const drag = useRef<
    | { type: "pan"; sx: number; sy: number; ox: number; oy: number; moved: boolean }
    | { type: "node"; id: string; sx: number; sy: number; ox: number; oy: number; moved: boolean }
    | null
  >(null);
  const suppressClick = useRef(false);

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      setGraph(await api.getContextGraph(null));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setLoading(false);
    }
  }, [api]);

  useEffect(() => {
    void load();
  }, [load]);

  // Newly auto-registered scenarios / togaki show up right away.
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let disposed = false;
    api
      .onOrchestratorEvent((event) => {
        if (changesDaihonScenarios(event)) void load();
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
  }, [api, load]);

  // Track the canvas size (jsdom has no layout → keep the fallback).
  useLayoutEffect(() => {
    const el = wrapRef.current;
    if (!el) return;
    let last = { w: 0, h: 0 };
    const measure = () => {
      const w = el.clientWidth;
      const h = el.clientHeight;
      if (w <= 0 || h <= 0 || (w === last.w && h === last.h)) return;
      // Keep the picture centred when the canvas resizes (inspector, window).
      if (last.w > 0) {
        const dx = (w - last.w) / 2;
        const dy = (h - last.h) / 2;
        setT((prev) => ({ ...prev, x: prev.x + dx, y: prev.y + dy }));
      }
      last = { w, h };
      setSize({ w, h });
    };
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const layout = useMemo(() => layoutGraph(graph.nodes, graph.edges), [graph]);
  const posOf = useCallback((id: string): Point => overrides.get(id) ?? layout.get(id) ?? { x: 0, y: 0 }, [overrides, layout]);

  const filtered = useMemo(() => filterGraph(graph, { kinds, projectId, keyword }), [graph, kinds, projectId, keyword]);
  const visibleIds = useMemo(() => new Set(filtered.nodes.map((n) => n.id)), [filtered]);
  const hood = useMemo(() => neighbourhood(filtered.edges, selectedId), [filtered.edges, selectedId]);
  const matchSet = useMemo(() => new Set(filtered.matches), [filtered.matches]);
  const nodeById = useMemo(() => new Map(graph.nodes.map((n) => [n.id, n])), [graph.nodes]);
  const selected = selectedId ? nodeById.get(selectedId) ?? null : null;

  const projectOptions = useMemo(() => {
    const map = new Map<string, string>();
    for (const p of projects) map.set(p.id, p.name);
    for (const n of graph.nodes) if (n.kind === "project" && n.project_id) map.set(n.project_id, n.label);
    return [...map.entries()];
  }, [projects, graph.nodes]);

  const centerOn = useCallback(
    (p: Point, k?: number) => {
      setAnimate(true);
      setT((prev) => {
        const nk = clampK(k ?? prev.k);
        return { k: nk, x: size.w / 2 - p.x * nk, y: size.h / 2 - p.y * nk };
      });
    },
    [size],
  );

  const fit = useCallback(
    (ids?: Iterable<string>) => {
      const pts = [...(ids ?? visibleIds)].map(posOf);
      // Generous padding: labels extend well beyond the node shapes.
      const b = boundsOf(pts, 120);
      const k = clampK(Math.min(size.w / (b.maxX - b.minX), size.h / (b.maxY - b.minY), 1.25));
      centerOn({ x: (b.minX + b.maxX) / 2, y: (b.minY + b.maxY) / 2 }, k);
    },
    [visibleIds, posOf, size, centerOn],
  );

  // Fit the view when the graph or the kind / project filters change.
  const fitKey = `${graph.nodes.length}|${[...kinds].sort().join(",")}|${projectId ?? ""}`;
  const lastFit = useRef("");
  useEffect(() => {
    if (keyword.trim() || lastFit.current === fitKey || !graph.nodes.length) return;
    lastFit.current = fitKey;
    fit();
  }, [fitKey, keyword, fit, graph.nodes.length]);

  // Keyword search → focus the best match.
  useEffect(() => {
    if (!keyword.trim()) {
      setFocusId(null);
      lastFit.current = "";
      return;
    }
    const first = filtered.matches[0] ?? null;
    setFocusId(first);
    if (first) centerOn(posOf(first), Math.max(1.15, t.k));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [keyword, filtered.matches.join("|")]);

  // Drop a selection that the filters hid.
  useEffect(() => {
    if (selectedId && !visibleIds.has(selectedId)) setSelectedId(null);
  }, [visibleIds, selectedId]);

  // Keep the selected node on screen (the inspector narrows the canvas).
  useEffect(() => {
    if (!selectedId) return;
    const p = posOf(selectedId);
    const sx = p.x * t.k + t.x;
    const sy = p.y * t.k + t.y;
    const m = 70;
    if (sx < m || sx > size.w - m || sy < m || sy > size.h - m) centerOn(p);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selectedId, size.w, size.h]);

  // -- zoom ------------------------------------------------------------------

  const zoomAt = useCallback((factor: number, cx: number, cy: number, smooth: boolean) => {
    setAnimate(smooth);
    setT((prev) => {
      const k = clampK(prev.k * factor);
      const f = k / prev.k;
      return { k, x: cx - (cx - prev.x) * f, y: cy - (cy - prev.y) * f };
    });
  }, []);

  const zoomIn = () => zoomAt(ZOOM_STEP, size.w / 2, size.h / 2, true);
  const zoomOut = () => zoomAt(1 / ZOOM_STEP, size.w / 2, size.h / 2, true);
  const reset = () => {
    setOverrides(new Map());
    lastFit.current = "";
    fit();
  };

  useEffect(() => {
    const svg = svgRef.current;
    if (!svg) return;
    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      const rect = svg.getBoundingClientRect();
      const cx = rect.width ? e.clientX - rect.left : size.w / 2;
      const cy = rect.height ? e.clientY - rect.top : size.h / 2;
      zoomAt(Math.exp(-e.deltaY * 0.0015), cx, cy, false);
    };
    svg.addEventListener("wheel", onWheel, { passive: false });
    return () => svg.removeEventListener("wheel", onWheel);
  }, [zoomAt, size]);

  // -- pan & drag ------------------------------------------------------------

  function onCanvasPointerDown(e: PointerEvent<SVGSVGElement>) {
    if (e.button !== 0) return;
    drag.current = { type: "pan", sx: e.clientX, sy: e.clientY, ox: t.x, oy: t.y, moved: false };
    setAnimate(false);
    try {
      e.currentTarget.setPointerCapture?.(e.pointerId);
    } catch {
      /* not supported */
    }
  }

  function onNodePointerDown(e: PointerEvent<SVGGElement>, id: string) {
    if (e.button !== 0) return;
    e.stopPropagation();
    const p = posOf(id);
    drag.current = { type: "node", id, sx: e.clientX, sy: e.clientY, ox: p.x, oy: p.y, moved: false };
    setAnimate(false);
  }

  function onPointerMove(e: PointerEvent<SVGSVGElement>) {
    const d = drag.current;
    if (!d) return;
    const dx = e.clientX - d.sx;
    const dy = e.clientY - d.sy;
    if (Math.abs(dx) + Math.abs(dy) > 3) d.moved = true;
    if (!d.moved) return;
    if (d.type === "pan") {
      setT((prev) => ({ ...prev, x: d.ox + dx, y: d.oy + dy }));
    } else {
      setOverrides((prev) => {
        const next = new Map(prev);
        next.set(d.id, { x: d.ox + dx / t.k, y: d.oy + dy / t.k });
        return next;
      });
    }
  }

  function onPointerUp() {
    const d = drag.current;
    drag.current = null;
    if (!d) return;
    suppressClick.current = d.moved;
    if (d.type === "pan" && !d.moved) setSelectedId(null);
  }

  function onCanvasKey(e: KeyboardEvent<SVGSVGElement>) {
    const step = 60;
    const moves: Record<string, [number, number]> = {
      ArrowLeft: [step, 0],
      ArrowRight: [-step, 0],
      ArrowUp: [0, step],
      ArrowDown: [0, -step],
    };
    if (moves[e.key]) {
      e.preventDefault();
      const [dx, dy] = moves[e.key];
      setAnimate(true);
      setT((prev) => ({ ...prev, x: prev.x + dx, y: prev.y + dy }));
    } else if (e.key === "+" || e.key === "=") {
      zoomIn();
    } else if (e.key === "-") {
      zoomOut();
    } else if (e.key === "0") {
      reset();
    } else if (e.key === "Escape") {
      setSelectedId(null);
    }
  }

  // -- selection -------------------------------------------------------------

  const select = useCallback(
    (id: string, focus = false) => {
      setSelectedId(id);
      if (focus) {
        setFocusId(id);
        centerOn(posOf(id), Math.max(1, t.k));
      }
    },
    [centerOn, posOf, t.k],
  );

  function hop(node: GraphNode) {
    if (!visibleIds.has(node.id)) {
      // Make the target visible: clear the keyword and widen the filters.
      setKeyword("");
      setKinds((prev) => new Set(prev).add(node.kind));
      if (projectId && node.project_id !== projectId) setProjectId(null);
    }
    select(node.id, true);
  }

  function toggleKind(k: NodeKind) {
    setKinds((prev) => {
      const next = new Set(prev);
      if (next.has(k)) next.delete(k);
      else next.add(k);
      return next;
    });
  }

  // -- render ----------------------------------------------------------------

  const showEdgeLabels = t.k >= 0.55;
  const related = selected ? relatedNodes(graph, selected.id) : [];

  return (
    <section className="graph-view" aria-label="コンテキストグラフ">
      <div className="graph-toolbar" role="toolbar" aria-label="グラフの操作">
        <div className="kind-filters" role="group" aria-label="ノード種別フィルタ">
          {NODE_KINDS.map((k) => {
            const Icon = KIND_ICON[k];
            const on = kinds.has(k);
            const count = graph.nodes.filter((n) => n.kind === k).length;
            return (
              <button
                key={k}
                type="button"
                className={`kind-chip kind-${k} ${on ? "on" : "off"}`}
                aria-pressed={on}
                onClick={() => toggleKind(k)}
                title={KIND_META[k].ja}
              >
                <Icon size={13} aria-hidden="true" />
                {KIND_META[k].label}
                <span className="chip-count">{count}</span>
              </button>
            );
          })}
        </div>
        <label className="select-wrap">
          <span className="sr-only">プロジェクト</span>
          <select aria-label="プロジェクト" value={projectId ?? ""} onChange={(e) => setProjectId(e.target.value || null)}>
            <option value="">全プロジェクト</option>
            {projectOptions.map(([id, name]) => (
              <option key={id} value={id}>
                {name}
                {id === currentProjectId ? "（選択中）" : ""}
              </option>
            ))}
          </select>
        </label>
        <form
          className="search-wrap"
          role="search"
          onSubmit={(e) => {
            e.preventDefault();
            if (filtered.matches[0]) select(filtered.matches[0], true);
          }}
        >
          <Search size={14} aria-hidden="true" />
          <input
            type="search"
            aria-label="グラフ内を検索"
            placeholder="キーワードで絞り込み（Enter で選択）"
            value={keyword}
            onChange={(e) => setKeyword(e.target.value)}
          />
          {keyword && (
            <button type="button" className="icon-btn" aria-label="検索をクリア" onClick={() => setKeyword("")}>
              <X size={13} aria-hidden="true" />
            </button>
          )}
        </form>
        <div className="zoom-controls" role="group" aria-label="ズーム">
          <button type="button" className="icon-btn" aria-label="ズームイン" title="ズームイン (+)" onClick={zoomIn}>
            <Plus size={15} aria-hidden="true" />
          </button>
          <span className="zoom-level" data-testid="zoom-level">
            {Math.round(t.k * 100)}%
          </span>
          <button type="button" className="icon-btn" aria-label="ズームアウト" title="ズームアウト (-)" onClick={zoomOut}>
            <Minus size={15} aria-hidden="true" />
          </button>
          <button type="button" className="icon-btn" aria-label="表示をリセット" title="Reset (0)" onClick={reset}>
            <Maximize2 size={14} aria-hidden="true" />
          </button>
          <button type="button" className="icon-btn" aria-label="グラフを再読み込み" title="再読み込み" onClick={() => void load()}>
            <RefreshCw size={14} aria-hidden="true" className={loading ? "spin" : undefined} />
          </button>
        </div>
      </div>

      <div className="graph-stage">
        <div className="graph-canvas-wrap" ref={wrapRef}>
          {error && (
            <p className="banner error graph-overlay" role="alert">
              グラフを読み込めませんでした: {error}
            </p>
          )}
          {!loading && !error && graph.nodes.length === 0 && (
            <div className="graph-empty">
              <p>まだ記憶がありません。チャットで設計判断や用語を話すか、記憶画面から追加するとここに表示されます。</p>
            </div>
          )}
          {!loading && graph.nodes.length > 0 && filtered.nodes.length === 0 && (
            <div className="graph-empty" role="status">
              <p>条件に一致するノードはありません。</p>
            </div>
          )}
          <svg
            ref={svgRef}
            className={drag.current?.type === "pan" ? "graph-canvas panning" : "graph-canvas"}
            data-testid="graph-canvas"
            data-focus-id={focusId ?? ""}
            role="application"
            aria-label="コンテキストグラフのキャンバス（ドラッグでパン、ホイールでズーム、矢印キーで移動）"
            tabIndex={0}
            width="100%"
            height="100%"
            onPointerDown={onCanvasPointerDown}
            onPointerMove={onPointerMove}
            onPointerUp={onPointerUp}
            onPointerLeave={onPointerUp}
            onKeyDown={onCanvasKey}
          >
            <defs>
              <marker id="kg-arrow" viewBox="0 0 10 10" refX="10" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse">
                <path d="M 0 0 L 10 5 L 0 10 z" className="arrow-head" />
              </marker>
              <pattern id="kg-dots" width="24" height="24" patternUnits="userSpaceOnUse">
                <circle cx="1" cy="1" r="1" className="grid-dot" />
              </pattern>
            </defs>
            <rect className="graph-bg" x="0" y="0" width="100%" height="100%" fill="url(#kg-dots)" />
            <g
              data-testid="graph-viewport"
              className={animate ? "viewport animate" : "viewport"}
              data-scale={round(t.k)}
              data-tx={round(t.x)}
              data-ty={round(t.y)}
              transform={`translate(${round(t.x)} ${round(t.y)}) scale(${round(t.k)})`}
            >
              <g className="edges">
                {filtered.edges.map((e) => {
                  const a = posOf(e.source);
                  const b = posOf(e.target);
                  const ra = KIND_META[nodeById.get(e.source)?.kind ?? "term"].radius;
                  const rb = KIND_META[nodeById.get(e.target)?.kind ?? "term"].radius + 4;
                  const dx = b.x - a.x;
                  const dy = b.y - a.y;
                  const d = Math.hypot(dx, dy) || 1;
                  const x1 = a.x + (dx / d) * ra;
                  const y1 = a.y + (dy / d) * ra;
                  const x2 = b.x - (dx / d) * rb;
                  const y2 = b.y - (dy / d) * rb;
                  const state = selectedId ? (hood.edges.has(e.id) ? "highlighted" : "dimmed") : "default";
                  return (
                    <g
                      key={e.id}
                      className={`edge edge-${e.kind} origin-${e.origin} is-${state}`}
                      data-testid="graph-edge"
                      data-edge-id={e.id}
                      data-kind={e.kind}
                      data-state={state}
                    >
                      <line x1={round(x1)} y1={round(y1)} x2={round(x2)} y2={round(y2)} markerEnd="url(#kg-arrow)" />
                      {(showEdgeLabels || state === "highlighted") && (
                        <text className="edge-label" x={round((x1 + x2) / 2)} y={round((y1 + y2) / 2 - 4)} textAnchor="middle">
                          {EDGE_LABEL[e.kind]}
                        </text>
                      )}
                      <title>
                        {EDGE_LABEL[e.kind]}（{EDGE_JA[e.kind]}）
                      </title>
                    </g>
                  );
                })}
              </g>
              <g className="nodes">
                {filtered.nodes.map((n) => {
                  const p = posOf(n.id);
                  const r = KIND_META[n.kind].radius;
                  const Icon = KIND_ICON[n.kind];
                  const isSel = n.id === selectedId;
                  const state = selectedId
                    ? isSel
                      ? "selected"
                      : hood.nodes.has(n.id)
                        ? "neighbor"
                        : "dimmed"
                    : matchSet.has(n.id)
                      ? "match"
                      : "default";
                  const badge = scenarioBadge(n);
                  const iconSize = n.kind === "project" ? 20 : 14;
                  return (
                    <g
                      key={n.id}
                      className={`node node-${n.kind} is-${state}${n.id === focusId ? " is-focus" : ""}`}
                      data-testid="graph-node"
                      data-node-id={n.id}
                      data-kind={n.kind}
                      data-state={state}
                      data-badge={badge ?? undefined}
                      transform={`translate(${round(p.x)} ${round(p.y)})`}
                      role="button"
                      tabIndex={0}
                      aria-pressed={isSel}
                      aria-label={`${KIND_META[n.kind].label}: ${n.label}`}
                      onPointerDown={(e) => onNodePointerDown(e, n.id)}
                      onClick={() => {
                        if (suppressClick.current) {
                          suppressClick.current = false;
                          return;
                        }
                        select(n.id);
                      }}
                      onKeyDown={(e) => {
                        if (e.key === "Enter" || e.key === " ") {
                          e.preventDefault();
                          e.stopPropagation();
                          select(n.id, true);
                        }
                      }}
                    >
                      <title>{n.label}</title>
                      {(isSel || state === "match") && <circle className="node-halo" r={r + 11} />}
                      <NodeShape kind={n.kind} r={r} />
                      <Icon className="node-icon" x={-iconSize / 2} y={-iconSize / 2} width={iconSize} height={iconSize} aria-hidden="true" />
                      <text className="node-label" y={r + (n.kind === "decision" ? 20 : 16)} textAnchor="middle">
                        {truncate(n.label, n.kind === "project" ? 22 : 16)}
                      </text>
                      {badge && (
                        <g className={`node-badge badge-${badge === "親待" ? "wait" : badge.toLowerCase()}`} transform={`translate(${r - 2} ${-r - 4})`}>
                          <rect x={-2} y={-9} width={badge === "親待" ? 28 : badge.length * 7 + 8} height={14} rx={7} />
                          <text x={badge === "親待" ? 12 : (badge.length * 7 + 4) / 2} y={1} textAnchor="middle">
                            {badge}
                          </text>
                        </g>
                      )}
                    </g>
                  );
                })}
              </g>
            </g>
          </svg>
          <div className="graph-footer">
            <span data-testid="graph-stats">
              表示中 {filtered.nodes.length} ノード / {filtered.edges.length} エッジ
              {keyword.trim() && `（一致 ${filtered.matches.length} 件）`}
            </span>
            <span className="legend">
              {NODE_KINDS.map((k) => (
                <span key={k} className={`legend-item kind-${k}`}>
                  <svg width="12" height="12" viewBox="-14 -14 28 28" aria-hidden="true">
                    <g className={`node node-${k}`}>
                      <NodeShape kind={k} r={10} />
                    </g>
                  </svg>
                  {KIND_META[k].ja}
                </span>
              ))}
            </span>
          </div>
        </div>

        {selected && (
          <NodeInspector
            node={selected}
            related={related}
            onClose={() => setSelectedId(null)}
            onHop={hop}
            onFocus={() => centerOn(posOf(selected.id), Math.max(1.2, t.k))}
          />
        )}
      </div>
    </section>
  );
}

// ---------------------------------------------------------------------------
// Inspector
// ---------------------------------------------------------------------------

function meta(n: GraphNode, key: string): string | null {
  const v = n.metadata[key];
  if (v === null || v === undefined || v === "") return null;
  return typeof v === "string" ? v : String(v);
}

function Field({ label, value, code = false }: { label: string; value: string | null; code?: boolean }) {
  if (!value) return null;
  return (
    <div className="field">
      <dt>{label}</dt>
      <dd>{code ? <code>{value}</code> : value}</dd>
    </div>
  );
}

interface InspectorProps {
  node: GraphNode;
  related: ReturnType<typeof relatedNodes>;
  onClose: () => void;
  onHop: (n: GraphNode) => void;
  onFocus: () => void;
}

function NodeInspector({ node, related, onClose, onHop, onFocus }: InspectorProps) {
  const Icon = KIND_ICON[node.kind];
  const badge = scenarioBadge(node);
  const passed = Number(node.metadata.passed_steps ?? 0);
  const total = Number(node.metadata.total_steps ?? 0);
  return (
    <aside className={`inspector kind-${node.kind}`} aria-label="ノード詳細" data-testid="node-inspector" data-node-id={node.id}>
      <header className="inspector-head">
        <span className={`kind-chip static kind-${node.kind}`}>
          <Icon size={13} aria-hidden="true" />
          {KIND_META[node.kind].label}
        </span>
        <button type="button" className="icon-btn" aria-label="詳細を閉じる" onClick={onClose}>
          <X size={14} aria-hidden="true" />
        </button>
      </header>
      <h3 className="inspector-title">
        <button type="button" className="link-btn" onClick={onFocus} title="このノードへフォーカス">
          {node.label}
        </button>
      </h3>
      <dl className="fields">
        {node.kind === "project" && (
          <>
            <Field label="リポジトリ" value={meta(node, "root_path")} code />
            <Field label="説明" value={meta(node, "description")} />
          </>
        )}
        {node.kind === "decision" && (
          <>
            <Field label="結論" value={meta(node, "conclusion")} />
            <Field label="理由・背景" value={meta(node, "rationale")} />
            <Field label="トレードオフ" value={meta(node, "tradeoffs")} />
            <Field label="出典プロジェクト" value={meta(node, "project_name")} />
            <Field label="参照元" value={meta(node, "source_ref")} code />
          </>
        )}
        {node.kind === "term" && (
          <>
            <Field label="意味" value={meta(node, "meaning")} />
            <Field label="背景・文脈" value={meta(node, "context")} />
            <Field label="出典プロジェクト" value={meta(node, "project_name")} />
            <Field label="参照元" value={meta(node, "source_ref")} code />
          </>
        )}
        {node.kind === "daihon_scenario" && (
          <>
            <div className="field">
              <dt>状態</dt>
              <dd className="scenario-state">
                <span className="priority-pill">{meta(node, "priority") ?? "-"}</span>
                {badge && <span className={`status-pill pill-${badge === "親待" ? "wait" : badge.toLowerCase()}`}>{badge}</span>}
                {node.metadata.is_togaki === true && <span className="chip">ト書き</span>}
              </dd>
            </div>
            <div className="field">
              <dt>ステップ進捗</dt>
              <dd>
                <span data-testid="scenario-progress">
                  {passed}/{total} ステップ通過
                </span>
                <div className="progress small" aria-hidden="true">
                  <div className="progress-fill" style={{ width: `${total ? (passed / total) * 100 : 0}%` }} />
                </div>
              </dd>
            </div>
            <Field
              label="停止箇所"
              value={
                node.metadata.stopped_step
                  ? `Step ${String(node.metadata.stopped_step)}${meta(node, "stopped_step_title") ? `: ${meta(node, "stopped_step_title")}` : ""}${
                      meta(node, "failed_check") ? `（${meta(node, "failed_check")}）` : ""
                    }`
                  : null
              }
            />
            <Field label="未達のチェック" value={meta(node, "failed_check_text")} />
            <Field
              label="ドリフト"
              value={
                node.metadata.is_drifting === true
                  ? `[DRIFT] 同じ停止箇所で ${String(node.metadata.consecutive_same_stop ?? "?")} 回連続停止`
                  : null
              }
            />
            <Field label="親シナリオ" value={meta(node, "parent")} code />
            <Field label="概要" value={meta(node, "summary")} />
            <Field label="プロジェクト" value={meta(node, "project_name")} />
          </>
        )}
      </dl>

      <section className="related" aria-label="関連ノード">
        <h4>関連ノード（{related.length}）</h4>
        {related.length === 0 && <p className="muted">直接つながるノードはありません。</p>}
        <ul>
          {related.map(({ node: r, edges }) => {
            const RIcon = KIND_ICON[r.kind];
            return (
              <li key={r.id}>
                <button
                  type="button"
                  className="related-item"
                  aria-label={`${r.label} へ移動`}
                  data-testid="related-node"
                  data-node-id={r.id}
                  onClick={() => onHop(r)}
                >
                  <span className={`related-icon kind-${r.kind}`}>
                    <RIcon size={12} aria-hidden="true" />
                  </span>
                  <span className="related-label truncate">{r.label}</span>
                  <span className="edge-chips">
                    {edges.map(({ edge, direction }) => (
                      <span key={edge.id} className="edge-chip" title={EDGE_JA[edge.kind]}>
                        {direction === "outgoing" ? "→" : "←"} {EDGE_LABEL[edge.kind]}
                      </span>
                    ))}
                  </span>
                  <ArrowRight size={12} aria-hidden="true" className="hop-icon" />
                </button>
              </li>
            );
          })}
        </ul>
      </section>
    </aside>
  );
}
