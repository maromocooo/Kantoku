import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { vi } from "vitest";
import App from "./App";
import type { ChatResponse, KantokuApi, Message, Plan } from "./api";

const project = { id: "p1", name: "greet", root_path: "/tmp/greet", description: null };

function msg(id: string, role: string, content: string, kind = "chat"): Message {
  return { id, session_id: "s1", role, kind, content, created_at: "2026-11-26T00:00:00Z" };
}

const plan: Plan = {
  id: "plan1",
  project_id: "p1",
  goal: "挨拶 CLI",
  status: "planning",
  approach: "最小構成",
  steps: [
    { id: "a", position: 1, title: "実装", status: "pending", assigned_agent: "claude", routing_reason: "r" },
    { id: "b", position: 2, title: "テスト", status: "pending", assigned_agent: "codex", routing_reason: "r" },
  ],
};

function fakeApi(overrides: Partial<KantokuApi> = {}): KantokuApi {
  return {
    listProjects: vi.fn().mockResolvedValue([project]),
    createProject: vi.fn().mockResolvedValue(project),
    selectProject: vi.fn().mockResolvedValue(project),
    getSettings: vi.fn().mockResolvedValue({ settings: { current_project_id: "p1" } }),
    listSessions: vi.fn().mockResolvedValue([]),
    getMessages: vi.fn().mockResolvedValue([]),
    sendMessage: vi.fn(),
    getActivePlan: vi.fn().mockResolvedValue(null),
    approvePlan: vi.fn().mockResolvedValue({ ...plan, status: "approved" }),
    onOrchestratorEvent: vi.fn().mockResolvedValue(() => {}),
    ...overrides,
  };
}

describe("ChatView", () => {
  it("sends a request to the overseer, shows the reply and approves the plan", async () => {
    const response: ChatResponse = {
      session_id: "s1",
      intent: "dev_request",
      user_message: msg("m1", "user", "挨拶 CLI が欲しい"),
      reply: msg("m2", "assistant", "📝 プランを作成しました", "plan"),
      plan,
    };
    const api = fakeApi({ sendMessage: vi.fn().mockResolvedValue(response) });
    const user = userEvent.setup();
    render(<App api={api} />);

    const box = await screen.findByRole("textbox", { name: "俯瞰エージェントへのメッセージ" });
    await waitFor(() => expect(box).toBeEnabled());
    await user.type(box, "挨拶 CLI が欲しい");
    await user.click(screen.getByRole("button", { name: "送信" }));

    expect(api.sendMessage).toHaveBeenCalledWith("p1", null, "挨拶 CLI が欲しい");
    expect(await screen.findByText("📝 プランを作成しました")).toBeInTheDocument();
    expect(screen.getByText("挨拶 CLI が欲しい")).toBeInTheDocument();
    expect(screen.getByRole("complementary", { name: "プラン" })).toHaveTextContent("承認待ち");
    expect(box).toHaveValue("");

    await user.click(screen.getByRole("button", { name: "承認して自律実行" }));
    expect(api.approvePlan).toHaveBeenCalledWith("plan1", true);
    expect(await screen.findByText(/承認済み/)).toBeInTheDocument();
  });

  it("asks for a project first when none exists", async () => {
    const api = fakeApi({ listProjects: vi.fn().mockResolvedValue([]) });
    const user = userEvent.setup();
    render(<App api={api} />);
    await user.type(await screen.findByLabelText("プロジェクト名"), "greet");
    await user.type(screen.getByLabelText("作業ディレクトリ"), "/tmp/greet");
    await user.click(screen.getByRole("button", { name: "登録" }));
    expect(api.createProject).toHaveBeenCalledWith("greet", "/tmp/greet");
    expect(api.selectProject).toHaveBeenCalledWith("p1");
    expect(await screen.findByRole("textbox", { name: "俯瞰エージェントへのメッセージ" })).toBeInTheDocument();
  });

  it("shows IPC errors instead of failing silently", async () => {
    const api = fakeApi({ sendMessage: vi.fn().mockRejectedValue(new Error("brain offline")) });
    const user = userEvent.setup();
    render(<App api={api} />);
    const box = await screen.findByRole("textbox", { name: "俯瞰エージェントへのメッセージ" });
    await waitFor(() => expect(box).toBeEnabled());
    await user.type(box, "こんにちは");
    await user.click(screen.getByRole("button", { name: "送信" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("brain offline");
  });
});
