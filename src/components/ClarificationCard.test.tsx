import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import ClarificationCard from "./ClarificationCard";
import PlanCard from "./PlanCard";
import type { PendingQuestion, Plan } from "../api";

function makeSixQuestions(): PendingQuestion {
  return {
    id: "q-unbounded",
    kind: "pre_plan",
    project_id: "p-kantoku",
    session_id: "s-1",
    plan_id: null,
    part_key: null,
    original_request: "マルチデバイス同期アプリを作りたい",
    intro: "方針の大きな分岐点だけ先に確認します。",
    questions: Array.from({ length: 6 }, (_, idx) => ({
      id: `q${idx + 1}`,
      question: `設計確認ポイント ${idx + 1}`,
      why: `後から変えると手戻りが大きいため（${idx + 1}）`,
      options: [
        { label: `案A-${idx + 1}`, recommended: true, detail: "シンプルで保守しやすい" },
        { label: `案B-${idx + 1}`, recommended: false, detail: "拡張性重視" },
      ],
    })),
    created_at: "2026-11-27T12:00:00Z",
    created_unix: 1795780800,
    status: "open",
  };
}

describe("ClarificationCard", () => {
  it("renders all questions without any count cap, supports option picks, custom overrides, recommended-all and skip", async () => {
    const user = userEvent.setup();
    const onSubmit = vi.fn();
    render(<ClarificationCard question={makeSixQuestions()} notifyEnabled={true} onSubmit={onSubmit} />);

    // All 6 questions render (no 2-4 cap) and ntfy pill is shown.
    expect(screen.getAllByTestId("clarify-question-item")).toHaveLength(6);
    expect(screen.getByText("ntfy 返信対応")).toBeInTheDocument();

    // Pick non-recommended option on Q1, type custom text on Q2.
    await user.click(screen.getByRole("button", { name: /案B-1/ }));
    await user.type(screen.getByLabelText("Q2 の自由記述回答"), "SQLite + CRDT で同期したい");

    await user.click(screen.getByRole("button", { name: "この回答でプランを作成" }));
    expect(onSubmit).toHaveBeenCalledTimes(1);
    const [answers, skip] = onSubmit.mock.calls[0];
    expect(skip).toBe(false);
    expect(answers).toHaveLength(6);
    expect(answers[0]).toEqual({ question_id: "q1", answer: "案B-1" });
    expect(answers[1]).toEqual({ question_id: "q2", answer: "SQLite + CRDT で同期したい" });
    expect(answers[5]).toEqual({ question_id: "q6", answer: "案A-6" });

    // Click "おすすめを全部選ぶ" resets custom text and picks recommended everywhere.
    await user.click(screen.getByRole("button", { name: "おすすめを全部選ぶ" }));
    expect(screen.getByLabelText("Q2 の自由記述回答")).toHaveValue("");
    await user.click(screen.getByRole("button", { name: "この回答でプランを作成" }));
    expect(onSubmit.mock.calls[1][0][0]).toEqual({ question_id: "q1", answer: "案A-1" });
    expect(onSubmit.mock.calls[1][0][1]).toEqual({ question_id: "q2", answer: "案A-2" });

    // Click skip button.
    await user.click(screen.getByRole("button", { name: "スキップしてお任せでプラン作成" }));
    expect(onSubmit.mock.calls[2]).toEqual([[], true]);
  });
});

describe("PlanCard — assumptions", () => {
  it("renders overseer assumptions cleanly before plan approval", () => {
    const plan: Plan = {
      id: "plan-assump",
      project_id: "p-kantoku",
      goal: "CLI ツールの実装",
      status: "planning",
      summary: "最小構成で作る",
      approach: "単一バイナリ",
      details_json: JSON.stringify({
        assumptions: ["設定ファイルは TOML 形式を既定とする", "ログは stderr に JSON で出力する"],
      }),
      steps: [{ id: "s1", position: 1, title: "実装", status: "pending", assigned_agent: "claude", routing_reason: null }],
    };

    render(<PlanCard plan={plan} onApprove={() => {}} />);
    const box = screen.getByTestId("plan-assumptions");
    expect(box).toHaveTextContent("設定ファイルは TOML 形式を既定とする");
    expect(box).toHaveTextContent("ログは stderr に JSON で出力する");
  });
});
