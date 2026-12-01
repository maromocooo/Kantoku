import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import App, { defaultApi } from "./App";
import { fakeApi } from "./test/fakes";

describe("App shell", () => {
  it("renders the brand, the brain badge and opens on the overseer chat", async () => {
    const { api } = fakeApi();
    render(<App api={api} />);
    expect(screen.getByRole("heading", { level: 1, name: "Kantoku" })).toBeInTheDocument();
    expect(screen.getByRole("heading", { level: 2, name: "俯瞰チャット" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "俯瞰チャット" })).toHaveAttribute("aria-pressed", "true");
    await waitFor(() => expect(screen.getByTestId("brain-badge")).toHaveTextContent("CLI: claude claude-opus-5-5 (high)"));
    expect(await screen.findByRole("heading", { name: "何を作りましょう？" })).toBeInTheDocument();
    // Browser preview is clearly labelled.
    expect(screen.getByRole("note")).toHaveTextContent("ブラウザプレビュー中");
  });

  it("switches between the six views from the sidebar", async () => {
    const { api } = fakeApi();
    const user = userEvent.setup();
    render(<App api={api} />);
    const nav = screen.getByRole("navigation", { name: "ビュー切替" });
    const labels = within(nav).getAllByRole("button").map((b) => b.textContent);
    expect(labels).toEqual(["俯瞰チャット", "パーツボード", "コンテキストグラフ", "記憶＆用語", "Daihon＆作業状況", "設定"]);
    for (const label of labels.slice(1)) {
      await user.click(within(nav).getByRole("button", { name: label! }));
      expect(screen.getByRole("heading", { level: 2, name: label! })).toBeInTheDocument();
      expect(within(nav).getByRole("button", { name: label! })).toHaveAttribute("aria-pressed", "true");
    }
    await user.click(within(nav).getByRole("button", { name: "コンテキストグラフ" }));
    expect(await screen.findAllByTestId("graph-node")).not.toHaveLength(0);
  });

  it("lists projects, switches project and creates a new one inline", async () => {
    const { api } = fakeApi();
    const user = userEvent.setup();
    render(<App api={api} />);
    const projects = screen.getByRole("region", { name: "プロジェクト" });
    await waitFor(() => expect(within(projects).getByRole("button", { name: "kantoku" })).toHaveAttribute("aria-current", "true"));
    await user.click(within(projects).getByRole("button", { name: "daihon" }));
    await waitFor(() => expect(within(projects).getByRole("button", { name: "daihon" })).toHaveAttribute("aria-current", "true"));
    expect(api.data.settings.current_project_id).toBe("p-daihon");

    await user.click(within(projects).getByRole("button", { name: "新規プロジェクト" }));
    const form = within(projects).getByRole("form", { name: "新規プロジェクト" });
    await user.type(within(form).getByLabelText("プロジェクト名"), "greet");
    await user.type(within(form).getByLabelText("ローカルリポジトリのパス"), "/tmp/greet");
    await user.click(within(form).getByRole("button", { name: "追加" }));
    await waitFor(() => expect(within(projects).getByRole("button", { name: "greet" })).toHaveAttribute("aria-current", "true"));
    expect(api.data.projects.find((p) => p.name === "greet")?.root_path).toBe("/tmp/greet");
    expect(screen.queryByRole("form", { name: "新規プロジェクト" })).toBeNull();
  });

  it("starts a new session and lists sessions of the project", async () => {
    const { api } = fakeApi();
    const user = userEvent.setup();
    render(<App api={api} />);
    await screen.findByRole("heading", { name: "何を作りましょう？" });
    await user.type(screen.getByRole("textbox", { name: "俯瞰エージェントへのメッセージ" }), "はじめまして{Enter}");
    const sessions = await screen.findByRole("region", { name: "セッション" });
    await waitFor(() => expect(within(sessions).getByRole("button", { name: "はじめまして" })).toHaveAttribute("aria-current", "true"));

    await user.click(within(sessions).getByRole("button", { name: "新規セッション" }));
    await waitFor(() => expect(within(sessions).getAllByRole("button", { name: /新しい会話|はじめまして/ })).toHaveLength(2));
    expect(within(sessions).getByRole("button", { name: "新しい会話" })).toHaveAttribute("aria-current", "true");
    expect(await screen.findByRole("heading", { name: "何を作りましょう？" })).toBeInTheDocument();

    // Going back to the first session restores its messages.
    await user.click(within(sessions).getByRole("button", { name: "はじめまして" }));
    expect(await screen.findByText("はじめまして", { selector: ".bubble *" })).toBeInTheDocument();
  });

  it("shows onboarding with a project form on first launch", async () => {
    const { api } = fakeApi({ empty: true });
    const user = userEvent.setup();
    render(<App api={api} />);
    const onboarding = await screen.findByRole("region", { name: "はじめに" });
    expect(within(onboarding).getByText("Kantoku へようこそ")).toBeInTheDocument();
    await user.type(within(onboarding).getByLabelText("プロジェクト名"), "first");
    await user.click(within(onboarding).getByRole("button", { name: "追加" }));
    expect(await screen.findByRole("heading", { name: "何を作りましょう？" })).toBeInTheDocument();
  });

  it("falls back to the mock API outside Tauri", () => {
    expect(defaultApi().mode).toBe("mock");
  });

  it("updates the brain badge after saving settings", async () => {
    const { api } = fakeApi();
    const user = userEvent.setup();
    render(<App api={api} />);
    await user.click(screen.getByRole("button", { name: "設定" }));
    await user.click(await screen.findByRole("radio", { name: /Anthropic API/ }));
    await user.click(screen.getByRole("button", { name: "設定を保存" }));
    await waitFor(() => expect(screen.getByTestId("brain-badge")).toHaveTextContent("API: claude-opus-5-5"));
  });

  it("preserves unsent chat composer text when switching to another tab and returning", async () => {
    const { api } = fakeApi();
    const user = userEvent.setup();
    render(<App api={api} />);
    const composer = await screen.findByRole("textbox", { name: "俯瞰エージェントへのメッセージ" });
    await user.type(composer, "途中で書いていた大事な要件メモ");
    expect(composer).toHaveValue("途中で書いていた大事な要件メモ");

    // Switch to Settings and Parts Board, then return to Chat.
    await user.click(screen.getByRole("button", { name: "設定" }));
    expect(screen.getByRole("heading", { level: 2, name: "設定" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "パーツボード" }));
    expect(screen.getByRole("heading", { level: 2, name: "パーツボード" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "俯瞰チャット" }));

    expect(await screen.findByRole("textbox", { name: "俯瞰エージェントへのメッセージ" })).toHaveValue(
      "途中で書いていた大事な要件メモ",
    );
  });

  it("shows stale-daemon warning banner and lets user restart daemon in one click", async () => {
    const { api } = fakeApi();
    vi.spyOn(api, "getDaemonStatus").mockResolvedValue({
      execution_mode: "daemon",
      supported: true,
      installed: true,
      running: true,
      pid: 62330,
      socket_path: "/tmp/kantokud.sock",
      plist_path: "/tmp/com.kantoku.daemon.plist",
      log_path: "/tmp/kantokud.log",
      binary_path: "/tmp/kantoku",
      running_plans: [],
      last_error: null,
      stale_binary: true,
    });
    const stopSpy = vi.spyOn(api, "stopDaemon");
    const startSpy = vi.spyOn(api, "startDaemon");
    const user = userEvent.setup();

    render(<App api={api} />);
    const banner = await screen.findByTestId("stale-daemon-banner");
    expect(banner).toHaveTextContent("古いバージョンの常駐デーモン");
    await user.click(screen.getByTestId("restart-stale-daemon-btn"));
    expect(stopSpy).toHaveBeenCalled();
    expect(startSpy).toHaveBeenCalled();
    await waitFor(() => expect(screen.queryByTestId("stale-daemon-banner")).not.toBeInTheDocument());
  });
});
