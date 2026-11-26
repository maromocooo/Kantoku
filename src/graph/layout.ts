import type { GraphEdge, GraphNode, NodeKind } from "../api";
import { KIND_META } from "./model";

export interface Point {
  x: number;
  y: number;
}

const RING: Record<NodeKind, number> = { project: 0, daihon_scenario: 115, decision: 165, term: 215 };

/**
 * Hybrid hierarchical / force-directed layout.
 *
 * 1. Hierarchy: projects are anchored on a large circle; each project's
 *    scenarios, decisions and terms start on concentric rings around it
 *    (inner → outer). Togaki start next to their parent scenario.
 * 2. Force: a fixed number of deterministic iterations of node repulsion,
 *    edge springs and a pull toward the owning project's anchor untangle
 *    cross-project links without losing the per-project clusters.
 *
 * Deterministic (no randomness) so the picture is stable between renders
 * and in tests.
 */
export function layoutGraph(nodes: GraphNode[], edges: GraphEdge[], iterations = 160): Map<string, Point> {
  const pos = new Map<string, Point>();
  if (!nodes.length) return pos;

  const projects = nodes.filter((n) => n.kind === "project");
  const projectIds = [...new Set(nodes.map((n) => n.project_id ?? "__none__"))];
  const anchor = new Map<string, Point>();
  // Wide canvases: start on the left so two projects sit side by side.
  const clusterR = projectIds.length <= 1 ? 0 : 100 + projectIds.length * 60;
  projectIds.forEach((pid, i) => {
    const a = Math.PI + (2 * Math.PI * i) / projectIds.length;
    anchor.set(pid, { x: Math.cos(a) * clusterR, y: Math.sin(a) * clusterR });
  });

  for (const p of projects) pos.set(p.id, { ...anchor.get(p.project_id ?? "__none__")! });

  const groups = new Map<string, GraphNode[]>();
  for (const n of nodes) {
    if (n.kind === "project") continue;
    const key = `${n.project_id ?? "__none__"}|${n.kind}`;
    const list = groups.get(key) ?? [];
    list.push(n);
    groups.set(key, list);
  }
  for (const [key, list] of groups) {
    const [pid, kind] = key.split("|") as [string, NodeKind];
    const a0 = anchor.get(pid)!;
    const r = RING[kind] + Math.max(0, list.length - 8) * 9;
    const offset = kind === "decision" ? 0.4 : kind === "term" ? 0.9 : 0;
    list
      .slice()
      .sort((a, b) => a.id.localeCompare(b.id))
      .forEach((n, i) => {
        const a = offset + (2 * Math.PI * i) / list.length;
        pos.set(n.id, { x: a0.x + Math.cos(a) * r, y: a0.y + Math.sin(a) * r });
      });
  }

  const ids = nodes.map((n) => n.id);
  const byId = new Map(nodes.map((n) => [n.id, n]));
  const valid = edges.filter((e) => pos.has(e.source) && pos.has(e.target));
  const vel = new Map(ids.map((id) => [id, { x: 0, y: 0 }]));

  for (let it = 0; it < iterations; it += 1) {
    const cooling = 1 - it / iterations;
    const force = new Map(ids.map((id) => [id, { x: 0, y: 0 }]));
    // repulsion
    for (let i = 0; i < ids.length; i += 1) {
      const a = pos.get(ids[i])!;
      for (let j = i + 1; j < ids.length; j += 1) {
        const b = pos.get(ids[j])!;
        let dx = a.x - b.x;
        let dy = a.y - b.y;
        let d2 = dx * dx + dy * dy;
        if (d2 < 0.01) {
          dx = (i - j) * 0.5;
          dy = (j % 3) - 1;
          d2 = dx * dx + dy * dy + 0.01;
        }
        const minD = KIND_META[byId.get(ids[i])!.kind].radius + KIND_META[byId.get(ids[j])!.kind].radius + 74;
        const strength = (minD * minD * 1.6) / d2;
        const d = Math.sqrt(d2);
        const fx = (dx / d) * strength;
        const fy = (dy / d) * strength;
        force.get(ids[i])!.x += fx;
        force.get(ids[i])!.y += fy;
        force.get(ids[j])!.x -= fx;
        force.get(ids[j])!.y -= fy;
      }
    }
    // springs
    for (const e of valid) {
      const a = pos.get(e.source)!;
      const b = pos.get(e.target)!;
      const dx = b.x - a.x;
      const dy = b.y - a.y;
      const d = Math.sqrt(dx * dx + dy * dy) || 1;
      const rest = e.kind === "belongs_to" ? 170 : 130;
      const k = e.kind === "belongs_to" ? 0.02 : 0.035;
      const f = (d - rest) * k;
      const fx = (dx / d) * f;
      const fy = (dy / d) * f;
      force.get(e.source)!.x += fx;
      force.get(e.source)!.y += fy;
      force.get(e.target)!.x -= fx;
      force.get(e.target)!.y -= fy;
    }
    // cluster gravity (hierarchy)
    for (const id of ids) {
      const n = byId.get(id)!;
      const a = anchor.get(n.project_id ?? "__none__")!;
      const p = pos.get(id)!;
      const g = n.kind === "project" ? 0.08 : 0.012;
      force.get(id)!.x += (a.x - p.x) * g;
      force.get(id)!.y += (a.y - p.y) * g;
    }
    for (const id of ids) {
      const v = vel.get(id)!;
      const f = force.get(id)!;
      v.x = (v.x + f.x) * 0.55;
      v.y = (v.y + f.y) * 0.55;
      const max = 30 * cooling + 1;
      const sp = Math.hypot(v.x, v.y);
      if (sp > max) {
        v.x = (v.x / sp) * max;
        v.y = (v.y / sp) * max;
      }
      const p = pos.get(id)!;
      p.x += v.x;
      p.y += v.y;
    }
  }
  return pos;
}

export interface Bounds {
  minX: number;
  minY: number;
  maxX: number;
  maxY: number;
}

export function boundsOf(points: Iterable<Point>, pad = 60): Bounds {
  let minX = Infinity;
  let minY = Infinity;
  let maxX = -Infinity;
  let maxY = -Infinity;
  for (const p of points) {
    minX = Math.min(minX, p.x);
    minY = Math.min(minY, p.y);
    maxX = Math.max(maxX, p.x);
    maxY = Math.max(maxY, p.y);
  }
  if (!Number.isFinite(minX)) return { minX: -100, minY: -100, maxX: 100, maxY: 100 };
  return { minX: minX - pad, minY: minY - pad, maxX: maxX + pad, maxY: maxY + pad };
}
