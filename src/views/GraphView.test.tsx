/**
 * UI tests for the context graph screen — scenario
 * `kantoku-overseer-e2e-dev-context-graph`:
 *   s2-c1: 4 node kinds visually distinguished + labelled edges, zoom / pan work without errors
 *   s2-c2: kind / project filters and keyword search narrow to the related subgraph and move focus
 *   s3-c1: selecting a node highlights neighbours / edges, shows the detail panel
 *          (decision background, term meaning & source, Daihon progress & stop point)
 *          and hopping to a related node works
 */
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import GraphView from "./GraphView";
import { fakeApi } from "../test/fakes";
import type { KantokuApi } from "../api";

function setup(apiOverride?: KantokuApi) {
  const { api } = fakeApi();
  const theApi = apiOverride ?? api;
  const projects = api.data.projects;
  const user = userEvent.setup();
  const errors: unknown[] = [];
  const onError = (e: ErrorEvent) => errors.push(e.error);
  window.addEventListener("error", onError);
  const utils = render(<GraphView api={theApi} projects={projects} currentProjectId="p-kantoku" />);
  return { api: theApi, user, errors, cleanupErrors: () => window.removeEventListener("error", onError), ...utils };
}

const kindChip = (name: RegExp) =>
  within(screen.getByRole("group", { name: "ノード種別フィルタ" })).getByRole("button", { name });
const nodes = () => screen.queryAllByTestId("graph-node");
const node = (id: string) => {
  const el = nodes().find((n) => n.getAttribute("data-node-id") === id);
  if (!el) throw new Error(`node ${id} not rendered`);
  return el;
};
const viewport = () => screen.getByTestId("graph-viewport");
const scale = () => Number(viewport().getAttribute("data-scale"));
const tx = () => Number(viewport().getAttribute("data-tx"));
const ty = () => Number(viewport().getAttribute("data-ty"));

async function loaded() {
  await waitFor(() => expect(nodes().length).toBeGreaterThan(0));
  // Let the initial fit-to-view effect settle.
  await act(async () => {});
}

describe("context graph — s2-c1: rendering, zoom and pan", () => {
  it("draws the four node kinds with distinct shapes, icons and labelled edges", async () => {
    const { api } = setup();
    await loaded();
    const graph = await api.getContextGraph(null);
    expect(nodes()).toHaveLength(graph.nodes.length);

    const kinds = new Set(nodes().map((n) => n.getAttribute("data-kind")));
    expect(kinds).toEqual(new Set(["project", "decision", "term", "daihon_scenario"]));

    // Each kind has its own shape element and kind class.
    expect(node("project:p-kantoku").querySelector("rect.node-shape")).not.toBeNull();
    expect(node("decision:d-sqlite").querySelector("polygon.node-shape")).not.toBeNull();
    expect(node("term:t-togaki").querySelector("circle.node-shape")).not.toBeNull();
    const scenario = node("scenario:p-kantoku:kantoku-overseer-e2e-dev");
    expect(scenario.querySelector("polygon.node-shape")).not.toBeNull();
    expect(scenario).toHaveClass("node-daihon_scenario");
    expect(node("term:t-togaki")).toHaveClass("node-term");
    // Every node carries an icon and an accessible kind label.
    for (const n of nodes()) expect(n.querySelector("svg.node-icon")).not.toBeNull();
    expect(screen.getByRole("button", { name: "Project: kantoku" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Term: ト書き" })).toBeInTheDocument();

    // Daihon status badges: DRIFT for the drifting parent, 親待 for the blocked togaki, PASS for daihon.
    expect(scenario).toHaveAttribute("data-badge", "DRIFT");
    expect(node("scenario:p-kantoku:kantoku-overseer-e2e-dev-context-graph")).toHaveAttribute("data-badge", "親待");
    expect(node("scenario:p-daihon:daihon-watch-loop")).toHaveAttribute("data-badge", "PASS");

    // Edges are drawn with their relation labels.
    const edges = screen.getAllByTestId("graph-edge");
    expect(edges).toHaveLength(graph.edges.length);
    const edgeKinds = new Set(edges.map((e) => e.getAttribute("data-kind")));
    for (const k of ["belongs_to", "parent_of", "references", "informed_by", "derived_from"]) expect(edgeKinds).toContain(k);
    const parentOf = edges.find((e) => e.getAttribute("data-kind") === "parent_of")!;
    expect(parentOf.querySelector("line")).not.toBeNull();
    expect(within(parentOf as unknown as HTMLElement).getByText("parent_of")).toBeInTheDocument();
  });

  it("zooms with the +/- buttons, the mouse wheel and the keyboard, and resets", async () => {
    const { user, errors, cleanupErrors } = setup();
    await loaded();
    const k0 = scale();
    await user.click(screen.getByRole("button", { name: "ズームイン" }));
    expect(scale()).toBeCloseTo(k0 * 1.25, 2);
    await user.click(screen.getByRole("button", { name: "ズームアウト" }));
    await user.click(screen.getByRole("button", { name: "ズームアウト" }));
    expect(scale()).toBeCloseTo(k0 / 1.25, 2);
    expect(screen.getByTestId("zoom-level")).toHaveTextContent(`${Math.round((k0 / 1.25) * 100)}%`);

    const canvas = screen.getByTestId("graph-canvas");
    const before = scale();
    fireEvent.wheel(canvas, { deltaY: -240, clientX: 300, clientY: 200 });
    expect(scale()).toBeGreaterThan(before);
    const zoomedIn = scale();
    fireEvent.wheel(canvas, { deltaY: 480 });
    expect(scale()).toBeLessThan(zoomedIn);

    canvas.focus();
    const kb = scale();
    await user.keyboard("+");
    expect(scale()).toBeGreaterThan(kb);

    // Zoom is clamped.
    for (let i = 0; i < 30; i += 1) fireEvent.wheel(canvas, { deltaY: -500 });
    expect(scale()).toBeLessThanOrEqual(4);

    await user.click(screen.getByRole("button", { name: "表示をリセット" }));
    expect(scale()).toBeCloseTo(k0, 2);
    expect(errors).toEqual([]);
    cleanupErrors();
  });

  it("pans by dragging the canvas and with the arrow keys, and drags a node", async () => {
    const { user, errors, cleanupErrors } = setup();
    await loaded();
    const canvas = screen.getByTestId("graph-canvas");
    const x0 = tx();
    const y0 = ty();
    fireEvent.pointerDown(canvas, { button: 0, clientX: 100, clientY: 100, pointerId: 1 });
    fireEvent.pointerMove(canvas, { clientX: 160, clientY: 130, pointerId: 1 });
    fireEvent.pointerUp(canvas, { clientX: 160, clientY: 130, pointerId: 1 });
    expect(tx()).toBeCloseTo(x0 + 60, 1);
    expect(ty()).toBeCloseTo(y0 + 30, 1);

    canvas.focus();
    await user.keyboard("{ArrowLeft}");
    expect(tx()).toBeCloseTo(x0 + 120, 1);
    await user.keyboard("{ArrowUp}");
    expect(ty()).toBeCloseTo(y0 + 90, 1);

    // Dragging a node moves only that node.
    const target = node("term:t-drift");
    const before = target.getAttribute("transform");
    fireEvent.pointerDown(target, { button: 0, clientX: 10, clientY: 10, pointerId: 2 });
    fireEvent.pointerMove(canvas, { clientX: 70, clientY: 50, pointerId: 2 });
    fireEvent.pointerUp(canvas, { pointerId: 2 });
    expect(node("term:t-drift").getAttribute("transform")).not.toEqual(before);
    expect(tx()).toBeCloseTo(x0 + 120, 1); // the view did not pan
    // A drag is not a click: nothing got selected.
    expect(screen.queryByTestId("node-inspector")).toBeNull();
    expect(errors).toEqual([]);
    cleanupErrors();
  });
});

describe("context graph — s2-c2: filters, keyword search and focus", () => {
  it("toggles node kinds on and off", async () => {
    const { user } = setup();
    await loaded();
    const termChip = kindChip(/^Term/);
    expect(termChip).toHaveAttribute("aria-pressed", "true");
    await user.click(termChip);
    expect(termChip).toHaveAttribute("aria-pressed", "false");
    expect(nodes().some((n) => n.getAttribute("data-kind") === "term")).toBe(false);
    // Edges to hidden nodes disappear too.
    expect(screen.getAllByTestId("graph-edge").every((e) => !e.getAttribute("data-edge-id")!.includes("term:"))).toBe(true);

    await user.click(kindChip(/^DaihonScenario/));
    await user.click(kindChip(/^Decision/));
    expect(new Set(nodes().map((n) => n.getAttribute("data-kind")))).toEqual(new Set(["project"]));

    await user.click(termChip);
    expect(nodes().some((n) => n.getAttribute("data-kind") === "term")).toBe(true);
  });

  it("filters by project", async () => {
    const { user } = setup();
    await loaded();
    await user.selectOptions(screen.getByRole("combobox", { name: "プロジェクト" }), "p-daihon");
    const ids = nodes().map((n) => n.getAttribute("data-node-id")!);
    expect(ids).toContain("project:p-daihon");
    expect(ids).toContain("term:t-togaki");
    expect(ids).toContain("scenario:p-daihon:daihon-watch-loop");
    expect(ids.some((id) => id.includes("p-kantoku") || id === "decision:d-sqlite")).toBe(false);

    await user.selectOptions(screen.getByRole("combobox", { name: "プロジェクト" }), "");
    expect(nodes().map((n) => n.getAttribute("data-node-id"))).toContain("project:p-kantoku");
  });

  it("narrows to the matching node and its related subgraph and moves the focus there", async () => {
    const { user } = setup();
    await loaded();
    const total = nodes().length;
    const k0 = scale();
    const tx0 = tx();

    await user.type(screen.getByRole("searchbox", { name: "グラフ内を検索" }), "ト書き");
    const ids = nodes().map((n) => n.getAttribute("data-node-id")!);
    expect(ids.length).toBeLessThan(total);
    // The match and its direct neighbours (its project, the decision it derives from).
    expect(ids).toContain("term:t-togaki");
    expect(ids).toContain("project:p-daihon");
    expect(ids).toContain("decision:d-togaki");
    // Unrelated nodes are gone.
    expect(ids).not.toContain("decision:d-graph");
    expect(ids).not.toContain("project:p-kantoku");
    expect(node("term:t-togaki")).toHaveAttribute("data-state", "match");
    expect(screen.getByTestId("graph-stats")).toHaveTextContent("一致");

    // Focus moved onto the match.
    const canvas = screen.getByTestId("graph-canvas");
    expect(canvas).toHaveAttribute("data-focus-id", "term:t-togaki");
    expect(node("term:t-togaki")).toHaveClass("is-focus");
    expect(scale()).toBeGreaterThanOrEqual(1.15);
    expect(scale() !== k0 || tx() !== tx0).toBe(true);
    // The viewport is centred on the focused node: translate = centre - pos * k.
    const m = /translate\(([-\d.]+) ([-\d.]+)\)/.exec(node("term:t-togaki").getAttribute("transform")!)!;
    expect(tx() + Number(m[1]) * scale()).toBeCloseTo(960 / 2, 0);
    expect(ty() + Number(m[2]) * scale()).toBeCloseTo(620 / 2, 0);

    // Enter selects the focused match.
    await user.keyboard("{Enter}");
    expect(screen.getByTestId("node-inspector")).toHaveAttribute("data-node-id", "term:t-togaki");

    // Clearing restores the full graph.
    await user.click(screen.getByRole("button", { name: "検索をクリア" }));
    expect(nodes()).toHaveLength(total);
    expect(canvas).toHaveAttribute("data-focus-id", "");
  });

  it("matches metadata (scenario id) and reports no-match without errors", async () => {
    const { user } = setup();
    await loaded();
    const search = screen.getByRole("searchbox", { name: "グラフ内を検索" });
    await user.type(search, "daihon-watch-loop");
    expect(nodes().map((n) => n.getAttribute("data-node-id"))).toContain("scenario:p-daihon:daihon-watch-loop");
    await user.clear(search);
    await user.type(search, "存在しないキーワード");
    expect(nodes()).toHaveLength(0);
    expect(screen.getByText("条件に一致するノードはありません。")).toBeInTheDocument();
  });
});

describe("context graph — s3-c1: selection, inspector and hop navigation", () => {
  it("highlights the neighbours and edges of the selected node and dims the rest", async () => {
    const { user, api } = setup();
    await loaded();
    await user.click(node("term:t-togaki"));
    expect(node("term:t-togaki")).toHaveAttribute("data-state", "selected");
    expect(node("term:t-togaki")).toHaveAttribute("aria-pressed", "true");

    const graph = await api.getContextGraph(null);
    const adjacent = graph.edges.filter((e) => e.source === "term:t-togaki" || e.target === "term:t-togaki");
    const neighbourIds = new Set(adjacent.map((e) => (e.source === "term:t-togaki" ? e.target : e.source)));
    expect(neighbourIds.size).toBeGreaterThan(1);
    for (const n of nodes()) {
      const id = n.getAttribute("data-node-id")!;
      if (id === "term:t-togaki") continue;
      expect(n).toHaveAttribute("data-state", neighbourIds.has(id) ? "neighbor" : "dimmed");
    }
    for (const e of screen.getAllByTestId("graph-edge")) {
      const isAdjacent = adjacent.some((a) => a.id === e.getAttribute("data-edge-id"));
      expect(e).toHaveAttribute("data-state", isAdjacent ? "highlighted" : "dimmed");
      expect(e).toHaveClass(isAdjacent ? "is-highlighted" : "is-dimmed");
    }

    // Clicking the empty canvas clears the selection.
    const canvas = screen.getByTestId("graph-canvas");
    fireEvent.pointerDown(canvas, { button: 0, clientX: 5, clientY: 5 });
    fireEvent.pointerUp(canvas, { clientX: 5, clientY: 5 });
    expect(screen.queryByTestId("node-inspector")).toBeNull();
    expect(nodes().every((n) => n.getAttribute("data-state") === "default")).toBe(true);
  });

  it("shows term meaning, source project and background in the inspector", async () => {
    const { user } = setup();
    await loaded();
    await user.click(node("term:t-togaki"));
    const panel = screen.getByRole("complementary", { name: "ノード詳細" });
    expect(within(panel).getByRole("heading", { name: "ト書き" })).toBeInTheDocument();
    expect(within(panel).getByText("意味")).toBeInTheDocument();
    expect(within(panel).getByText("親シナリオに紐づく枝葉の条件や派生ユースケース。")).toBeInTheDocument();
    const source = within(panel).getByText("出典プロジェクト").closest(".field") as HTMLElement;
    expect(within(source).getByText("daihon")).toBeInTheDocument();
    expect(within(panel).getByText(/台本のト書きになぞらえ/)).toBeInTheDocument();
    expect(within(panel).getByText("decision:d-togaki")).toBeInTheDocument();
  });

  it("shows a decision's conclusion, background and trade-offs", async () => {
    const { user } = setup();
    await loaded();
    await user.click(node("decision:d-sqlite"));
    const panel = screen.getByTestId("node-inspector");
    expect(within(panel).getByText("結論")).toBeInTheDocument();
    expect(within(panel).getByText(/rusqlite でローカル DB に永続化/)).toBeInTheDocument();
    expect(within(panel).getByText("理由・背景")).toBeInTheDocument();
    expect(within(panel).getByText(/オフラインでも使え/)).toBeInTheDocument();
    expect(within(panel).getByText("トレードオフ")).toBeInTheDocument();
    expect(within(panel).getByText("複数端末での同期はできない。")).toBeInTheDocument();
  });

  it("shows Daihon progress, the stop point and drift state for a scenario", async () => {
    const { user } = setup();
    await loaded();
    await user.click(node("scenario:p-kantoku:kantoku-overseer-e2e-dev"));
    const panel = screen.getByTestId("node-inspector");
    expect(within(panel).getByText("P0")).toBeInTheDocument();
    expect(within(panel).getByText("DRIFT")).toBeInTheDocument();
    expect(within(panel).getByTestId("scenario-progress")).toHaveTextContent("1/5 ステップ通過");
    expect(within(panel).getByText("停止箇所")).toBeInTheDocument();
    expect(within(panel).getByText(/Step 2: 作業エージェントへの自動タスク振り分けと実行（s2-c1）/)).toBeInTheDocument();
    expect(within(panel).getByText(/タスク内容に応じて作業エージェントを自動選定できる/)).toBeInTheDocument();
    expect(within(panel).getByText(/\[DRIFT\] 同じ停止箇所で 3 回連続停止/)).toBeInTheDocument();
  });

  it("lists related nodes and hops to one, moving selection and focus", async () => {
    const { user } = setup();
    await loaded();
    await user.click(node("term:t-togaki"));
    const panel = screen.getByTestId("node-inspector");
    const related = within(panel).getAllByTestId("related-node");
    expect(related.map((r) => r.getAttribute("data-node-id"))).toEqual(
      expect.arrayContaining(["project:p-daihon", "decision:d-togaki"]),
    );
    expect(within(panel).getByText(/derived_from/)).toBeInTheDocument();

    await user.click(within(panel).getByRole("button", { name: "ト書きは親シナリオ通過後に検証する へ移動" }));
    const hopped = screen.getByTestId("node-inspector");
    expect(hopped).toHaveAttribute("data-node-id", "decision:d-togaki");
    expect(node("decision:d-togaki")).toHaveAttribute("data-state", "selected");
    expect(node("term:t-togaki")).toHaveAttribute("data-state", "neighbor");
    expect(screen.getByTestId("graph-canvas")).toHaveAttribute("data-focus-id", "decision:d-togaki");
    // Centred on the new node.
    const m = /translate\(([-\d.]+) ([-\d.]+)\)/.exec(node("decision:d-togaki").getAttribute("transform")!)!;
    expect(tx() + Number(m[1]) * scale()).toBeCloseTo(480, 0);

    // Hop again (to the project) — multi-hop exploration.
    await user.click(within(hopped).getByRole("button", { name: "daihon へ移動" }));
    expect(screen.getByTestId("node-inspector")).toHaveAttribute("data-node-id", "project:p-daihon");
    expect(within(screen.getByTestId("node-inspector")).getByText("/Users/demo/daihon")).toBeInTheDocument();
  });

  it("hopping to a node hidden by the filters widens them so the node is shown", async () => {
    const { user } = setup();
    await loaded();
    await user.click(kindChip(/^Project/)); // hide projects
    await user.click(node("term:t-togaki"));
    await user.click(within(screen.getByTestId("node-inspector")).getByRole("button", { name: "daihon へ移動" }));
    expect(kindChip(/^Project/)).toHaveAttribute("aria-pressed", "true");
    expect(node("project:p-daihon")).toHaveAttribute("data-state", "selected");
  });

  it("selects with the keyboard (Enter on a focused node)", async () => {
    const { user } = setup();
    await loaded();
    node("term:t-drift").focus();
    await user.keyboard("{Enter}");
    expect(screen.getByTestId("node-inspector")).toHaveAttribute("data-node-id", "term:t-drift");
    await user.click(screen.getByRole("button", { name: "詳細を閉じる" }));
    expect(screen.queryByTestId("node-inspector")).toBeNull();
  });
});

describe("context graph — loading states", () => {
  it("shows an error when the graph cannot be loaded", async () => {
    const { api } = fakeApi();
    api.getContextGraph = async () => {
      throw new Error("db locked");
    };
    render(<GraphView api={api} projects={[]} currentProjectId={null} />);
    expect(await screen.findByRole("alert")).toHaveTextContent("db locked");
  });

  it("shows an empty state without memory", async () => {
    const { api } = fakeApi({ empty: true });
    render(<GraphView api={api} projects={[]} currentProjectId={null} />);
    expect(await screen.findByText(/まだ記憶がありません/)).toBeInTheDocument();
  });
});
