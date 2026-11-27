import { describe, expect, it, vi } from "vitest";
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ActiveAgent, RuntimeLogEntry } from "../api";
import ActiveAgentsPopover from "./ActiveAgentsPopover";
import RuntimeLogDrawer, { logFilterForSource } from "./RuntimeLogDrawer";

const sampleAgents: ActiveAgent[] = [
  {
    id: "a1",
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
    id: "a2",
    role: "subagent",
    agent: "agy",
    log_source: "subagent:agy",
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

  it("shows live count, hover tooltip summary, task details and jumps to that agent's log", async () => {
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
    expect(onInspect).toHaveBeenCalledWith("subagent:agy");
    expect(screen.queryByTestId("active-agents-popover")).toBeNull();
  });
});

describe("RuntimeLogDrawer per-agent filtering", () => {
  const logs: RuntimeLogEntry[] = [
    { id: 1, timestamp: "2026-11-27T21:00:00+09:00", level: "info", source: "overseer/cli:claude", message: "思考開始" },
    { id: 2, timestamp: "2026-11-27T21:00:02+09:00", level: "info", source: "worker:claude", message: "Step 1 起動" },
    { id: 3, timestamp: "2026-11-27T21:00:05+09:00", level: "error", source: "subagent:agy", message: "裏調査タイムアウト" },
    { id: 4, timestamp: "2026-11-27T21:00:06+09:00", level: "info", source: "verify", message: "pytest exit 0" },
  ];

  it("maps agent log sources and filters runtime log lines per agent tab", async () => {
    expect(logFilterForSource("worker:claude")).toBe("claude");
    expect(logFilterForSource("subagent:agy")).toBe("subagent");
    expect(logFilterForSource("overseer/cli:claude")).toBe("overseer");
    expect(logFilterForSource("verify")).toBe("verify");

    const user = userEvent.setup();
    render(<RuntimeLogDrawer open logs={logs} onClose={vi.fn()} onClear={vi.fn()} />);

    const region = screen.getByRole("region", { name: "実行ログ" });
    expect(within(region).getAllByRole("listitem")).toHaveLength(4);

    await user.click(within(region).getByRole("tab", { name: /裏調査/ }));
    expect(within(region).getAllByRole("listitem")).toHaveLength(1);
    expect(within(region).getByText("裏調査タイムアウト")).toBeInTheDocument();

    await user.click(within(region).getByRole("tab", { name: /検証/ }));
    expect(within(region).getAllByRole("listitem")).toHaveLength(1);
    expect(within(region).getByText("pytest exit 0")).toBeInTheDocument();

    await user.click(within(region).getByRole("tab", { name: /すべて/ }));
    expect(within(region).getAllByRole("listitem")).toHaveLength(4);
  });
});
