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

  it("protects Daihon source-of-truth capabilities, highlights coverage gaps, and lets users edit proposed items", async () => {
    const user = userEvent.setup();
    const onUpdateCapabilities = vi.fn();
    const base = makeParallelPlan(2);
    const d = JSON.parse(base.details_json!);
    d.parts[0].capability_ids = ["s1-c1"];
    d.parts[1].capability_ids = ["s1-c1"];
    d.capabilities = [
      {
        daihon_check_id: "s1-c1",
        daihon_scenario_id: "remote-flow",
        title: "他端末のアプリ一覧を出せる",
        mode: "auto",
        origin: "daihon",
        status: "unstarted",
      },
      {
        daihon_check_id: "s1-c2",
        daihon_scenario_id: "remote-flow",
        title: "キーボード入力を受け付ける",
        mode: "manual",
        origin: "daihon",
        status: "unstarted",
      },
    ];
    const daihonPlan: Plan = { ...base, status: "planning", details_json: JSON.stringify(d) };
    const { rerender } = render(
      <PlanCard plan={daihonPlan} onApprove={() => {}} onUpdateCapabilities={onUpdateCapabilities} />,
    );

    expect(screen.getByTestId("cap-origin-badge")).toHaveTextContent("Daihon 正本（保護・上書きしません）");
    expect(screen.getByTestId("plan-capability-gap")).toHaveTextContent("s1-c2「キーボード入力を受け付ける」");
    expect(screen.queryByLabelText("できること項目を追加")).not.toBeInTheDocument();

    // Proposed items (when Daihon had no checks yet) ARE editable before approval.
    d.capabilities = [
      {
        daihon_check_id: "s1-c1",
        title: "初期提案項目",
        mode: "auto",
        origin: "proposed",
        status: "unstarted",
      },
    ];
    const proposedPlan: Plan = { ...base, status: "planning", details_json: JSON.stringify(d) };
    rerender(<PlanCard plan={proposedPlan} onApprove={() => {}} onUpdateCapabilities={onUpdateCapabilities} />);

    expect(screen.getByTestId("cap-origin-badge")).toHaveTextContent("提案候補（目通し・承認後に Daihon へ追記）");
    await user.type(screen.getByLabelText("できること項目を追加"), "Command N で新しいウィンドウが開く");
    await user.click(screen.getByRole("button", { name: "追加" }));
    expect(onUpdateCapabilities).toHaveBeenCalledWith(
      expect.arrayContaining([
        expect.objectContaining({ daihon_check_id: "s1-c1", title: "初期提案項目" }),
        expect.objectContaining({
          daihon_check_id: "s1-c2",
          title: "Command N で新しいウィンドウが開く",
          origin: "proposed",
        }),
      ]),
    );
  });
});

describe("PartsBoardView — Phase 1 capabilities, VerifyPending timer & self-report feed", () => {
  it("opens on できること別 view, shows VerifyPending wait timer, highlights coverage gaps, and labels self-reports", async () => {
    const { api } = fakeApi();
    const project = api.data.projects[0];
    const base = makeParallelPlan(2);
    const d = JSON.parse(base.details_json!);
    const fortyFiveSecsAgo = new Date(Date.now() - 45_000).toISOString();
    d.parts[0].status = "merged";
    d.parts[0].capability_ids = ["s1-c1"];
    d.parts[1].status = "merged";
    d.parts[1].capability_ids = ["s1-c2"];
    d.parts[1].last_achieved = "キーボード転送ハンドラを実装した";
    d.capabilities = [
      {
        daihon_check_id: "s1-c1",
        daihon_scenario_id: "seguito-flow",
        title: "アプリ一覧を出せる",
        mode: "auto",
        origin: "daihon",
        status: "passed",
        last_verified_at: fortyFiveSecsAgo,
      },
      {
        daihon_check_id: "s1-c2",
        daihon_scenario_id: "seguito-flow",
        title: "キーボード入力を受け付ける",
        mode: "auto",
        origin: "daihon",
        status: "verify_pending",
        verify_pending_since: fortyFiveSecsAgo,
        verify_requested_at: fortyFiveSecsAgo,
        last_linked_merge_at: fortyFiveSecsAgo,
        needs_reverify: true,
      },
      {
        daihon_check_id: "s1-c3",
        daihon_scenario_id: "seguito-flow",
        title: "Command N で新しいウィンドウを増やせる",
        mode: "manual",
        origin: "daihon",
        status: "unstarted",
      },
    ];
    d.progress_reports = [
      {
        id: "pr-1",
        part_key: d.parts[1].part_key,
        part_title: d.parts[1].title,
        worker: "agy",
        capability_ids: ["s1-c2"],
        achieved_self_report: "キーボード入力イベントの転送処理を実装した",
        decisions: ["キーリピート間隔は OS 既定値をそのまま使う"],
        spec_changes: ["修飾キー単独押下は送らない仕様に調整した"],
        created_at: fortyFiveSecsAgo,
      },
    ];
    base.details_json = JSON.stringify(d);
    api.data.plans.push(base);

    render(<PartsBoardView api={api} project={project} />);

    // Defaults to 「できること別」 when capabilities exist.
    const board = await screen.findByTestId("capabilities-board");
    expect(board).toBeInTheDocument();

    // Unassigned capability is highlighted as a coverage gap ("抜け").
    const gapBanner = screen.getByTestId("capability-gap-banner");
    expect(gapBanner).toHaveTextContent("抜けている項目（どのタスクにも未割当）が 1 件あります");
    expect(gapBanner).toHaveTextContent("s1-c3「Command N で新しいウィンドウを増やせる」");

    // Passed vs VerifyPending cards are clearly distinct, with elapsed timer on VerifyPending.
    const capCards = screen.getAllByTestId("capability-card");
    const c1 = capCards.find((el) => el.getAttribute("data-check-id") === "s1-c1")!;
    const c2 = capCards.find((el) => el.getAttribute("data-check-id") === "s1-c2")!;
    expect(within(c1).getByTestId("capability-status-pill")).toHaveTextContent("通った（Daihon 検証済み）");
    expect(within(c2).getByTestId("capability-status-pill")).toHaveTextContent("検証待ち（Daihon 未検証）");
    const timer = within(c2).getByTestId("cap-verify-timer");
    expect(timer).toHaveTextContent("Daihon 監視役へ即時検証を依頼済み");
    expect(timer).toHaveTextContent(/検証待ち経過 \d+秒/);

    // Micro progress feed clearly marks worker output as 自己申告 alongside decisions & spec changes.
    const feed = screen.getByTestId("progress-reports-feed");
    expect(within(feed).getByTestId("self-report-badge")).toHaveTextContent("実装ワーカーの自己申告");
    expect(feed).toHaveTextContent("キーボード入力イベントの転送処理を実装した");
    expect(feed).toHaveTextContent("キーリピート間隔は OS 既定値をそのまま使う");
    expect(feed).toHaveTextContent("修飾キー単独押下は送らない仕様に調整した");
  });

  it("displays effective concurrency and fallback reason banner when runtime concurrency is capped", async () => {
    const { api } = fakeApi();
    const project = api.data.projects[0];
    const base = makeParallelPlan(3);
    const d = JSON.parse(base.details_json!);
    d.max_parallel_workers = 10;
    d.effective_parallel_workers = 1;
    d.parallel_fallback_reason =
      "Git worktree 隔離を準備できないため 1 並列で安全に実行中（初回コミット未作成）";
    d.parts[0].status = "running";
    d.parts[1].status = "pending";
    d.parts[2].status = "pending";
    base.details_json = JSON.stringify(d);
    api.data.plans.push(base);

    render(<PartsBoardView api={api} project={project} />);

    const slotsPill = await screen.findByTestId("parallel-slots-pill");
    expect(slotsPill).toHaveTextContent("並列枠 1 / 1（設定 10）");
    expect(slotsPill).toHaveClass("fallback-warn");

    const banner = screen.getByTestId("parallel-fallback-banner");
    expect(banner).toHaveTextContent(
      "Git worktree 隔離を準備できないため 1 並列で安全に実行中（初回コミット未作成）",
    );
  });

  it("renders human verification guide, copyable commands, and OK/NG actions for manual verify_pending items", async () => {
    const { api } = fakeApi();
    const project = api.data.projects[0];
    const base = makeParallelPlan(2);
    const d = JSON.parse(base.details_json!);
    const twoMinAgo = new Date(Date.now() - 120_000).toISOString();
    d.usage_commands = ["cargo install --path crates/eddy-cli"];
    d.command_purposes = { "cargo install --path crates/eddy-cli": "修正済みバイナリを入れ直す" };
    d.parts[0].status = "merged";
    d.parts[0].capability_ids = ["s1-c1"];
    d.parts[0].changed_files = [{ path: "docs/diagnosis.md", change: "added" }];
    d.parts[1].status = "merged";
    d.parts[1].capability_ids = ["s1-c2"];
    d.capabilities = [
      {
        daihon_check_id: "s1-c1",
        daihon_scenario_id: "eddy-clip",
        title: "日本語のクリップボードが文字化けせずに出る",
        mode: "manual",
        origin: "daihon",
        status: "verify_pending",
        verify_pending_since: twoMinAgo,
        manual_commands: ["cargo install --path crates/eddy-cli"],
        manual_steps: [
          "上のコマンドで最新の eddy をインストールする",
          "herdr で日本語をコピーして確認画面を開く",
          "Source: [Clipboard] の日本語が化けず読めれば OK",
        ],
      },
      {
        daihon_check_id: "s1-c2",
        daihon_scenario_id: "eddy-clip",
        title: "実機診断ドキュメントが docs に残っている",
        mode: "manual",
        origin: "daihon",
        status: "verify_pending",
        verify_pending_since: twoMinAgo,
      },
    ];
    base.details_json = JSON.stringify(d);
    api.data.plans.push(base);

    const markSpy = vi.spyOn(api, "markManualCapability");
    const genSpy = vi.spyOn(api, "generateManualGuide");
    const onAskInChat = vi.fn();
    const user = userEvent.setup();

    render(<PartsBoardView api={api} project={project} onAskInChat={onAskInChat} />);

    // Prominent top banner & summary count specifically for human manual verification.
    expect(await screen.findByTestId("manual-verify-banner")).toHaveTextContent(
      "あなたが実機で確認できる手動項目が 2 件あります",
    );
    expect(screen.getByTestId("cap-sum-manual-pending")).toHaveTextContent("手動確認待ち（あなた） 2");

    const cards = screen.getAllByTestId("capability-card");
    const c1 = cards.find((el) => el.getAttribute("data-check-id") === "s1-c1")!;
    const c2 = cards.find((el) => el.getAttribute("data-check-id") === "s1-c2")!;

    // Manual items show "手動確認待ち（あなた）" and MUST NOT show misleading Daihon watcher wait text.
    expect(within(c1).getByTestId("capability-status-pill")).toHaveTextContent("手動確認待ち（あなた）");
    expect(within(c1).queryByTestId("cap-verify-timer")).not.toBeInTheDocument();

    // Explicit guide steps, command & purpose render clearly inside the card.
    const guide1 = within(c1).getByTestId("cap-manual-guide");
    expect(guide1).toHaveTextContent("あなたが確認する手順");
    expect(guide1).toHaveTextContent("cargo install --path crates/eddy-cli");
    expect(guide1).toHaveTextContent("修正済みバイナリを入れ直す");
    expect(guide1).toHaveTextContent("Source: [Clipboard] の日本語が化けず読めれば OK");
    expect(guide1).toHaveTextContent("docs/diagnosis.md");

    // Clicking "詳しい確認手順を生成" on fallback item s1-c2 generates & persists concrete steps.
    await user.click(within(c2).getByTestId("generate-manual-guide-btn"));
    expect(genSpy).toHaveBeenCalledWith(base.id, "s1-c2");

    // Clicking "確認OK（通ったにする）" on s1-c1 marks it Passed immediately.
    await user.click(within(c1).getByTestId("manual-pass-btn"));
    expect(markSpy).toHaveBeenCalledWith(base.id, "s1-c1", true, null);
    await waitFor(() =>
      expect(within(c1).getByTestId("capability-status-pill")).toHaveTextContent("通った（Daihon 検証済み）"),
    );

    // Clicking "ダメだった" on s1-c2 records NG reason and can open chat pre-filled.
    await user.click(within(c2).getByTestId("manual-fail-toggle-btn"));
    const ngForm = within(c2).getByTestId("manual-ng-form");
    await user.type(within(ngForm).getByRole("textbox"), "docs に原因の記述が足りなかった");
    await user.click(within(ngForm).getByRole("button", { name: "NG を記録して俯瞰チャットで修正依頼" }));
    expect(markSpy).toHaveBeenCalledWith(base.id, "s1-c2", false, "docs に原因の記述が足りなかった");
    expect(onAskInChat).toHaveBeenCalledWith(expect.stringContaining("s1-c2"));
  });
});
