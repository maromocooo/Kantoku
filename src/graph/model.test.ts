import { buildMockGraph, demoData } from "../mockApi";
import { NODE_KINDS, filterGraph, neighbourhood, relatedNodes, scenarioBadge } from "./model";
import { boundsOf, layoutGraph } from "./layout";

const graph = buildMockGraph(demoData());
const all = { kinds: new Set(NODE_KINDS), projectId: null, keyword: "" };

describe("graph model", () => {
  it("keeps every node and edge without filters, and edges only between visible nodes", () => {
    const f = filterGraph(graph, all);
    expect(f.nodes).toHaveLength(graph.nodes.length);
    expect(f.edges).toHaveLength(graph.edges.length);
    const noTerms = filterGraph(graph, { ...all, kinds: new Set(["project", "decision", "daihon_scenario"]) });
    const ids = new Set(noTerms.nodes.map((n) => n.id));
    expect(noTerms.edges.every((e) => ids.has(e.source) && ids.has(e.target))).toBe(true);
  });

  it("keyword search returns matches ranked by label and their one-hop subgraph", () => {
    const f = filterGraph(graph, { ...all, keyword: "ト書き" });
    expect(f.matches[0]).toBe("term:t-togaki");
    expect(f.matches).toContain("decision:d-togaki");
    const ids = f.nodes.map((n) => n.id);
    expect(ids).toContain("project:p-daihon");
    expect(f.edges.every((e) => f.matches.includes(e.source) || f.matches.includes(e.target))).toBe(true);
  });

  it("computes neighbourhoods and de-duplicated related nodes", () => {
    const h = neighbourhood(graph.edges, "term:t-togaki");
    expect(h.nodes.has("project:p-daihon")).toBe(true);
    const rel = relatedNodes(graph, "term:t-togaki");
    const ids = rel.map((r) => r.node.id);
    expect(new Set(ids).size).toBe(ids.length);
    expect(rel[0].node.kind).toBe("project");
    const decision = rel.find((r) => r.node.id === "decision:d-togaki")!;
    expect(decision.edges.map((e) => e.edge.kind).sort()).toEqual(["derived_from", "references"]);
  });

  it("derives Daihon badges", () => {
    const by = (id: string) => graph.nodes.find((n) => n.id === id)!;
    expect(scenarioBadge(by("scenario:p-kantoku:kantoku-overseer-e2e-dev"))).toBe("DRIFT");
    expect(scenarioBadge(by("scenario:p-kantoku:kantoku-overseer-e2e-dev-context-graph"))).toBe("親待");
    expect(scenarioBadge(by("scenario:p-daihon:daihon-watch-loop"))).toBe("PASS");
    expect(scenarioBadge(by("term:t-togaki"))).toBeNull();
  });
});

describe("graph layout", () => {
  it("is deterministic, finite and keeps nodes apart", () => {
    const a = layoutGraph(graph.nodes, graph.edges);
    const b = layoutGraph(graph.nodes, graph.edges);
    expect([...a.entries()]).toEqual([...b.entries()]);
    const pts = [...a.values()];
    expect(pts).toHaveLength(graph.nodes.length);
    expect(pts.every((p) => Number.isFinite(p.x) && Number.isFinite(p.y))).toBe(true);
    for (let i = 0; i < pts.length; i += 1)
      for (let j = i + 1; j < pts.length; j += 1) expect(Math.hypot(pts[i].x - pts[j].x, pts[i].y - pts[j].y)).toBeGreaterThan(20);
  });

  it("clusters a project's records closer to their project than to another project", () => {
    const pos = layoutGraph(graph.nodes, graph.edges);
    const d = (a: string, b: string) => Math.hypot(pos.get(a)!.x - pos.get(b)!.x, pos.get(a)!.y - pos.get(b)!.y);
    expect(d("decision:d-sqlite", "project:p-kantoku")).toBeLessThan(d("decision:d-sqlite", "project:p-daihon"));
    expect(d("term:t-drift", "project:p-daihon")).toBeLessThan(d("term:t-drift", "project:p-kantoku"));
  });

  it("handles empty graphs and computes padded bounds", () => {
    expect(layoutGraph([], []).size).toBe(0);
    expect(boundsOf([])).toEqual({ minX: -100, minY: -100, maxX: 100, maxY: 100 });
    expect(boundsOf([{ x: 0, y: 0 }, { x: 10, y: 20 }], 5)).toEqual({ minX: -5, minY: -5, maxX: 15, maxY: 25 });
  });
});
