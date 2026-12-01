import { describe, expect, it, vi } from "vitest";
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ActiveAgent, RuntimeLogEntry } from "../api";
import ActiveAgentsPopover from "./ActiveAgentsPopover";
import RuntimeLogDrawer, { roleForLogEntry } from "./RuntimeLogDrawer";

const sampleAgents: ActiveAgent[] = [
  {
    id: "inst-worker-claude",
    role: "worker",
    agent: "claude",
    log_source: "worker:claude",
    project_id: "p1",
    project_name: "veilvoice",
    task: "Step 3/6「音声変換」",
    runner_mode: "daemon",
    started_at: new Date(Date.now() - 25_000).toISOString(),
  },
  {
    id: "inst-sub-claude",
    role: "subagent",
    agent: "claude",
    log_source: "subagent:claude",
    project_id: "p1",
    project_name: "veilvoice",
    task: "裏調査: stream --dry-run のエラー原因",
    runner_mode: "in_app",
    started_at: new Date(Date.now() - 8_000).toISOString(),
  },
];

describe("ActiveAgentsPopover", () => {
  it("shows idle count 0 and empty explanation when nothing is running", async () => {
    const user = userEvent.setup();
    render(<ActiveAgentsPopover agents={[]} onInspectLogs={vi.fn()} />);

    const trigger = screen.getByTestId("active-agents-trigger");
    expect(trigger).toHaveTextContent("稼働中 0");
    await user.click(trigger);
    const pop = screen.getByTestId("active-agents-popover");
    expect(pop).toHaveTextContent("動いているエージェント・サブプロセスはありません");
  });

  it("shows live count, hover tooltip summary, task details and passes the exact ActiveAgent instance", async () => {
    const user = userEvent.setup();
    const onInspect = vi.fn();
    render(<ActiveAgentsPopover agents={sampleAgents} onInspectLogs={onInspect} />);

    const trigger = screen.getByTestId("active-agents-trigger");
    expect(trigger).toHaveTextContent("稼働中 2台");
    expect(trigger).toHaveAttribute("title", expect.stringContaining("Step 3/6「音声変換」"));
    expect(trigger).toHaveAttribute("title", expect.stringContaining("裏調査: stream --dry-run のエラー原因"));

    await user.click(trigger);
    const pop = screen.getByTestId("active-agents-popover");
    expect(within(pop).getByText("Step 3/6「音声変換」")).toBeInTheDocument();
    expect(within(pop).getByText("裏調査: stream --dry-run のエラー原因")).toBeInTheDocument();
    expect(within(pop).getByText("デーモン")).toBeInTheDocument();

    const logButtons = within(pop).getAllByRole("button", { name: "このエージェントのログを見る" });
    await user.click(logButtons[1]);
    expect(onInspect).toHaveBeenCalledWith(sampleAgents[1]);
    expect(screen.queryByTestId("active-agents-popover")).toBeNull();
  });

  it("shows live last-activity timestamp/message and highlights quiet agents", async () => {
    const user = userEvent.setup();
    const agents: ActiveAgent[] = [
      {
        ...sampleAgents[0],
        last_activity_at: new Date(Date.now() - 5_000).toISOString(),
        last_activity: "🔧 Bash: cargo test -p eddy-cli",
      },
      {
        ...sampleAgents[1],
        last_activity_at: new Date(Date.now() - 240_000).toISOString(),
        last_activity: "実機プローブ待機中",
      },
    ];
    render(<ActiveAgentsPopover agents={agents} onInspectLogs={vi.fn()} />);
    await user.click(screen.getByTestId("active-agents-trigger"));
    const rows = screen.getAllByTestId("active-agent-activity");
    expect(rows[0]).toHaveTextContent(/最終活動 \d+s前/);
    expect(rows[0]).toHaveTextContent("🔧 Bash: cargo test -p eddy-cli");
    expect(rows[0]).not.toHaveClass("is-quiet");
    expect(rows[1]).toHaveTextContent(/無出力/);
    expect(rows[1]).toHaveClass("is-quiet");
  });
});

describe("RuntimeLogDrawer non-overlapping role tabs & per-instance filtering", () => {
  const logs: RuntimeLogEntry[] = [
    {
      id: 1,
      timestamp: "2026-11-27T21:00:00+09:00",
      level: "info",
      source: "overseer/cli:claude",
      message: "思考開始",
      agent_id: "inst-overseer",
      agent_role: "overseer",
      agent_label: "[俯瞰 / claude] 会話を処理中",
    },
    {
      id: 2,
      timestamp: "2026-11-27T21:00:02+09:00",
      level: "info",
      source: "worker:claude",
      message: "Step 3 実行中",
      agent_id: "inst-worker-claude",
      agent_role: "worker",
      agent_label: "[作業 / claude] Step 3/6「音声変換」",
    },
    {
      id: 3,
      timestamp: "2026-11-27T21:00:05+09:00",
      level: "error",
      source: "subagent:claude",
      message: "裏調査タイムアウト",
      agent_id: "inst-sub-claude",
      agent_role: "subagent",
      agent_label: "[裏調査 / claude] 裏調査: stream --dry-run のエラー原因",
    },
    {
      id: 4,
      timestamp: "2026-11-27T21:00:06+09:00",
      level: "info",
      source: "verify",
      message: "pytest exit 0",
      agent_id: "inst-verify",
      agent_role: "verify",
      agent_label: "[検証] 成果物の自動検証（1 件）",
    },
  ];

  it("assigns every log entry to exactly one role (no double counting) and separates multiple claude instances", async () => {
    expect(roleForLogEntry({ source: "overseer/cli:claude" })).toBe("overseer");
    expect(roleForLogEntry({ source: "worker:claude" })).toBe("worker");
    expect(roleForLogEntry({ source: "subagent:claude" })).toBe("subagent");
    expect(roleForLogEntry({ source: "verify" })).toBe("verify");

    const user = userEvent.setup();
    render(
      <RuntimeLogDrawer
        open
        logs={logs}
        activeAgents={sampleAgents}
        onClose={vi.fn()}
        onClear={vi.fn()}
      />,
    );

    const region = screen.getByRole("region", { name: "実行ログ" });
    // Role tabs are mutually exclusive: 1 + 1 + 1 + 1 === 4 (no overlap!).
    expect(within(region).getByRole("tab", { name: /すべて/ })).toHaveTextContent("4");
    expect(within(region).getByRole("tab", { name: /俯瞰/ })).toHaveTextContent("1");
    expect(within(region).getByRole("tab", { name: /作業/ })).toHaveTextContent("1");
    expect(within(region).getByRole("tab", { name: /裏調査/ })).toHaveTextContent("1");
    expect(within(region).getByRole("tab", { name: /検証/ })).toHaveTextContent("1");

    // Pick ONE specific `claude` instance (the subagent) out of three distinct `claude` instances.
    const select = within(region).getByLabelText("個別エージェントを選択");
    await user.selectOptions(select, "inst-sub-claude");
    expect(within(region).getAllByRole("listitem")).toHaveLength(1);
    expect(within(region).getByText("裏調査タイムアウト")).toBeInTheDocument();
    expect(within(region).queryByText("Step 3 実行中")).toBeNull();
    expect(within(region).queryByText("思考開始")).toBeNull();

    // Clear instance pin returns to full list.
    await user.click(within(region).getByRole("button", { name: /絞り込み解除/ }));
    expect(within(region).getAllByRole("listitem")).toHaveLength(4);
  });
});
