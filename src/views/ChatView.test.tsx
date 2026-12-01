/**
 * Overseer chat: send / receive, plan approval card → approve_plan +
 * run_plan_autonomous, quiet run status, cross-project citations, the final
 * report and IME-safe input.
 */
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import ChatView from "./ChatView";
import { fakeApi } from "../test/fakes";
import type { ChatResponse, FinalReport, Plan } from "../api";

function setup(options: Parameters<typeof fakeApi>[0] = {}, daihonAutoSync = true) {
  const { api, emit } = fakeApi(options);
  const project = api.data.projects[0];
  const onSessionUsed = vi.fn();
  const user = userEvent.setup();
  const utils = render(
    <ChatView
      api={api}
      project={project}
      projects={api.data.projects}
      sessionId={null}
      onSessionUsed={onSessionUsed}
      daihonAutoSync={daihonAutoSync}
    />,
  );
  return { api, emit, project, user, onSessionUsed, ...utils };
}

const input = () => screen.getByRole("textbox", { name: "俯瞰エージェントへのメッセージ" });

async function send(user: ReturnType<typeof userEvent.setup>, text: string) {
  await user.clear(input());
  await user.type(input(), text);
  await user.keyboard("{Enter}");
}

describe("chat — send and receive", () => {
  it("shows quick prompt chips on an empty conversation and fills the input", async () => {
    const { user } = setup();
    expect(await screen.findByRole("heading", { name: "何を作りましょう？" })).toBeInTheDocument();
    const chips = within(screen.getByLabelText("クイックプロンプト")).getAllByRole("button");
    expect(chips.map((c) => c.textContent)).toEqual(["こういう物が欲しい", "別プロジェクトの用語を尋ねる", "今の状況を聞く"]);
    await user.click(screen.getByRole("button", { name: "別プロジェクトの用語を尋ねる" }));
    expect(input()).toHaveValue("daihonプロジェクトの用語「」ってどういう意味だっけ？");
  });

  it("sends a message to the single overseer and renders the Markdown reply", async () => {
    const { api, user, project, onSessionUsed } = setup();
    const spy = vi.spyOn(api, "sendMessage");
    await send(user, "こんにちは");
    expect(spy).toHaveBeenCalledWith(project.id, null, "こんにちは");
    const timeline = await screen.findByRole("list", { name: "会話" });
    expect(within(timeline).getByText("こんにちは")).toBeInTheDocument();
    expect(within(timeline).getByText(/俯瞰エージェントです/)).toBeInTheDocument();
    expect(within(timeline).getAllByText("俯瞰エージェント").length).toBeGreaterThan(0);
    expect(input()).toHaveValue("");
    expect(onSessionUsed).toHaveBeenCalledWith(expect.stringMatching(/^session-/));
  });

  it("renders headings, lists and code blocks from Markdown", async () => {
    const { api, user } = setup();
    vi.spyOn(api, "sendMessage").mockImplementation(async (_projectId, _sessionId, content) => ({
      session_id: "s1",
      intent: "chat",
      user_message: { id: "u1", session_id: "s1", role: "user", kind: "chat", content, created_at: "" },
      reply: {
        id: "r1",
        session_id: "s1",
        role: "assistant",
        kind: "chat",
        content: "## 見出し\n\n- 項目 A\n- **項目 B**\n\n```bash\nnpm test\n```",
        created_at: "",
      },
      plan: null,
    }));
    await send(user, "md");
    expect(await screen.findByRole("heading", { name: "見出し" })).toBeInTheDocument();
    expect(screen.getByText("項目 A").tagName).toBe("LI");
    expect(screen.getByText("項目 B").tagName).toBe("STRONG");
    expect(screen.getByText("npm test").closest("pre")).not.toBeNull();
    expect(screen.getByRole("button", { name: "コードをコピー" })).toBeInTheDocument();
  });

  it("shows an error when sending fails and keeps the draft", async () => {
    const { api, user } = setup();
    vi.spyOn(api, "sendMessage").mockRejectedValue(new Error("brain offline"));
    await send(user, "テスト");
    expect(await screen.findByRole("alert")).toHaveTextContent("brain offline");
    expect(input()).toHaveValue("テスト");
  });
});

describe("chat — IME-safe input", () => {
  it("does not send while an IME composition is in progress", async () => {
    const { api } = setup();
    const spy = vi.spyOn(api, "sendMessage");
    fireEvent.change(input(), { target: { value: "にほんご" } });
    fireEvent.keyDown(input(), { key: "Enter", isComposing: true });
    fireEvent.keyDown(input(), { key: "Enter", keyCode: 229 });
    expect(spy).not.toHaveBeenCalled();
    expect(input()).toHaveValue("にほんご");
    // Composition finished → Enter sends.
    fireEvent.keyDown(input(), { key: "Enter" });
    await waitFor(() => expect(spy).toHaveBeenCalledWith(expect.any(String), null, "にほんご"));
  });

  it("inserts a newline with Shift+Enter instead of sending", async () => {
    const { api, user } = setup();
    const spy = vi.spyOn(api, "sendMessage");
    await user.type(input(), "1行目{Shift>}{Enter}{/Shift}2行目");
    expect(spy).not.toHaveBeenCalled();
    expect(input()).toHaveValue("1行目\n2行目");
    await user.click(screen.getByRole("button", { name: "送信" }));
    await waitFor(() => expect(spy).toHaveBeenCalledWith(expect.any(String), null, "1行目\n2行目"));
  });

  it("does not send empty or whitespace-only messages", async () => {
    const { api, user } = setup();
    const spy = vi.spyOn(api, "sendMessage");
    await user.type(input(), "   {Enter}");
    expect(spy).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: "送信" })).toBeDisabled();
  });
});

describe("chat — plan approval and autonomous run", () => {
  it("shows the plan card with parallel parts by default and toggles to sequential steps", async () => {
    const { user } = setup();
    await send(user, "挨拶 CLI が欲しい");
    const card = await screen.findByRole("region", { name: "プラン承認カード" });
    expect(card).toHaveAttribute("data-plan-status", "planning");
    expect(within(card).getByText("承認待ち")).toBeInTheDocument();
    expect(within(card).getByText("挨拶 CLI が欲しい")).toBeInTheDocument();
    // Default mode is parallel_parts with wave preview + inline controls.
    expect(within(card).getByTestId("plan-parallel-controls")).toBeInTheDocument();
    expect(within(card).getAllByTestId("plan-part-tile")).toHaveLength(4);
    expect(within(card).getByText("npm test")).toBeInTheDocument();
    expect(within(card).getByText("npm run build")).toBeInTheDocument();
    expect(within(card).getByRole("button", { name: "承認して自律開発を開始" })).toBeEnabled();

    // Switching to 順次実行 shows the classic ordered step pipeline.
    await user.click(within(card).getByRole("button", { name: "順次実行" }));
    const steps = within(within(card).getByRole("list", { name: "ステップ一覧" })).getAllByRole("listitem");
    expect(steps).toHaveLength(4);
    const agents = card.querySelectorAll("[data-agent]");
    expect([...agents].map((a) => a.getAttribute("data-agent"))).toEqual(["claude", "claude", "agy", "codex"]);
    expect(within(card).getByText("選定理由: テストと厳密な修正は codex が得意")).toBeInTheDocument();
  });

  it("approving calls approve_plan then run_plan_autonomous and the run completes with a report", async () => {
    const { api, user } = setup();
    const approve = vi.spyOn(api, "approvePlan");
    const run = vi.spyOn(api, "runPlanAutonomous");
    await send(user, "挨拶 CLI が欲しい");
    await user.click(await screen.findByRole("button", { name: "承認して自律開発を開始" }));
    const planId = api.data.plans[0].id;
    expect(approve).toHaveBeenCalledWith(planId, false);
    expect(run).toHaveBeenCalledWith(planId);
    expect(approve.mock.invocationCallOrder[0]).toBeLessThan(run.mock.invocationCallOrder[0]);

    // The mock runs every step without any human relay and posts the report.
    const report = await screen.findByRole("region", { name: "完了レポート" }, { timeout: 3000 });
    expect(report).toHaveAttribute("data-report-status", "verified");
    expect(within(report).getByText("検証済み")).toBeInTheDocument();
    expect(within(screen.getByRole("region", { name: "プラン承認カード" })).getByText("完了")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "承認して自律開発を開始" })).toBeNull();
    // Progress messages are folded into one quiet log row, not raw chat noise.
    expect(screen.queryByTestId("run-status")).toBeNull();
  });

  it("shows which worker runs which step and a quiet course-correction badge", async () => {
    const { api, emit, user } = setup();
    api.data.settings.parallel_parts_mode = false;
    await send(user, "挨拶 CLI が欲しい");
    const plan = api.data.plans[0];
    // Drive the run with explicit events (the backend's sink).
    const executing: Plan = { ...plan, status: "executing" };
    await emit({ type: "plan_updated", plan: executing });
    expect(screen.getByRole("status", { name: "自律実行の状況" })).toHaveTextContent("次のステップを準備しています");
    await emit({
      type: "step_started",
      plan_id: plan.id,
      step_id: plan.steps[3].id,
      position: 4,
      title: plan.steps[3].title,
      worker: "codex",
      routing_reason: "テストは codex",
      attempt: 2,
    });
    const status = screen.getByRole("status", { name: "自律実行の状況" });
    expect(within(status).getByText("codex")).toBeInTheDocument();
    expect(status).toHaveTextContent("Step 4/4「テストを追加して検証する」");
    expect(status).toHaveTextContent("再試行 2");
    await emit({
      type: "course_correction_issued",
      correction: {
        id: "cc1",
        plan_id: plan.id,
        step_id: plan.steps[2].id,
        step_position: 3,
        attempt: 1,
        deviations: [{ kind: "daihon_drift", detail: "Daihon が [DRIFT] を報告", files: [], scenario_id: "x" }],
        instruction: "本筋へ戻す",
        offending_files: [],
        previous_worker: "claude",
        created_at: "",
      },
    });
    expect(screen.getByTestId("correction-badge")).toHaveTextContent("軌道修正: Step 3 — Daihon が [DRIFT] を報告");
    await emit({ type: "daihon_checked", plan_id: plan.id, headline: "P0 Step 2 で停止中", drift_warnings: 1 });
    expect(status).toHaveTextContent("Daihon: P0 Step 2 で停止中");

    // Progress messages arrive via events and fold into the activity log.
    for (const [i, content] of ["✔️ Step 1/4 完了（claude）", "🧭 軌道修正: 本筋へ戻します"].entries()) {
      await emit({
        type: "message_added",
        message: {
          id: `p${i}`,
          session_id: api.data.sessions[0].id,
          role: "assistant",
          kind: i === 0 ? "progress" : "course_correction",
          content,
          created_at: "",
        },
      });
    }
    const log = screen.getByTestId("activity-log");
    expect(log).toHaveTextContent("作業ログ 2 件");
    expect(log).toHaveTextContent("軌道修正 1");
    expect(screen.queryByRole("dialog", { name: "作業ログ" })).toBeNull();
    await user.click(within(log).getByRole("button", { name: /作業ログ/ }));
    const dialog = screen.getByRole("dialog", { name: "作業ログ" });
    expect(within(dialog).getByText("Step 1/4")).toBeInTheDocument();
    expect(within(dialog).getByText("claude")).toBeInTheDocument();
    expect(within(dialog).getByText("本筋へ戻します")).toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: "作業ログを閉じる" }));
    expect(screen.queryByRole("dialog", { name: "作業ログ" })).toBeNull();

    // Messages of other sessions are ignored.
    await emit({
      type: "message_added",
      message: { id: "other", session_id: "another", role: "assistant", kind: "chat", content: "別セッション", created_at: "" },
    });
    expect(screen.queryByText("別セッション")).toBeNull();
  });

  it("renders the final report with copyable verified commands and usage", async () => {
    const { api, emit, user } = setup();
    const writeText = vi.spyOn(navigator.clipboard, "writeText");
    await send(user, "挨拶 CLI が欲しい");
    const plan = api.data.plans[0];
    const report: FinalReport = {
      plan_id: plan.id,
      status: "verified",
      goal: "挨拶 CLI",
      overview: "名前を渡すと挨拶を表示する CLI が完成しました。",
      deliverable: "greet",
      workdir: "/tmp/greet",
      verified_commands: [
        { command: "cargo test", purpose: "テスト", exit_code: 0, success: true, stdout_tail: "", stderr_tail: "", duration_ms: 10 },
        { command: "./greet Alice", purpose: "動作確認", exit_code: 0, success: true, stdout_tail: "Hello, Alice", stderr_tail: "", duration_ms: 5 },
      ],
      failed_commands: [],
      usage_commands: ["./greet Alice"],
      usage_steps: ["ビルドする: `cargo build`", "実行する: `./greet Alice`"],
      steps: [{ position: 1, title: "実装", worker: "claude", summary: "完了", attempts: 1, changed_files: [] }],
      course_corrections: ["Step 2: 範囲外の変更を戻させた"],
      daihon_watch: null,
      markdown: "## ✅ 完了報告: 挨拶 CLI",
    };
    await emit({
      type: "message_added",
      message: { id: "rep", session_id: api.data.sessions[0].id, role: "assistant", kind: "report", content: report.markdown, created_at: "" },
    });
    await emit({ type: "plan_completed", plan_id: plan.id, report });
    const card = screen.getByRole("region", { name: "完了レポート" });
    expect(within(card).getByRole("heading", { name: "挨拶 CLI" })).toBeInTheDocument();
    expect(within(card).getByText("名前を渡すと挨拶を表示する CLI が完成しました。")).toBeInTheDocument();
    expect(within(card).getByText("/tmp/greet")).toBeInTheDocument();
    expect(within(card).getByText("cargo test")).toBeInTheDocument();
    expect(within(card).getByText("cargo build")).toBeInTheDocument();
    expect(within(card).getByText("Step 2: 範囲外の変更を戻させた")).toBeInTheDocument();
    await user.click(within(card).getByRole("button", { name: "cargo test をコピー" }));
    expect(writeText).toHaveBeenCalledWith("cargo test");
    expect(within(card).getByText("コピーしました")).toBeInTheDocument();
  });

  it("restores a completed plan's report from the stored plan details on reload", async () => {
    const { api } = fakeApi();
    const project = api.data.projects[0];
    const session = await api.createSession(project.id, "前回");
    const resp = await api.sendMessage(project.id, session.id, "挨拶 CLI が欲しい");
    await api.approvePlan(resp.plan!.id, true);
    await waitFor(() => expect(api.data.plans[0].status).toBe("completed"), { timeout: 3000 });
    render(<ChatView api={api} project={project} sessionId={session.id} />);
    const card = await screen.findByRole("region", { name: "完了レポート" });
    expect(within(card).getByText("npm test")).toBeInTheDocument();
  });
});

describe("chat — Daihon auto-registration on approval", () => {
  it("tells the user that approval registers the plan in Daihon (no daihon register)", async () => {
    const { user } = setup();
    await send(user, "挨拶 CLI が欲しい");
    const card = await screen.findByRole("region", { name: "プラン承認カード" });
    expect(within(card).getByTestId("daihon-auto-sync-hint")).toHaveTextContent(
      "承認すると Daihon 台本へ自動登録されます（daihon register 不要）",
    );
    expect(within(card).queryByTestId("daihon-linked")).toBeNull();
  });

  it("hides the hint when auto-registration is turned off", async () => {
    const { user } = setup({}, false);
    await send(user, "挨拶 CLI が欲しい");
    const card = await screen.findByRole("region", { name: "プラン承認カード" });
    expect(within(card).queryByTestId("daihon-auto-sync-hint")).toBeNull();
  });

  it("shows the linked scenario badge after approval and logs the registration", async () => {
    const { api, user } = setup();
    vi.spyOn(api, "runPlanAutonomous").mockResolvedValue({ plan_id: "x", started: false, message: "" });
    await send(user, "挨拶 CLI が欲しい");
    await user.click(await screen.findByRole("button", { name: "承認して自律開発を開始" }));
    const card = screen.getByRole("region", { name: "プラン承認カード" });
    const badge = await within(card).findByTestId("daihon-linked");
    const scenarioId = JSON.parse(api.data.plans[0].details_json ?? "{}").daihon_scenario_id as string;
    expect(scenarioId).toMatch(/^kantoku-plan-/);
    expect(badge).toHaveTextContent(`Daihon 連携済み: ${scenarioId}`);
    expect(within(card).queryByTestId("daihon-auto-sync-hint")).toBeNull();
    expect(screen.getByText(/Daihon 台本へ自動登録しました/)).toBeInTheDocument();
    const scenario = api.data.scenarios[api.data.projects[0].id].find((s) => s.id === scenarioId)!;
    expect(scenario).toMatchObject({ kind: "togaki", priority: "P1", status: "pending" });
  });

  it("adopts the scenario id from a daihon_synced event", async () => {
    const { api, emit, user } = setup();
    await send(user, "挨拶 CLI が欲しい");
    const plan = api.data.plans[0];
    await emit({ type: "plan_updated", plan: { ...plan, status: "approved" } });
    await emit({
      type: "daihon_synced",
      plan_id: plan.id,
      scenario_id: "kantoku-greet-cli-1a2b3c",
      scenario_path: "/repo/scenarios/01-kantoku-greet-cli-1a2b3c.md",
      is_togaki: false,
      initialized: true,
      created: true,
    });
    expect(screen.getByTestId("daihon-linked")).toHaveTextContent("Daihon 連携済み: kantoku-greet-cli-1a2b3c");
  });
});

describe("chat — cross-project Q&A citations", () => {
  it("shows collapsible source cards with project, record kind, reference and date", async () => {
    const { user } = setup();
    await send(user, "daihon プロジェクトのト書きってどういう意味だっけ？");
    const sources = await screen.findByLabelText("出典");
    const cards = within(sources).getAllByTestId("citation-card");
    expect(cards.length).toBeGreaterThan(0);
    const first = cards[0];
    expect(within(first).getByText("ト書き")).toBeInTheDocument();
    expect(within(first).getByText("用語")).toBeInTheDocument();
    expect(within(first).getByText("出典プロジェクト")).toBeInTheDocument();
    expect(within(first).getByText("daihon")).toBeInTheDocument();
    expect(within(first).getByText("decision:d-togaki")).toBeInTheDocument();
    // The answer itself carries the meaning and background.
    expect(screen.getByText(/親シナリオに紐づく枝葉の条件/)).toBeInTheDocument();

    const toggle = within(sources).getByRole("button", { name: /出典 \d+ 件/ });
    expect(toggle).toHaveAttribute("aria-expanded", "true");
    await user.click(toggle);
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(within(sources).queryAllByTestId("citation-card")).toHaveLength(0);
  });

  it("says honestly when nothing is recorded instead of inventing an answer", async () => {
    const { user } = setup();
    await send(user, "架空プロジェクトのフガってどういう意味だっけ？");
    expect(await screen.findByText(/該当する記録は見つかりませんでした/)).toBeInTheDocument();
    expect(screen.getByRole("note")).toHaveTextContent("推測では答えていません");
    expect(screen.queryAllByTestId("citation-card")).toHaveLength(0);
  });
});

describe("chat — plan failure", () => {
  it("shows a notice when the autonomous run stops", async () => {
    const { api, emit, user } = setup();
    await send(user, "挨拶 CLI が欲しい");
    const plan = api.data.plans[0];
    await act(async () => {});
    await emit({ type: "plan_failed", plan_id: plan.id, reason: "軌道修正の上限に達しました" });
    expect(screen.getByRole("status")).toHaveTextContent("自律実行が停止しました: 軌道修正の上限に達しました");
  });
});

describe("chat — optimistic send, live thinking status and the runtime log", () => {
  const typeAndEnter = (text: string) => {
    fireEvent.change(input(), { target: { value: text } });
    fireEvent.keyDown(input(), { key: "Enter" });
  };

  afterEach(() => {
    vi.useRealTimers();
  });

  it("shows the user's bubble at once (even the first message), a ticking timer and the latest log line", async () => {
    vi.useFakeTimers();
    const { api, emit } = setup();
    await act(async () => {});
    let resolve!: (v: ChatResponse) => void;
    const spy = vi.spyOn(api, "sendMessage").mockImplementation(
      () => new Promise<ChatResponse>((r) => {
        resolve = r;
      }),
    );
    expect(screen.getByRole("heading", { name: "何を作りましょう？" })).toBeInTheDocument();

    await act(async () => typeAndEnter("挨拶 CLI が欲しい"));
    expect(spy).toHaveBeenCalledTimes(1);
    // Empty hero → timeline with the optimistic bubble, input cleared at once.
    expect(screen.queryByRole("heading", { name: "何を作りましょう？" })).toBeNull();
    const timeline = screen.getByRole("list", { name: "会話" });
    expect(within(timeline).getByText("挨拶 CLI が欲しい").closest(".from-user")).not.toBeNull();
    expect(input()).toHaveValue("");

    const status = screen.getByTestId("thinking-status");
    expect(status).toHaveTextContent("俯瞰エージェントが考えています…");
    expect(screen.getByTestId("thinking-elapsed")).toHaveTextContent("0s 経過");
    expect(status).toHaveTextContent("リクエストを送信しました。応答を待っています");

    await act(async () => {
      vi.advanceTimersByTime(3000);
    });
    expect(screen.getByTestId("thinking-elapsed")).toHaveTextContent("3s 経過");
    await act(async () => {
      vi.advanceTimersByTime(15000);
    });
    expect(screen.getByTestId("thinking-elapsed")).toHaveTextContent("18s 経過");

    await emit({
      type: "runtime_log",
      entry: {
        id: 9001,
        timestamp: "2026-11-27T09:00:05Z",
        level: "info",
        source: "overseer/cli:claude",
        message: "CLI 起動: claude -p --model opus --effort high",
      },
    });
    await emit({
      type: "runtime_log",
      entry: {
        id: 9002,
        timestamp: "2026-11-27T09:00:20Z",
        level: "info",
        source: "overseer/cli:claude",
        message: "プロセス稼働中… (15s 経過)",
        elapsed_secs: 15,
      },
    });
    expect(status).toHaveTextContent("プロセス稼働中… (15s 経過)");

    // The drawer is closed until asked for.
    expect(screen.queryByRole("region", { name: "実行ログ" })).toBeNull();
    fireEvent.click(within(status).getByRole("button", { name: "裏の実行ログを見る" }));
    const drawer = screen.getByRole("region", { name: "実行ログ" });
    const lines = within(within(drawer).getByRole("list", { name: "実行ログの行" })).getAllByRole("listitem");
    expect(lines.map((l) => l.querySelector(".log-message")?.textContent)).toEqual([
      "CLI 起動: claude -p --model opus --effort high",
      "プロセス稼働中… (15s 経過)",
    ]);
    expect(lines[1]).toHaveTextContent("INFO");
    expect(lines[1]).toHaveTextContent("overseer/cli:claude");
    expect(lines[1]).toHaveTextContent("+15s");

    // The reply replaces the thinking card; the user's message stays once.
    await act(async () => {
      resolve({
        session_id: "s1",
        intent: "chat",
        user_message: { id: "u1", session_id: "s1", role: "user", kind: "chat", content: "挨拶 CLI が欲しい", created_at: "" },
        reply: { id: "r1", session_id: "s1", role: "assistant", kind: "chat", content: "了解です", created_at: "" },
        plan: null,
      });
    });
    expect(screen.queryByTestId("thinking-status")).toBeNull();
    expect(within(screen.getByRole("list", { name: "会話" })).getAllByText("挨拶 CLI が欲しい")).toHaveLength(1);
    expect(screen.getByText("了解です")).toBeInTheDocument();
  });

  it("opens the runtime log from the composer toggle, flags errors, copies and clears it", async () => {
    const { api, emit, user } = setup();
    const clear = vi.spyOn(api, "clearRuntimeLogs");
    const toggle = () => screen.getByRole("button", { name: /^実行ログ(（エラー \d+ 件）)?$/ });
    expect(toggle()).toHaveAttribute("aria-pressed", "false");
    expect(screen.queryByTestId("log-error-badge")).toBeNull();

    await send(user, "こんにちは");
    await screen.findByText(/俯瞰エージェントです/);
    await user.click(toggle());
    const drawer = screen.getByRole("region", { name: "実行ログ" });
    expect(toggle()).toHaveAttribute("aria-pressed", "true");
    expect(within(drawer).getByText(/^CLI 起動: claude -p --model claude-opus-5-5 --effort high/)).toBeInTheDocument();
    expect(within(drawer).getByRole("button", { name: "実行ログをコピー" })).toBeInTheDocument();

    await emit({
      type: "runtime_log",
      entry: {
        id: 9999,
        timestamp: "2026-11-27T09:01:00Z",
        level: "error",
        source: "overseer/cli:claude",
        message: "CLI タイムアウト: 600s で打ち切りました",
      },
    });
    expect(screen.getByTestId("log-error-badge")).toHaveTextContent("1");
    expect(toggle()).toHaveAccessibleName("実行ログ（エラー 1 件）");
    const errorLine = within(drawer).getByText("CLI タイムアウト: 600s で打ち切りました").closest("li")!;
    expect(errorLine).toHaveAttribute("data-level", "error");
    expect(errorLine).toHaveTextContent("ERROR");

    await user.click(within(drawer).getByRole("button", { name: "実行ログをクリア" }));
    expect(clear).toHaveBeenCalled();
    expect(within(drawer).getByText(/まだ記録はありません/)).toBeInTheDocument();
    expect(screen.queryByTestId("log-error-badge")).toBeNull();

    await user.click(within(drawer).getByRole("button", { name: "実行ログを閉じる" }));
    expect(screen.queryByRole("region", { name: "実行ログ" })).toBeNull();
  });

  it("takes the optimistic bubble back on failure and offers a resend", async () => {
    const { api, user } = setup();
    const spy = vi.spyOn(api, "sendMessage").mockRejectedValueOnce(new Error("brain offline"));
    await send(user, "TODO CLI が欲しい");
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("brain offline");
    expect(screen.queryByRole("list", { name: "会話" })).toBeNull();
    expect(input()).toHaveValue("TODO CLI が欲しい");
    await user.click(within(alert).getByRole("button", { name: "再送する" }));
    expect(spy).toHaveBeenCalledTimes(2);
    expect(spy).toHaveBeenLastCalledWith(expect.any(String), null, "TODO CLI が欲しい");
    expect(await screen.findByRole("region", { name: "プラン承認カード" })).toBeInTheDocument();
    expect(input()).toHaveValue("");
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("offers a resume button when a previously executing plan has no active worker and resumes it on click", async () => {
    const { api } = fakeApi();
    const user = userEvent.setup();
    const project = api.data.projects[0];
    api.data.plans.push({
      id: "plan-interrupted",
      project_id: project.id,
      session_id: null,
      goal: "中断したプラン",
      status: "executing",
      approach: "方針",
      steps: [
        { id: "st-1", position: 1, title: "完了済みステップ", status: "completed", assigned_agent: "claude", routing_reason: null },
        { id: "st-2", position: 2, title: "残りのステップ", status: "running", assigned_agent: "codex", routing_reason: null },
      ],
    });
    const spy = vi.spyOn(api, "runPlanAutonomous");
    render(<ChatView api={api} project={project} sessionId={null} />);
    const resumeBar = await screen.findByTestId("plan-resume-bar");
    expect(resumeBar).toHaveTextContent("完了済み 1/2 ステップ");
    await user.click(within(resumeBar).getByRole("button", { name: "途中のステップから再開" }));
    expect(spy).toHaveBeenCalledWith("plan-interrupted");
  });

  it("shows live ThinkingStatus while clarification answers are generating a plan and renders the resulting plan", async () => {
    const { api } = fakeApi();
    const user = userEvent.setup();
    const project = api.data.projects[0];
    api.data.sessions.push({
      id: "s-clarify",
      project_id: project.id,
      title: "プラグイン相談",
      started_at: "2026-11-30T00:00:00Z",
      ended_at: null,
    });
    api.data.messages.push({
      id: "m-q",
      project_id: project.id,
      session_id: "s-clarify",
      role: "assistant",
      kind: "clarification",
      content: "Q1. どうしますか？",
      created_at: "2026-11-30T00:00:01Z",
    });
    api.data.pendingQuestions = [
      {
        id: "q-live-1",
        kind: "pre_plan",
        project_id: project.id,
        session_id: "s-clarify",
        plan_id: null,
        part_key: null,
        original_request: "プラグインを作りたい",
        intro: "先に確認します",
        questions: [
          {
            id: "q1",
            question: "構成は？",
            why: null,
            options: [{ label: "案A", recommended: true, detail: "おすすめ" }],
          },
        ],
        created_at: "2026-11-30T00:00:01Z",
        created_unix: 1795965000,
        status: "open",
      },
    ];

    let finishAnswer!: () => void;
    const orig = api.answerClarification.bind(api);
    vi.spyOn(api, "answerClarification").mockImplementation(
      (qid, answers, skip) =>
        new Promise((resolve) => {
          finishAnswer = () => {
            void orig(qid, answers, skip).then(resolve);
          };
        }),
    );

    render(<ChatView api={api} project={project} sessionId="s-clarify" />);
    await screen.findByTestId("clarification-card");

    await user.click(screen.getByRole("button", { name: "この回答でプランを作成" }));
    // ThinkingStatus appears immediately while the backend generates the plan!
    const thinking = await screen.findByTestId("thinking-status");
    expect(thinking).toHaveTextContent("回答をもとにプランを作成しています…");

    await act(async () => {
      finishAnswer();
    });
    expect(await screen.findByRole("region", { name: "プラン承認カード" })).toBeInTheDocument();
    expect(screen.queryByTestId("thinking-status")).toBeNull();
  });

  it("supports pasting a screenshot from clipboard, sending without text, and opening the full-size image lightbox", async () => {
    const { api, user } = setup();
    const sendSpy = vi.spyOn(api, "sendMessage");
    const pngFile = new File([new Uint8Array([137, 80, 78, 71])], "image.png", { type: "image/png" });
    const textarea = input();

    // Simulate Cmd+V with a clipboard screenshot item.
    const pasteEvent = new Event("paste", { bubbles: true, cancelable: true }) as unknown as ClipboardEvent;
    Object.defineProperty(pasteEvent, "clipboardData", {
      value: {
        items: [{ kind: "file", type: "image/png", getAsFile: () => pngFile }],
        files: [pngFile],
        getData: () => "",
      },
    });
    await act(async () => {
      textarea.dispatchEvent(pasteEvent);
    });

    // Thumbnail chip appears in the Composer even with no text entered.
    const chip = await screen.findByTestId("composer-attachment-chip");
    expect(chip).toHaveTextContent(/screenshot-\d+-\d+\.png/);
    expect(screen.getByRole("button", { name: "送信" })).not.toBeDisabled();

    // Send screenshot-only message.
    await user.click(screen.getByRole("button", { name: "送信" }));
    await waitFor(() => expect(sendSpy).toHaveBeenCalledTimes(1));
    expect(sendSpy).toHaveBeenCalledWith(
      expect.any(String),
      null,
      "",
      [expect.objectContaining({ mime_type: "image/png", is_image: true })],
    );

    // User bubble renders clickable thumbnail (not raw `[添付ファイル]` markup).
    const imgBtn = await screen.findByTestId("message-attachment-image");
    expect(screen.queryByText("[添付ファイル]")).not.toBeInTheDocument();

    // Clicking the screenshot opens the lightbox modal; Escape closes it.
    await user.click(imgBtn);
    const lightbox = await screen.findByTestId("image-lightbox");
    expect(lightbox).toBeInTheDocument();
    await user.keyboard("{Escape}");
    expect(screen.queryByTestId("image-lightbox")).toBeNull();
  });

  it("supports file picker upload, removing an attachment, and macOS native clipboard fallback", async () => {
    const { api, user } = setup();
    const logFile = new File(["ERROR: timeout\n"], "app.log", { type: "text/plain" });
    const fileInput = screen.getByTestId("composer-file-input") as HTMLInputElement;

    await user.upload(fileInput, logFile);
    const chip = await screen.findByTestId("composer-attachment-chip");
    expect(chip).toHaveTextContent("app.log");

    // Removing the chip clears the pending attachment.
    await user.click(screen.getByRole("button", { name: "app.log の添付を取り消す" }));
    expect(screen.queryByTestId("composer-attachment-chip")).toBeNull();

    // Empty clipboard paste triggers native macOS pasteboard fallback.
    const pasteSpy = vi.spyOn(api, "pasteClipboardAttachments").mockResolvedValueOnce([
      {
        id: "att-native-1",
        name: "finder-screenshot.png",
        path: "/tmp/kantoku/attachments/p-kantoku/finder-screenshot.png",
        mime_type: "image/png",
        size_bytes: 2048,
        is_image: true,
      },
    ]);
    vi.spyOn(api, "readAttachmentDataUrl").mockResolvedValue("data:image/png;base64,AAAA");
    const textarea = input();
    const emptyPaste = new Event("paste", { bubbles: true, cancelable: true }) as unknown as ClipboardEvent;
    Object.defineProperty(emptyPaste, "clipboardData", {
      value: { items: [], files: [], getData: () => "" },
    });
    await act(async () => {
      textarea.dispatchEvent(emptyPaste);
    });
    await waitFor(() => expect(pasteSpy).toHaveBeenCalledTimes(1));
    expect(await screen.findByTestId("composer-attachment-chip")).toHaveTextContent("finder-screenshot.png");

    // Send with accompanying text and verify file + text render cleanly.
    await user.type(textarea, "このエラー画面を直して");
    await user.click(screen.getByRole("button", { name: "送信" }));
    expect(await screen.findByTestId("message-attachment-image")).toBeInTheDocument();
  });

  it("streams incremental overseer text deltas and phase updates live before final reply arrives", async () => {
    const { api, emit, user } = setup();
    let resolveSend!: (v: Awaited<ReturnType<typeof api.sendMessage>>) => void;
    vi.spyOn(api, "sendMessage").mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveSend = resolve;
        }),
    );

    await user.type(input(), "原因を教えて");
    await user.click(screen.getByRole("button", { name: "送信" }));
    await screen.findByTestId("thinking-status");

    await act(async () => {
      emit({ type: "chat_stream_delta", session_id: "s-live", delta: "原因の目星が", reset: false });
      emit({ type: "chat_stream_delta", session_id: "s-live", delta: "つきました。", reset: false });
    });

    const streamBox = await screen.findByTestId("streaming-reply");
    expect(streamBox).toHaveTextContent("原因の目星がつきました。");

    await act(async () => {
      emit({
        type: "chat_stream_delta",
        session_id: "s-live",
        delta: "",
        reset: false,
        phase: "診断完了 — 修正プランを作成しています…",
      });
    });
    expect(screen.getByTestId("thinking-status")).toHaveTextContent("診断完了 — 修正プランを作成しています…");

    // Once the final message resolves, the streaming bubble clears cleanly.
    await act(async () => {
      resolveSend({
        session_id: "s-live",
        intent: "chat",
        user_message: {
          id: "u-live",
          session_id: "s-live",
          role: "user",
          kind: "chat",
          content: "原因を教えて",
          created_at: new Date().toISOString(),
        },
        reply: {
          id: "a-live",
          session_id: "s-live",
          role: "assistant",
          kind: "chat",
          content: "原因の目星がつきました。",
          created_at: new Date().toISOString(),
        },
        plan: null,
        qa: null,
        extracted_decisions: [],
        extracted_terms: [],
        notices: [],
      });
    });
    await waitFor(() => expect(screen.queryByTestId("streaming-reply")).toBeNull());
    expect(screen.getByText("原因の目星がつきました。")).toBeInTheDocument();
  });
});
