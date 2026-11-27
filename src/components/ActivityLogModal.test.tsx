import { describe, expect, it, vi } from "vitest";
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { Message, Plan } from "../api";
import ActivityLogModal, { formatActivityBody, parseActivityMessage } from "./ActivityLogModal";
import RunStatusBar from "./RunStatusBar";

function msg(id: string, kind: Message["kind"], content: string, created_at = "2026-11-27T20:10:00+09:00"): Message {
  return { id, session_id: "s1", role: "assistant", kind, content, created_at };
}

describe("ActivityLogModal & formatting", () => {
  it("parses completed step logs and breaks dense prose + 【見出し】 into readable Markdown", () => {
    const raw =
      "✔️ Step 1/6「骨組みとプロファイルの形の設計」完了（claude）: " +
      "Step 1 では、uv で管理する Python パッケージ `veilvoice` の骨組みを作った。" +
      "対象は macOS（Apple Silicon）だけ。Python は >=3.11,<3.15 にした。" +
      "手元は 3.15 だが、PyTorch がまだ対応していないおそれがあり、uv sync のときに 3.14 を取ってくる見込み。" +
      "PyTorch は必須の依存にした。 " +
      "【CLI（cli.py）】サブコマンドは record、persona build、convert、stream、eval、doctor の6つ。" +
      "いま動くのは doctor だけ。";

    const parsed = parseActivityMessage(msg("m1", "progress", raw));
    expect(parsed.category).toBe("completed");
    expect(parsed.title).toBe("Step 1/6「骨組みとプロファイルの形の設計」");
    expect(parsed.agent).toBe("claude");
    expect(parsed.body).toContain("#### CLI（cli.py）");
    expect(parsed.body).toContain("\n\n手元は 3.15 だが");
  });

  it("formats warning diagnostics and course-correction side-track tails onto separate blocks", () => {
    const warn = parseActivityMessage(
      msg(
        "m2",
        "progress",
        "⚠️ Daihon 台本への自動登録に失敗しました（プランの承認はそのまま有効です）: `daihon validate x.md` exited with Some(1): エラー: 作業ディレクトリが存在しません",
      ),
    );
    expect(warn.category).toBe("warning");
    expect(warn.title).toBe("Daihon 台本への自動登録に失敗しました（プランの承認はそのまま有効です）");
    expect(warn.body).toContain("exited with Some(1):\n\nエラー:");

    const corr = parseActivityMessage(
      msg(
        "m3",
        "course_correction",
        "🧭 軌道修正: Step 3 で脇道の変更を検知したため、本筋に戻す指示を出してcodex で再実行します。（脇道の変更: foo.txt）",
      ),
    );
    expect(corr.category).toBe("correction");
    expect(corr.title).toBe("Step 3 の軌道修正");
    expect(corr.body).toContain("\n\n- （脇道の変更: foo.txt）");
  });

  it("keeps short prose intact without unnecessary splitting", () => {
    expect(formatActivityBody("短い要約です。テストも通りました。")).toBe("短い要約です。テストも通りました。");
  });

  it("filters entries and closes on Escape or backdrop click", async () => {
    const user = userEvent.setup();
    const onClose = vi.fn();
    const messages = [
      msg("1", "progress", "✔️ Step 1/2「設計」完了（claude）: 設計を終えました。【構成】モジュールを3つに分けました。"),
      msg("2", "course_correction", "🧭 軌道修正: Step 2 で検証失敗を検知したため、codex で再実行します。"),
      msg("3", "progress", "⚠️ 警告テスト: 詳細メッセージ"),
    ];

    render(<ActivityLogModal open messages={messages} onClose={onClose} />);
    const dialog = screen.getByRole("dialog", { name: "作業ログ" });

    // Formatted heading is rendered as an actual heading inside the modal.
    expect(within(dialog).getByRole("heading", { name: "構成" })).toBeInTheDocument();
    expect(within(dialog).getAllByRole("listitem")).toHaveLength(3);

    // Filter to course corrections only.
    await user.click(within(dialog).getByRole("tab", { name: /軌道修正/ }));
    expect(within(dialog).getAllByRole("listitem")).toHaveLength(1);
    expect(within(dialog).getByText("Step 2 の軌道修正")).toBeInTheDocument();

    // Pressing Escape dismisses the modal.
    await user.keyboard("{Escape}");
    expect(onClose).toHaveBeenCalledTimes(1);

    // Clicking backdrop also dismisses the modal.
    await user.click(screen.getByTestId("activity-log-backdrop"));
    expect(onClose).toHaveBeenCalledTimes(2);
  });
});

describe("RunStatusBar Daihon card", () => {
  const plan: Plan = {
    id: "p1",
    project_id: "proj1",
    session_id: "s1",
    goal: "VeilVoice",
    summary: "summary",
    approach: null,
    status: "executing",
    details_json: null,
    created_at: "",
    updated_at: "",
    steps: [
      {
        id: "st1",
        plan_id: "p1",
        position: 1,
        title: "準備",
        kind: "docs",
        instructions: null,
        expected_paths: [],
        assigned_agent: "agy",
        routing_reason: null,
        status: "running",
        attempts: 1,
        result_summary: null,
        updated_at: "",
      },
    ],
  };

  it("splits long Daihon stop headline into summary + stop section and renders inline code", () => {
    render(
      <RunStatusBar
        plan={plan}
        activity={{ planId: "p1", position: 1, title: "準備", worker: "agy", attempt: 1 }}
        correction={null}
        daihonHeadline="[P0] 身バレ防止・滑舌改善の固定声 (`veilvoice-stream-video-e2e`) — 停止: Step 1: 基盤 / s1-c1 — ビルド失敗"
      />,
    );

    const note = screen.getByTestId("daihon-note");
    expect(within(note).getByText("veilvoice-stream-video-e2e").tagName).toBe("CODE");
    expect(within(note).getByText("停止")).toBeInTheDocument();
    expect(note).toHaveTextContent("Step 1: 基盤 / s1-c1 — ビルド失敗");
  });
});
