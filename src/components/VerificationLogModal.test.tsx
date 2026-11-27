import { describe, expect, it, vi } from "vitest";
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { FinalReport, Plan } from "../api";
import ReportCard from "./ReportCard";
import RunStatusBar from "./RunStatusBar";

const plan: Plan = {
  id: "p1",
  project_id: "proj1",
  session_id: "s1",
  goal: "VeilVoice",
  summary: "summary",
  approach: null,
  status: "verifying",
  details_json: null,
  created_at: "",
  updated_at: "",
  steps: [
    {
      id: "st1",
      plan_id: "p1",
      position: 1,
      title: "実装",
      kind: "implement",
      instructions: null,
      expected_paths: [],
      assigned_agent: "claude",
      routing_reason: null,
      status: "completed",
      attempts: 1,
      result_summary: null,
      updated_at: "",
    },
  ],
};

describe("Live verification progress in RunStatusBar", () => {
  it("shows running verification command, completed chips and opens the live verification modal", async () => {
    const user = userEvent.setup();
    render(
      <RunStatusBar
        plan={plan}
        activity={null}
        verification={{
          planId: "p1",
          total: 3,
          current: {
            index: 2,
            total: 3,
            command: "uv run pytest -q tests/test_stream.py",
            purpose: "ビルド・テスト検証",
          },
          results: [
            {
              command: "uv run pytest -q tests/test_cli.py",
              purpose: "ビルド・テスト検証",
              exit_code: 0,
              success: true,
              stdout_tail: "12 passed in 1.42s",
              stderr_tail: "",
              duration_ms: 1420,
            },
          ],
        }}
        correction={null}
        daihonHeadline={null}
      />,
    );

    const status = screen.getByTestId("run-status");
    expect(status).toHaveTextContent("成果物を検証しています（1/3）");
    expect(status).toHaveTextContent("uv run pytest -q tests/test_stream.py");
    expect(status).toHaveTextContent("uv run pytest -q tests/test_cli.py");
    expect(status).toHaveTextContent("1.4s");

    await user.click(within(status).getByRole("button", { name: /検証ログを見る/ }));
    const dialog = screen.getByRole("dialog", { name: "検証ログ" });
    expect(within(dialog).getByTestId("verify-running-card")).toHaveTextContent(
      "uv run pytest -q tests/test_stream.py",
    );
    expect(within(dialog).getByText("12 passed in 1.42s")).toBeInTheDocument();

    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog", { name: "検証ログ" })).toBeNull();
  });
});

describe("ReportCard verification log inspection", () => {
  const report: FinalReport = {
    plan_id: "p1",
    status: "needs_attention",
    goal: "VeilVoice",
    overview: "テストは通過しましたが、一部ドライランが失敗しました。",
    deliverable: "veilvoice",
    workdir: "/tmp/veilvoice",
    verified_commands: [
      {
        command: "uv run pytest -q",
        purpose: "ビルド・テスト検証",
        exit_code: 0,
        success: true,
        stdout_tail: "24 passed in 8.90s",
        stderr_tail: "",
        duration_ms: 8900,
      },
    ],
    failed_commands: [
      {
        command: "uv run veilvoice stream --dry-run",
        purpose: "ビルド・テスト検証",
        exit_code: 1,
        success: false,
        stdout_tail: "",
        stderr_tail: "ProfileError: dummy_profile not found",
        duration_ms: 450,
      },
    ],
    skipped_commands: [
      "`uv run veilvoice record --minutes 15` — 手動確認用: 長時間の実行を伴う使い方コマンドのため自動実行せず手動手順に残します",
    ],
    usage_commands: ["uv run veilvoice record --minutes 15"],
    usage_steps: ["マイクで録音する"],
    steps: [{ position: 1, title: "実装", worker: "claude", summary: "完了", attempts: 1, changed_files: [] }],
    course_corrections: [],
    daihon_watch: "`daihon watch` exit Some(0) — veilvoice-stream-video-e2e: pending → passed",
    markdown: "## ⚠️ 完了報告",
  };

  it("expands inline command output, shows error preview, Daihon watch, skipped commands and opens modal", async () => {
    const user = userEvent.setup();
    render(<ReportCard report={report} />);

    const card = screen.getByRole("region", { name: "完了レポート" });
    // Failure stderr preview is visible right away without clicking.
    expect(within(card).getByText("ProfileError: dummy_profile not found")).toBeInTheDocument();
    // Daihon watch result is displayed.
    expect(within(card).getByTestId("report-daihon-watch")).toHaveTextContent("veilvoice-stream-video-e2e");
    // Skipped manual command is documented.
    expect(within(card).getByText("自動実行しなかったコマンド（1）")).toBeInTheDocument();

    // Expand inline stdout of the verified command.
    expect(within(card).queryByText("24 passed in 8.90s")).toBeNull();
    await user.click(within(card).getByRole("button", { name: "出力" }));
    expect(within(card).getByText("24 passed in 8.90s")).toBeInTheDocument();

    // Open full verification log modal and filter by failures.
    await user.click(within(card).getByRole("button", { name: "検証ログを見る" }));
    const dialog = screen.getByRole("dialog", { name: "検証ログ" });
    expect(within(dialog).getByText("24 passed in 8.90s")).toBeInTheDocument();
    expect(within(dialog).getByText("ProfileError: dummy_profile not found")).toBeInTheDocument();

    await user.click(within(dialog).getByRole("tab", { name: /失敗/ }));
    expect(within(dialog).queryByText("24 passed in 8.90s")).toBeNull();
    expect(within(dialog).getByText("ProfileError: dummy_profile not found")).toBeInTheDocument();
  });

  it("offers a one-click auto-continue button on needs_attention reports", async () => {
    const user = userEvent.setup();
    const onContinue = vi.fn();
    render(<ReportCard report={report} onContinue={onContinue} />);

    const btn = screen.getByRole("button", { name: "不足分を自動で仕上げる" });
    await user.click(btn);
    expect(onContinue).toHaveBeenCalledTimes(1);
  });
});
