import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import SettingsScreen from "./SettingsView";
import { fakeApi } from "../test/fakes";

function setup() {
  const { api } = fakeApi();
  const onSaved = vi.fn();
  const user = userEvent.setup();
  render(<SettingsScreen api={api} onSaved={onSaved} />);
  return { api, user, onSaved };
}

describe("settings view", () => {
  it("loads the default numbered CLI brain: claude --model claude-opus-5-5 --effort high", async () => {
    setup();
    expect(await screen.findByRole("radio", { name: /ローカル CLI/ })).toBeChecked();
    expect(screen.getByTestId("cli-preview")).toHaveTextContent("claude --model claude-opus-5-5 --effort high");
    expect(screen.getByLabelText("CLI モデル")).toHaveValue("claude-opus-5-5");
    expect(screen.getByLabelText("daihon コマンドのパス")).toHaveValue("daihon");
  });

  it("changes the CLI model / effort via select boxes and saves through update_settings", async () => {
    const { api, user, onSaved } = setup();
    const spy = vi.spyOn(api, "updateSettings");
    await screen.findByTestId("cli-preview");
    await user.selectOptions(screen.getByLabelText("CLI モデル"), "claude-sonnet-5-5");
    await user.selectOptions(screen.getByLabelText("CLI effort"), "max");
    expect(screen.getByTestId("cli-preview")).toHaveTextContent("claude --model claude-sonnet-5-5 --effort max");
    await user.clear(screen.getByLabelText("daihon コマンドのパス"));
    await user.type(screen.getByLabelText("daihon コマンドのパス"), "/opt/bin/daihon");
    await user.click(screen.getByRole("button", { name: "設定を保存" }));
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("保存しました"));
    const patch = spy.mock.calls[0][0];
    expect(patch.brain).toMatchObject({ provider: "cli", cli_model: "claude-sonnet-5-5", cli_effort: "max" });
    expect(patch.brain).not.toHaveProperty("anthropic_api_key");
    expect(patch.daihon_binary).toBe("/opt/bin/daihon");
    expect(api.data.settings.brain.cli_model).toBe("claude-sonnet-5-5");
    expect(onSaved).toHaveBeenCalled();
  });

  it("switches to the Anthropic API and stores the key masked", async () => {
    const { api, user } = setup();
    await user.click(await screen.findByRole("radio", { name: /Anthropic API/ }));
    expect(screen.getByText("未設定")).toBeInTheDocument();
    await user.type(screen.getByLabelText("Anthropic API キー"), "sk-ant-test");
    await user.click(screen.getByRole("button", { name: "設定を保存" }));
    await waitFor(() => expect(screen.getByText("設定に保存済み")).toBeInTheDocument());
    expect(api.data.settings.brain).toMatchObject({ provider: "anthropic_api", anthropic_api_key: "sk-ant-test" });
    expect(screen.getByLabelText("Anthropic API キー")).toHaveValue("********");

    // Saving again without touching the key keeps it.
    await user.click(screen.getByRole("button", { name: "設定を保存" }));
    await waitFor(() => expect(api.data.settings.brain.anthropic_api_key).toBe("sk-ant-test"));
  });

  it("toggles worker agents and selects numbered models, custom models, effort and timeout", async () => {
    const { api, user } = setup();
    expect(await screen.findByTestId("worker-preview-claude")).toHaveTextContent(
      "claude -p --permission-mode acceptEdits --model claude-opus-5-5 --effort high",
    );
    expect(screen.getByTestId("worker-preview-codex")).toHaveTextContent("codex exec -s workspace-write");
    expect(screen.getByTestId("worker-preview-agy")).toHaveTextContent("agy --disable-slash-commands --mode accept-edits");

    await user.selectOptions(screen.getByLabelText("claude のモデル"), "claude-sonnet-5-5");
    await user.selectOptions(screen.getByLabelText("claude の effort"), "medium");
    expect(screen.getByTestId("worker-preview-claude")).toHaveTextContent("--model claude-sonnet-5-5 --effort medium");

    await user.selectOptions(screen.getByLabelText("codex のモデル"), "gpt-6.1-sol");
    await user.selectOptions(screen.getByLabelText("codex の effort"), "high");
    expect(screen.getByTestId("worker-preview-codex")).toHaveTextContent(
      "codex exec -s workspace-write -m gpt-6.1-sol -c model_reasoning_effort=high",
    );

    await user.selectOptions(screen.getByLabelText("agy のモデル"), "__custom__");
    await user.type(screen.getByLabelText("agy のモデル（カスタム入力）"), "gemini-4-neon-custom");
    await user.selectOptions(screen.getByLabelText("agy の effort"), "xhigh");
    expect(screen.getByTestId("worker-preview-agy")).toHaveTextContent(
      "agy --disable-slash-commands --mode accept-edits --model gemini-4-neon-custom --effort xhigh",
    );

    await user.clear(screen.getByLabelText("作業エージェントのタイムアウト（秒）"));
    await user.type(screen.getByLabelText("作業エージェントのタイムアウト（秒）"), "900");

    await user.click(screen.getByRole("checkbox", { name: "agy を有効にする" }));
    await user.click(screen.getByRole("button", { name: "設定を保存" }));
    await waitFor(() => expect(api.data.settings.workers.enabled).toEqual(["claude", "codex"]));
    expect(api.data.settings.workers).toMatchObject({
      claude_model: "claude-sonnet-5-5",
      claude_effort: "medium",
      codex_model: "gpt-6.1-sol",
      codex_effort: "high",
      agy_model: "gemini-4-neon-custom",
      agy_effort: "xhigh",
      timeout_secs: 900,
    });
  });

  it("loads live models from listAvailableModels and restricts effort per agy model", async () => {
    const { api, user } = setup();
    vi.spyOn(api, "listAvailableModels").mockResolvedValue({
      claude: [{ id: "claude-opus-5-5", label: "Claude Opus 5.5（claude-opus-5-5）", source: "builtin" }],
      codex: [{ id: "gpt-6.2-preview", label: "GPT-6.2 Preview（gpt-6.2-preview）", source: "cache" }],
      agy: [
        { id: "gemini-4-neon", label: "Gemini 4 Neon（gemini-4-neon）", source: "cli", efforts: ["low", "medium", "high", "xhigh"] },
        { id: "gemini-pro-orchestrator-neon", label: "Orchestrator (Neon)（gemini-pro-orchestrator-neon）", source: "cli", efforts: [] },
      ],
    });
    await user.click(await screen.findByRole("button", { name: "モデル一覧を再取得" }));
    await waitFor(() =>
      expect(screen.getByRole("option", { name: "GPT-6.2 Preview（gpt-6.2-preview）" })).toBeInTheDocument(),
    );
    await user.selectOptions(screen.getByLabelText("agy のモデル"), "gemini-4-neon");
    await user.selectOptions(screen.getByLabelText("agy の effort"), "xhigh");
    expect(screen.getByTestId("worker-preview-agy")).toHaveTextContent("--model gemini-4-neon --effort xhigh");

    // Switching to a fixed-effort model clears & disables the effort select.
    await user.selectOptions(screen.getByLabelText("agy のモデル"), "gemini-pro-orchestrator-neon");
    expect(screen.getByLabelText("agy の effort")).toBeDisabled();
    expect(screen.getByTestId("worker-preview-agy")).toHaveTextContent("--model gemini-pro-orchestrator-neon");
    expect(screen.getByTestId("worker-preview-agy")).not.toHaveTextContent("--effort");
  });

  it("shows the Daihon auto-registration toggle (on by default) and saves it", async () => {
    const { api, user, onSaved } = setup();
    const toggle = await screen.findByRole("checkbox", {
      name: "プラン承認時に Daihon を自動初期化・台本（シナリオ／ト書き）へ自動登録する",
    });
    expect(toggle).toBeChecked();
    const spy = vi.spyOn(api, "updateSettings");
    await user.click(toggle);
    expect(toggle).not.toBeChecked();
    await user.click(screen.getByRole("button", { name: "設定を保存" }));
    await waitFor(() => expect(api.data.settings.daihon_auto_sync).toBe(false));
    expect(spy.mock.calls[0][0].daihon_auto_sync).toBe(false);
    expect(onSaved).toHaveBeenCalledWith(expect.objectContaining({ settings: expect.objectContaining({ daihon_auto_sync: false }) }));
  });

  it("shows save errors", async () => {
    const { api, user } = setup();
    vi.spyOn(api, "updateSettings").mockRejectedValue(new Error("invalid settings"));
    await user.click(await screen.findByRole("button", { name: "設定を保存" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("invalid settings");
  });
});
