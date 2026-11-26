import type { ContextGraph, EdgeKind, GraphEdge, GraphNode, NodeKind } from "../api";

export const NODE_KINDS: NodeKind[] = ["project", "decision", "term", "daihon_scenario"];

export const KIND_META: Record<NodeKind, { label: string; ja: string; radius: number }> = {
  project: { label: "Project", ja: "プロジェクト", radius: 26 },
  decision: { label: "Decision", ja: "設計決定", radius: 17 },
  term: { label: "Term", ja: "用語", radius: 15 },
  daihon_scenario: { label: "DaihonScenario", ja: "Daihon シナリオ", radius: 19 },
};

export const EDGE_LABEL: Record<EdgeKind, string> = {
  belongs_to: "belongs_to",
  parent_of: "parent_of",
  references: "references",
  informed_by: "informed_by",
  derived_from: "derived_from",
};

export const EDGE_JA: Record<EdgeKind, string> = {
  belongs_to: "所属",
  parent_of: "親子",
  references: "参照",
  informed_by: "根拠",
  derived_from: "由来",
};

export interface GraphQuery {
  kinds: Set<NodeKind>;
  projectId: string | null;
  keyword: string;
}

export interface FilteredGraph extends ContextGraph {
  /** Node ids whose text matches the keyword (empty when no keyword). */
  matches: string[];
}

function str(v: unknown): string {
  return typeof v === "string" ? v : "";
}

/** Text a keyword is matched against: label plus descriptive metadata. */
export function searchableText(n: GraphNode): string {
  const m = n.metadata;
  return [n.label, str(m.scenario_id), str(m.meaning), str(m.conclusion), str(m.summary), str(m.description)]
    .join(" ")
    .toLowerCase();
}

/**
 * Apply kind / project filters, then (with a keyword) narrow to the matching
 * nodes plus their direct neighbours — the related subgraph.
 */
export function filterGraph(g: ContextGraph, q: GraphQuery): FilteredGraph {
  const base = g.nodes.filter(
    (n) => q.kinds.has(n.kind) && (!q.projectId || n.project_id === q.projectId),
  );
  const baseIds = new Set(base.map((n) => n.id));
  let edges = g.edges.filter((e) => baseIds.has(e.source) && baseIds.has(e.target));
  const kw = q.keyword.trim().toLowerCase();
  if (!kw) return { nodes: base, edges, matches: [] };

  const rank = (n: GraphNode) => {
    const label = n.label.toLowerCase();
    if (label === kw) return 0;
    if (label.startsWith(kw)) return 1;
    if (label.includes(kw)) return 2;
    return 3;
  };
  // Exact / prefix label matches first so focus lands on the most obvious node.
  const matchNodes = base.filter((n) => searchableText(n).includes(kw)).sort((a, b) => rank(a) - rank(b));
  const matches = matchNodes.map((n) => n.id);
  const keep = new Set(matches);
  for (const e of edges) {
    if (keep.has(e.source) || keep.has(e.target)) {
      keep.add(e.source);
      keep.add(e.target);
    }
  }
  // Only keep edges touching a match (the related subgraph), not every edge
  // between neighbours.
  const matchSet = new Set(matches);
  edges = edges.filter((e) => keep.has(e.source) && keep.has(e.target) && (matchSet.has(e.source) || matchSet.has(e.target)));
  return { nodes: base.filter((n) => keep.has(n.id)), edges, matches };
}

export interface Neighbourhood {
  nodes: Set<string>;
  edges: Set<string>;
}

export function neighbourhood(edges: GraphEdge[], id: string | null): Neighbourhood {
  const nodes = new Set<string>();
  const es = new Set<string>();
  if (!id) return { nodes, edges: es };
  for (const e of edges) {
    if (e.source === id) {
      nodes.add(e.target);
      es.add(e.id);
    } else if (e.target === id) {
      nodes.add(e.source);
      es.add(e.id);
    }
  }
  return { nodes, edges: es };
}

export interface RelatedNode {
  node: GraphNode;
  /** Every edge between the selected node and this neighbour. */
  edges: { edge: GraphEdge; direction: "outgoing" | "incoming" }[];
}

/** Direct neighbours of a node (one entry per neighbour, all linking edges). */
export function relatedNodes(g: ContextGraph, id: string): RelatedNode[] {
  const byId = new Map(g.nodes.map((n) => [n.id, n]));
  const out = new Map<string, RelatedNode>();
  for (const e of g.edges) {
    const other = e.source === id ? e.target : e.target === id ? e.source : null;
    const node = other ? byId.get(other) : undefined;
    if (!node) continue;
    const entry = out.get(node.id) ?? { node, edges: [] };
    entry.edges.push({ edge: e, direction: e.source === id ? "outgoing" : "incoming" });
    out.set(node.id, entry);
  }
  const order: Record<NodeKind, number> = { project: 0, daihon_scenario: 1, decision: 2, term: 3 };
  return [...out.values()].sort((a, b) => order[a.node.kind] - order[b.node.kind] || a.node.label.localeCompare(b.node.label));
}

export type ScenarioBadge = "PASS" | "FAIL" | "親待" | "DRIFT" | "PENDING";

/** Status badge of a Daihon scenario node. DRIFT wins over the raw status. */
export function scenarioBadge(n: GraphNode): ScenarioBadge | null {
  if (n.kind !== "daihon_scenario") return null;
  const m = n.metadata;
  if (m.is_drifting === true) return "DRIFT";
  if (m.status === "passed") return "PASS";
  if (m.status === "failed") return "FAIL";
  if (m.blocked_by_parent) return "親待";
  return "PENDING";
}
