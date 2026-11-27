/**
 * Plan approval card readability: structured approach, the ordered step
 * pipeline with the agent in charge, and the ordered verification commands
 * with purpose tooltips.
 */
import { act, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import PlanCard from "./PlanCard";
import type { Plan, PlanStep } from "../api";

function step(position: number, agent: string, status = "pending", title = `ステップ ${position} の作業`): PlanStep {
  return {
    id: `s${position}`,
    position,
    title,
    status,
    assigned_agent: agent,
    routing_reason: `${agent} が得意な作業`,
    result_summary: status === "completed" ? "完了しました" : null,
  };
}

function plan(overrides: Partial<Plan> = {}, details: Record<string, unknown> = {}): Plan {
  return {
    id: "plan-1",
    project_id: "p1",
    goal: "声のペルソナ変換ツール",
    status: "planning",
    summary: "3 段階で作ります",
    approach:
      "【構成】録音・変換・評価に分けます。 - 段階A：DSP で低遅延変換 - 段階B：AI エンジン " +
      "【ペルソナ声の作り方】(1) 録音を集める (2) 特徴量を抽出する (3) 保存する",
    details_json: JSON.stringify({
      verification_commands: ["uv sync", "uv run pytest -q", "uv run voicekit live --engine dsp --report-latency"],
      usage_commands: ["uv run voicekit devices"],
      ...details,
    }),
    steps: [step(1, "claude"), step(2, "claude"), step(3, "codex"), step(4, "agy")],
    ...overrides,
  };
}

describe("PlanCard — approach", () => {
  it("renders an unstructured approach with headings, a bullet list and a numbered list", () => {
    render(<PlanCard plan={plan()} />);
    const approach = screen.getByTestId("plan-approach");
    expect(within(approach).getByRole("heading", { name: "構成" })).toBeInTheDocument();
    expect(within(approach).getByRole("heading", { name: "ペルソナ声の作り方" })).toBeInTheDocument();
    const lists = within(approach).getAllByRole("list");
    const ul = lists.find((l) => l.tagName === "UL")!;
    const ol = lists.find((l) => l.tagName === "OL")!;
    expect(within(ul).getAllByRole("listitem").map((li) => li.textContent)).toEqual([
      "段階A：DSP で低遅延変換",
      "段階B：AI エンジン",
    ]);
    expect(within(ol).getAllByRole("listitem").map((li) => li.textContent)).toEqual([
      "録音を集める",
      "特徴量を抽出する",
      "保存する",
    ]);
    expect(approach.textContent).not.toContain("【");
  });

  it("renders an approach that is already Markdown as is", () => {
    render(<PlanCard plan={plan({ approach: "### 進め方\n\n- 先に CLI\n- 次に GUI" })} />);
    const approach = screen.getByTestId("plan-approach");
    expect(within(approach).getByRole("heading", { name: "進め方" })).toBeInTheDocument();
    expect(within(approach).getByText("先に CLI").tagName).toBe("LI");
  });
});

describe("PlanCard — verification commands", () => {
  it("renders inline code pills inside goal, summary, and step titles", () => {
    render(
      <PlanCard
        plan={plan({
          goal: "Daihon の `veilvoice-stream-video-e2e` を通す",
          summary: "未達シナリオ `veilvoice-stream-video-e2e` を本筋にします。",
        })}
      />,
    );
    const heading = screen.getByRole("heading", { level: 3 });
    expect(heading.querySelector("code")?.textContent).toBe("veilvoice-stream-video-e2e");
    expect(heading.textContent).not.toContain("`");
    const summaryEl = screen.getByText(/未達シナリオ/).closest("p")!;
    expect(summaryEl.querySelector("code")?.textContent).toBe("veilvoice-stream-video-e2e");
  });

  it("lists commands top to bottom as a numbered <ol>, verification first, then usage", () => {
    render(<PlanCard plan={plan()} />);
    const list = screen.getByRole("list", { name: "検証コマンド（実行順）" });
    expect(list.tagName).toBe("OL");
    const rows = within(list).getAllByRole("listitem");
    expect(rows.map((r) => r.querySelector("code")?.textContent)).toEqual([
      "uv sync",
      "uv run pytest -q",
      "uv run voicekit live --engine dsp --report-latency",
      "uv run voicekit devices",
    ]);
    expect(rows.map((r) => r.querySelector(".command-no")?.textContent)).toEqual(["1", "2", "3", "4"]);
    expect(rows.map((r) => r.querySelector(".command-kind")?.textContent)).toEqual(["自動検証", "自動検証", "自動検証", "完成後検証"]);
    expect(within(rows[0]).getByRole("button", { name: "コマンド 1 をコピー" })).toBeInTheDocument();
  });

  it("shows the command's purpose in a tooltip on hover and on keyboard focus (title too)", async () => {
    const user = userEvent.setup();
    render(
      <PlanCard plan={plan({}, { command_purposes: { "uv sync": "依存関係を lock 通りに入れ直して環境を揃える" } })} />,
    );
    const rows = screen.getAllByTestId("command-row");
    expect(screen.queryByRole("tooltip")).toBeNull();

    // Purpose given by the overseer.
    await user.hover(rows[0]);
    expect(screen.getByRole("tooltip")).toHaveTextContent("依存関係を lock 通りに入れ直して環境を揃える");
    expect(rows[0]).toHaveAttribute("title", "依存関係を lock 通りに入れ直して環境を揃える");
    await user.unhover(rows[0]);
    expect(screen.queryByRole("tooltip")).toBeNull();

    // Inferred purpose for a saved plan without command_purposes.
    await user.hover(rows[2]);
    expect(screen.getByRole("tooltip")).toHaveTextContent(
      "DSP（信号処理）エンジンで、リアルタイム変換（ライブモード）を起動し、処理の遅延（レイテンシ）も計測して報告します。",
    );
    await user.unhover(rows[2]);

    // Keyboard focus opens it too.
    act(() => rows[1].focus());
    expect(screen.getByRole("tooltip")).toHaveTextContent("pytest で自動テストを実行");
    expect(rows[1]).toHaveAttribute("aria-describedby", screen.getByRole("tooltip").id);
  });
});

describe("PlanCard — steps as an ordered pipeline with the division of labour", () => {
  it("has no radio-button-like markers and shows numbered badges, the header and agent counts", () => {
    const { container } = render(<PlanCard plan={plan()} onApprove={() => {}} />);
    expect(container.querySelector("input[type=radio]")).toBeNull();
    expect(screen.queryAllByRole("radio")).toHaveLength(0);
    expect(container.querySelector("svg.lucide-circle")).toBeNull();

    expect(screen.getByRole("heading", { name: "実行ステップと役割分担" })).toBeInTheDocument();
    expect(screen.getByText("上から順にすべて自動実行します")).toBeInTheDocument();
    const summary = screen.getByRole("list", { name: "エージェント別の担当件数" });
    expect(within(summary).getAllByRole("listitem").map((li) => li.textContent)).toEqual(["claude 2", "codex 1", "agy 1"]);

    const steps = screen.getByRole("list", { name: "ステップ一覧" });
    expect(steps.tagName).toBe("OL");
    expect(steps).toHaveClass("pipeline");
    const markers = within(steps).getAllByTestId("step-marker");
    expect(markers.map((m) => m.textContent)).toEqual(["1", "2", "3", "4"]);
    expect(markers[0]).toHaveAccessibleName("ステップ 1（待機中）");
    const badges = within(steps).getAllByText(/^担当: /);
    expect(badges.map((b) => b.textContent)).toEqual(["担当: claude", "担当: claude", "担当: codex", "担当: agy"]);
  });

  it("turns markers into a spinner, ✓ and ✕ as steps run, finish and fail", () => {
    render(
      <PlanCard
        plan={plan({
          status: "executing",
          steps: [step(1, "claude", "completed"), step(2, "codex", "running"), step(3, "agy", "failed")],
        })}
      />,
    );
    const markers = screen.getAllByTestId("step-marker");
    expect(markers.map((m) => m.className)).toEqual(["step-marker done", "step-marker running", "step-marker failed"]);
    expect(markers[0]).toHaveAccessibleName("ステップ 1（完了）");
    expect(markers[1]).toHaveAccessibleName("ステップ 2（実行中）");
    expect(markers[2]).toHaveAccessibleName("ステップ 3（失敗）");
    expect(markers[1].querySelector(".spin")).not.toBeNull();
  });
});
