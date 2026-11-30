import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import PartsBoardView from "./PartsBoardView";
import PlanCard from "../components/PlanCard";
import { fakeApi } from "../test/fakes";
import type { PartState, Plan } from "../api";

function makeParallelPlan(partCount = 8): Plan {
  const parts: PartState[] = Array.from({ length: partCount }, (_, idx) => {
    const num = idx + 1;
    const isBase = num === 1;
    const isFinal = num === partCount;
    const key = isBase ? "foundation" : isFinal ? "integration" : `module-${num}`;
    const wave = isBase ? 0 : isFinal ? 2 : 1;
    const deps = isBase ? [] : isFinal ? ["module-2", "module-3"] : ["foundation"];
    const status =
      num === 1
        ? "merged"
        : num === 2
          ? "review_pending"
          : num === 3
            ? "running"
            : num === 4
              ? "verifying"
              : "pending";
    return {
      step_id: `step-${num}`,
      part_key: key,
      title: isBase ? "共通基盤" : isFinal ? "全体統合" : `機能パーツ ${num}`,
      wave,
      depends_on: deps,
      acceptance_criteria: [`${key} の単体テストが通る`],
      verification_commands: [`pytest tests/test_${key}.py`],
      status,
      assigned_agent: num % 2 === 0 ? "claude" : "codex",
      worktree_path: status === "review_pending" ? `/tmp/wt/${key}` : null,
      branch_name: status === "review_pending" ? `kantoku/part-${key}` : null,
      attempts: status === "pending" ? 0 : 1,
      summary: status === "merged" || status === "review_pending" ? `${key} を実装して単体テストを通しました` : null,
      changed_files: status === "pending" ? [] : [{ path: `src/${key}.py`, change: "added" }],
      verification_results:
        status === "merged" || status === "review_pending"
          ? [
              {
                command: `pytest tests/test_${key}.py`,
                purpose: "パーツ単体テスト",
                exit_code: 0,
                success: true,
                stdout_tail: "1 passed",
                stderr_tail: "",
                duration_ms: 820,
              },
            ]
          : [],
      review_feedback: null,
      error: null,
      started_at: status === "pending" ? null : "2026-11-27T12:00:00Z",
      finished_at: status === "merged" ? "2026-11-27T12:01:00Z" : null,
    };
  });

  return {
    id: "plan-parts-1",
    project_id: "p-kantoku",
    goal: "シナリオを複数パーツに分割して並列開発する",
    status: "executing",
    summary: `全 ${partCount} パーツ`,
    approach: "### 方針\n\n- パーツ分割",
    details_json: JSON.stringify({
      execution_strategy: "parallel_parts",
      max_parallel_workers: 4,
      require_part_approval: true,
      parts,
    }),
    steps: parts.map((pt, i) => ({
      id: pt.step_id,
      position: i + 1,
      title: pt.title,
      kind: pt.part_key === "foundation" ? "design" : pt.part_key === "integration" ? "test" : "implement",
      instructions:
        pt.part_key === "foundation"
          ? "共通の型定義とディレクトリ構成を整える。"
          : pt.part_key === "integration"
            ? "全パーツを結合した統合テストを実行する。検証コマンドを `KANTOKU_VERIFY: pytest` 行で出力する。"
            : `${pt.title} のコア処理と単体テストを実装する。`,
      expected_paths: pt.part_key === "integration" ? ["tests/**"] : [`src/${pt.part_key}.py`],
      status: pt.status === "merged" ? "completed" : "pending",
      assigned_agent: pt.assigned_agent,
      routing_reason: null,
    })),
  };
}

describe("PartsBoardView", () => {
  it("renders unbounded parts grouped by dependency waves, filters and kanban toggle", async () => {
    const { api } = fakeApi();
    const project = api.data.projects[0];
    api.data.plans.push(makeParallelPlan(10));
    const user = userEvent.setup();

    render(<PartsBoardView api={api} project={project} />);

    // All 10 parts render without any cap across Wave 1, 2, 3.
    const cards = await screen.findAllByTestId("part-card");
    expect(cards).toHaveLength(10);
    expect(screen.getByTestId("wave-section-0")).toBeInTheDocument();
    expect(screen.getByTestId("wave-section-1")).toBeInTheDocument();
    expect(screen.getByTestId("wave-section-2")).toBeInTheDocument();
    expect(screen.getByTestId("parts-review-banner")).toHaveTextContent("確認待ちのパーツが 1 件あります");

    // Filter to 確認待ち only.
    await user.click(screen.getByRole("tab", { name: /確認待ち/ }));
    expect(screen.getAllByTestId("part-card")).toHaveLength(1);

    // Switch back to すべて and switch to ステータス別 (kanban) layout.
    await user.click(screen.getByRole("tab", { name: /すべて/ }));
    await user.click(screen.getByRole("button", { name: "ステータス別" }));
    expect(screen.getAllByTestId("part-card")).toHaveLength(10);
  });

  it("supports inline OK approval, revision feedback and diff inspection modal", async () => {
    const { api } = fakeApi();
    const project = api.data.projects[0];
    api.data.plans.push(makeParallelPlan(4));
    const approveSpy = vi.spyOn(api, "approvePart");
    const reviseSpy = vi.spyOn(api, "requestPartRevision");
    const user = userEvent.setup();

    render(<PartsBoardView api={api} project={project} />);
    const reviewCard = (await screen.findAllByTestId("part-card")).find(
      (el) => el.getAttribute("data-part-key") === "module-2",
    )!;

    // Open diff detail modal via the inline review button and verify portal + context.
    await user.click(within(reviewCard).getByRole("button", { name: "差分・詳細を確認" }));
    const modal = await screen.findByTestId("part-detail-modal");
    expect(modal.parentElement).toBe(document.body);
    expect(within(modal).getByTestId("modal-approval-guide")).toHaveTextContent(
      "承認のお願い：このパーツの変更をメインへ統合してよいですか？",
    );
    expect(modal).toHaveTextContent("実装結果サマリー（作業エージェント報告）");
    expect(modal).toHaveTextContent("module-2 を実装して単体テストを通しました");
    await waitFor(() => expect(modal).toHaveTextContent("src/module-2.ts"));
    await user.click(within(modal).getByRole("button", { name: "閉じる" }));

    // Send revision feedback from inline card.
    await user.click(within(reviewCard).getByRole("button", { name: "修正を指示" }));
    await user.type(within(reviewCard).getByRole("textbox"), "境界値テストも追加してください");
    await user.click(within(reviewCard).getByRole("button", { name: "修正を依頼して再テスト" }));
    expect(reviseSpy).toHaveBeenCalledWith("plan-parts-1", "module-2", "境界値テストも追加してください");

    // Put another part into review_pending via fakeApi and test OK approval.
    const plan = api.data.plans.find((p) => p.id === "plan-parts-1")!;
    const d = JSON.parse(plan.details_json!);
    d.parts[2].status = "review_pending";
    plan.details_json = JSON.stringify(d);
    await user.click(screen.getByRole("button", { name: "更新" }));
    const card3 = (await screen.findAllByTestId("part-card")).find(
      (el) => el.getAttribute("data-part-key") === "module-3",
    )!;
    await user.click(within(card3).getByRole("button", { name: "OK（承認して統合）" }));
    expect(approveSpy).toHaveBeenCalledWith("plan-parts-1", "module-3");
  });

  it("lets the user answer a non-blocking needs_input part inline from the board", async () => {
    const { api } = fakeApi();
    const project = api.data.projects[0];
    const p = makeParallelPlan(3);
    const d = JSON.parse(p.details_json!);
    d.parts[1].status = "needs_input";
    d.parts[1].pending_question_id = "q-part-2";
    d.parts[1].blocker_question = "出力形式は JSON と YAML のどちらにしますか？";
    p.details_json = JSON.stringify(d);
    api.data.plans.push(p);
    api.data.pendingQuestions = [
      {
        id: "q-part-2",
        kind: "execution_blocker",
        project_id: project.id,
        session_id: "s-1",
        plan_id: p.id,
        part_key: "module-2",
        original_request: "パーツ作業中の確認",
        intro: null,
        questions: [{ id: "q1", question: "出力形式は？", why: null, options: [] }],
        created_at: "2026-11-27T12:00:00Z",
        created_unix: 1795780800,
        status: "open",
      },
    ];
    const answerSpy = vi.spyOn(api, "answerClarification");
    const user = userEvent.setup();

    render(<PartsBoardView api={api} project={project} />);
    const blockedCard = (await screen.findAllByTestId("part-card")).find(
      (el) => el.getAttribute("data-part-key") === "module-2",
    )!;
    expect(blockedCard).toHaveTextContent("回答待ち");
    expect(blockedCard).toHaveTextContent("出力形式は JSON と YAML のどちらにしますか？");

    const box = within(blockedCard).getByTestId("part-answer-box");
    await user.type(within(box).getByRole("textbox"), "JSON でお願いします");
    await user.click(within(box).getByRole("button", { name: "回答して作業を再開" }));
    expect(answerSpy).toHaveBeenCalledWith("q-part-2", [{ question_id: "q1", answer: "JSON でお願いします" }], false);
  });

  it("explains what each part builds, hides raw KANTOKU_* directives, and states what approval unlocks", async () => {
    const { api } = fakeApi();
    const project = api.data.projects[0];
    api.data.plans.push(makeParallelPlan(5));

    render(<PartsBoardView api={api} project={project} />);
    const cards = await screen.findAllByTestId("part-card");

    const reviewCard = cards.find((el) => el.getAttribute("data-part-key") === "module-2")!;
    expect(reviewCard).toHaveTextContent("実装");
    expect(within(reviewCard).getByTestId("part-scope")).toHaveTextContent("機能パーツ 2 のコア処理と単体テストを実装する。");
    expect(reviewCard).toHaveTextContent("後続:");
    expect(reviewCard).toHaveTextContent("integration");
    expect(reviewCard).toHaveTextContent("src/module-2.py");
    const guide = within(reviewCard).getByTestId("part-approval-guide");
    expect(guide).toHaveTextContent("承認のお願い：このパーツの変更をメインへ統合してよいですか？");
    expect(guide).toHaveTextContent("「全体統合」(integration)");

    const integrationCard = cards.find((el) => el.getAttribute("data-part-key") === "integration")!;
    expect(integrationCard).toHaveTextContent("テスト");
    const scope = within(integrationCard).getByTestId("part-scope");
    expect(scope).toHaveTextContent("全パーツを結合した統合テストを実行する。");
    expect(scope).not.toHaveTextContent("KANTOKU_VERIFY");
    expect(scope).toHaveTextContent("tests/**");
  });
});

describe("PlanCard — parallel parts controls", () => {
  it("renders wave preview and calls onUpdateOptions when changing strategy, concurrency and checkpoint", async () => {
    const user = userEvent.setup();
    const onUpdateOptions = vi.fn();
    const p = { ...makeParallelPlan(4), status: "planning" };
    render(<PlanCard plan={p} onApprove={() => {}} onUpdateOptions={onUpdateOptions} />);

    expect(screen.getByTestId("plan-parts-preview")).toBeInTheDocument();
    expect(screen.getAllByTestId("plan-part-tile")).toHaveLength(4);

    await user.selectOptions(screen.getByLabelText("最大並列数"), "6");
    expect(onUpdateOptions).toHaveBeenCalledWith("parallel_parts", 6, true);

    await user.click(screen.getByLabelText(/パーツごとにユーザー確認を挟む/));
    expect(onUpdateOptions).toHaveBeenCalledWith("parallel_parts", 4, false);

    await user.click(screen.getByRole("button", { name: "順次実行" }));
    expect(onUpdateOptions).toHaveBeenCalledWith("sequential", 4, true);
  });
});
