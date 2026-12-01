import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import DaihonView from "./DaihonView";
import { fakeApi } from "../test/fakes";
import type { CheckEvidence, DaihonSnapshot } from "../api";

function setup(projectIndex = 0) {
  const { api, emit } = fakeApi();
  const user = userEvent.setup();
  const project = api.data.projects[projectIndex];
  render(<DaihonView api={api} project={project} />);
  return { api, emit, user, project };
}

describe("Daihon & workers view", () => {
  it("shows the scenario / togaki tree with step check marks", async () => {
    setup();
    const tree = await screen.findByRole("region", { name: "シナリオとト書き" });
    const nodes = await within(tree).findAllByTestId("scenario-node");
    expect(nodes.map((n) => n.getAttribute("data-scenario-id"))).toEqual([
      "kantoku-overseer-e2e-dev",
      "kantoku-overseer-e2e-dev-context-graph",
    ]);
    const parent = nodes[0];
    expect(within(parent).getAllByText("DRIFT").length).toBeGreaterThan(0);
    // togaki nested under the parent with a "waiting for parent" badge
    const togaki = nodes[1];
    expect(parent.contains(togaki)).toBe(true);
    expect(within(togaki).getByText("親待")).toBeInTheDocument();
    expect(within(togaki).getByText("ト書き")).toBeInTheDocument();
    // [x] / [!] / [ ] marks per check
    const marks = [...parent.querySelectorAll(":scope > .tree-body .check-mark")].map((m) => m.textContent);
    expect(marks).toEqual(["[x]", "[!]", "[ ]", "[ ]"]);
    expect(within(parent).getByText("停止中")).toBeInTheDocument();
    expect(within(parent).getByText(/理由: 選定ログがない/)).toBeInTheDocument();
  });

  it("shows the drift warning banner and the next task", async () => {
    setup();
    const banner = await screen.findByTestId("drift-banner");
    expect(banner).toHaveTextContent("[DRIFT] [P0]");
    expect(banner).toHaveTextContent("3 回連続停止");
    expect(screen.getByTestId("next-task")).toHaveTextContent("Step 2: 作業エージェントへの自動タスク振り分けと実行 — s2-c1");
  });

  it("runs Kantoku's own watch on demand and shows the outcome", async () => {
    const { api, user, project } = setup();
    const spy = vi.spyOn(api, "runDaihonWatch");
    await screen.findAllByTestId("scenario-node");
    await user.click(screen.getByRole("button", { name: "今すぐ見張りを走らせる" }));
    expect(spy).toHaveBeenCalledWith(project.root_path, null);
    expect(await screen.findByText(/見張りの結果: 合格/)).toBeInTheDocument();
  });

  it("lists recent worker runs with agent, exit code, changed files and duration", async () => {
    setup();
    const runs = await screen.findAllByTestId("worker-run");
    expect(runs).toHaveLength(1);
    const run = runs[0];
    expect(within(run).getByText("claude")).toBeInTheDocument();
    expect(within(run).getByText("exit 0")).toBeInTheDocument();
    expect(within(run).getByText(/2 ファイル/)).toBeInTheDocument();
    expect(within(run).getByText(/1分24秒/)).toBeInTheDocument();
    expect(within(run).getByText("src/ChatView.tsx")).toBeInTheDocument();
  });

  it("disables watch when the project has no repository path", async () => {
    const { api } = fakeApi();
    const project = await api.createProject("no-root", null);
    render(<DaihonView api={api} project={project} />);
    expect(await screen.findByText(/リポジトリのパスが設定されていません/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "今すぐ見張りを走らせる" })).toBeDisabled();
  });

  it("shows plan history", async () => {
    const { api } = fakeApi();
    const project = api.data.projects[0];
    await api.sendMessage(project.id, null, "挨拶 CLI が欲しい");
    render(<DaihonView api={api} project={project} />);
    await waitFor(() => expect(screen.getByText("プラン履歴")).toBeInTheDocument());
    expect(screen.getByText("挨拶 CLI が欲しい")).toBeInTheDocument();
  });
  it("reloads right away when a plan is auto-registered (daihon_synced)", async () => {
    const { api, emit, project } = setup();
    const tree = await screen.findByRole("region", { name: "シナリオとト書き" });
    await within(tree).findAllByTestId("scenario-node");
    const parent = api.data.scenarios[project.id][0];
    api.data.scenarios[project.id].push({
      ...parent,
      id: "kantoku-csv-export-1a2b3c",
      title: "CSV エクスポート",
      kind: "togaki",
      parent: parent.id,
      priority: "P1",
      status: "pending",
      drift: null,
      path: "scenarios/05-kantoku-csv-export-1a2b3c.md",
    });
    await emit({
      type: "daihon_synced",
      plan_id: "plan-x",
      scenario_id: "kantoku-csv-export-1a2b3c",
      scenario_path: "scenarios/05-kantoku-csv-export-1a2b3c.md",
      is_togaki: true,
      initialized: false,
      created: true,
    });
    await waitFor(() =>
      expect(
        within(tree)
          .getAllByTestId("scenario-node")
          .map((n) => n.getAttribute("data-scenario-id")),
      ).toContain("kantoku-csv-export-1a2b3c"),
    );
  });

  it("deduplicates double 'Step N:' prefix in next_task and shows stale auto-watch banner", async () => {
    const { api } = fakeApi();
    const project = api.data.projects[0];
    const origGetSnap = api.getDaihonSnapshot.bind(api);
    api.getDaihonSnapshot = async (root: string) => {
      const snap = await origGetSnap(root);
      return {
        ...snap,
        stale_scenarios: ["kantoku-overseer-e2e-dev"],
        next_task: {
          scenario_id: "kantoku-overseer-e2e-dev",
          scenario_title: "メインシナリオ",
          priority: "P0",
          stopped_step: 1,
          stopped_step_title: "Step 1: 基盤セットアップ",
          failed_check_id: "s1-c1",
          failed_check_text: "ビルドが通る",
          failed_reason: null,
          drift_detected: false,
        },
      };
    };
    render(
      <DaihonView
        api={api}
        project={project}
        activeAgents={[
          {
            id: "a-daihon",
            role: "daihon",
            agent: "daihon",
            log_source: "daihon",
            project_id: project.id,
            project_name: project.name,
            task: "Daihon 見張り",
            started_at: new Date().toISOString(),
            runner_mode: "in_app",
          },
        ]}
      />,
    );
    const next = await screen.findByTestId("next-task");
    expect(next).toHaveTextContent("Step 1: 基盤セットアップ — s1-c1 ビルドが通る");
    expect(next.textContent).not.toContain("Step 1: Step 1:");
    const staleBanner = await screen.findByTestId("daihon-stale-banner");
    expect(staleBanner).toHaveTextContent("裏で見張りを自動で走らせています");
  });

  it("lets the user mark a manual check as OK inline from the scenario tree", async () => {
    const { api } = fakeApi();
    const project = api.data.projects[0];
    api.data.scenarios[project.id][0].steps[1].checks.push({
      id: "s2-c3",
      mode: "manual",
      state: "pending",
      description: "実機でキーボード入力が正しく反映される",
      reason: null,
    });
    const spy = vi.spyOn(api, "markDaihonCheck");
    const user = userEvent.setup();

    render(<DaihonView api={api} project={project} />);
    const okBtn = await screen.findByTestId("daihon-manual-pass-s2-c3");
    await user.click(okBtn);
    expect(spy).toHaveBeenCalledWith(project.id, "kantoku-overseer-e2e-dev", "s2-c3", true, null);
    await waitFor(() => expect(screen.queryByTestId("daihon-manual-pass-s2-c3")).not.toBeInTheDocument());
  });

  it("shows a v2 script: line, priority, personas, progress, evidence, dependencies and declined", async () => {
    const { api } = fakeApi();
    const project = api.data.projects[0];
    const ev = (by: string, extra: Partial<CheckEvidence> = {}): CheckEvidence => ({
      state: "passed",
      by,
      actor: null,
      at: "2026-12-02T01:10:00+09:00",
      ...extra,
    });
    const v2: DaihonSnapshot = {
      project_root: project.root_path ?? "/r",
      source: "files",
      script_version: "v2",
      personas: [
        { id: "solo-dev", name: "一人で作る開発者" },
        { id: "two-machine-dev", name: "2 台を行き来する開発者" },
      ],
      declined: [
        { id: "cloud-sync", summary: "セッションをクラウドに同期する", priority: "P2", personas: ["two-machine-dev"], reason: "外部サービスへの送信が要る" },
      ],
      scenarios: [
        {
          id: "session-start",
          title: "作業セッションを作り、一覧で確かめる",
          kind: "scenario",
          parent: null,
          blocked_by_parent: null,
          priority: "P0",
          status: "in_progress",
          summary: null,
          tags: [],
          path: null,
          passed_steps: 1,
          total_steps: 2,
          stopped_step: null,
          failed_check: null,
          drift: null,
          last_checked_at: null,
          last_checked_by: null,
          personas: ["solo-dev"],
          blocked_by: [],
          passed_checks: 3,
          total_checks: 4,
          steps: [
            {
              number: 1,
              title: "セッションを作って一覧に出す",
              status: "in_progress",
              failed_check: null,
              checks: [
                {
                  id: "s1-c1",
                  mode: "auto",
                  state: "passed",
                  description: "init demo が通る",
                  reason: null,
                  evidence: ev("script", { script: "daihon/state/scripts/session-start/s1-c1.sh", exit_code: 0 }),
                },
                { id: "s1-c3", mode: "auto", state: "pending", description: "新しい順に並ぶ", reason: null },
              ],
            },
            {
              number: 2,
              title: "同じ名前では作らない",
              status: "passed",
              failed_check: null,
              checks: [
                {
                  id: "s2-c1",
                  mode: "auto",
                  state: "passed",
                  description: "already exists と出る",
                  reason: null,
                  evidence: ev("judge", { actor: "local-judge", probability: "0.93" }),
                },
                { id: "s2-c2", mode: "manual", state: "pending", description: "実機で通知が読める", reason: null },
              ],
            },
          ],
        },
        {
          id: "session-handoff",
          title: "別のマシン向けにセッションを引き継ぐ",
          kind: "scenario",
          parent: null,
          blocked_by_parent: "session-start",
          priority: "P0",
          status: "pending",
          summary: null,
          tags: [],
          path: null,
          passed_steps: 0,
          total_steps: 1,
          stopped_step: null,
          failed_check: null,
          drift: null,
          last_checked_at: null,
          last_checked_by: null,
          personas: ["two-machine-dev"],
          blocked_by: ["session-start"],
          passed_checks: 0,
          total_checks: 1,
          steps: [],
        },
      ],
      next_task: null,
      latest_runs: [],
      drift_warnings: [],
      stale_scenarios: [],
      cli_error: null,
      captured_at: "2026-12-02T03:00:00+09:00",
    };
    vi.spyOn(api, "getDaihonSnapshot").mockResolvedValue(v2);
    const mark = vi.spyOn(api, "markDaihonCheck").mockResolvedValue(v2);
    const user = userEvent.setup();
    render(<DaihonView api={api} project={project} />);

    const nodes = await screen.findAllByTestId("scenario-node");
    const start = nodes.find((n) => n.getAttribute("data-scenario-id") === "session-start")!;
    expect(within(start).getByText("作業セッションを作り、一覧で確かめる")).toBeInTheDocument();
    expect(within(start).getByText("P0")).toBeInTheDocument();
    expect(within(start).getByText("@solo-dev")).toHaveAttribute("title", "一人で作る開発者");
    expect(within(start).getAllByTestId("scenario-progress")[0]).toHaveTextContent("チェック 3/4");
    expect(within(start).getByTestId("evidence-s1-c1")).toHaveTextContent(
      "根拠: スクリプトの再実行 · " ,
    );
    expect(within(start).getByTestId("evidence-s1-c1")).toHaveTextContent("daihon/state/scripts/session-start/s1-c1.sh · exit 0");
    expect(within(start).getByTestId("evidence-s2-c1")).toHaveTextContent("判定モデル（local-judge）");
    expect(within(start).getByTestId("evidence-s2-c1")).toHaveTextContent("確率 0.93");
    expect(within(start).queryByTestId("evidence-s1-c3")).toBeNull();
    // Manual buttons only on the manual check.
    expect(within(start).queryByTestId("daihon-manual-pass-s1-c3")).toBeNull();
    expect(within(start).queryByTestId("daihon-manual-pass-s1-c1")).toBeNull();
    await user.click(within(start).getByTestId("daihon-manual-pass-s2-c2"));
    expect(mark).toHaveBeenCalledWith(project.id, "session-start", "s2-c2", true, null);

    const handoff = nodes.find((n) => n.getAttribute("data-scenario-id") === "session-handoff")!;
    expect(within(handoff).getByText("依存待ち")).toBeInTheDocument();
    expect(within(handoff).getByTestId("blocked-by")).toHaveTextContent("依存待ち: session-start");

    const declined = screen.getByTestId("declined-list");
    expect(declined).toHaveTextContent("cloud-sync");
    expect(declined).toHaveTextContent("理由: 外部サービスへの送信が要る");
    expect(screen.getByText(/台本 v2/)).toBeInTheDocument();
  });
});
