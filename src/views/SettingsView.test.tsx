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
  it("loads the default CLI brain: claude --model opus --effort high", async () => {
    setup();
    expect(await screen.findByRole("radio", { name: /ローカル CLI/ })).toBeChecked();
    expect(screen.getByTestId("cli-preview")).toHaveTextContent("claude --model opus --effort high");
    expect(screen.getByLabelText("daihon コマンドのパス")).toHaveValue("daihon");
  });

  it("changes the CLI model / effort and saves through update_settings", async () => {
    const { api, user, onSaved } = setup();
    const spy = vi.spyOn(api, "updateSettings");
    await screen.findByTestId("cli-preview");
    await user.clear(screen.getByLabelText("CLI モデル"));
    await user.type(screen.getByLabelText("CLI モデル"), "sonnet");
    await user.selectOptions(screen.getByLabelText("CLI effort"), "max");
    expect(screen.getByTestId("cli-preview")).toHaveTextContent("claude --model sonnet --effort max");
    await user.clear(screen.getByLabelText("daihon コマンドのパス"));
    await user.type(screen.getByLabelText("daihon コマンドのパス"), "/opt/bin/daihon");
    await user.click(screen.getByRole("button", { name: "設定を保存" }));
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("保存しました"));
    const patch = spy.mock.calls[0][0];
    expect(patch.brain).toMatchObject({ provider: "cli", cli_model: "sonnet", cli_effort: "max" });
    expect(patch.brain).not.toHaveProperty("anthropic_api_key");
    expect(patch.daihon_binary).toBe("/opt/bin/daihon");
    expect(api.data.settings.brain.cli_model).toBe("sonnet");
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

  it("toggles worker agents and configures model, effort and timeout", async () => {
    const { api, user } = setup();
    expect(await screen.findByTestId("worker-preview-claude")).toHaveTextContent(
      "claude -p --permission-mode acceptEdits --model opus --effort high",
    );
    expect(screen.getByTestId("worker-preview-codex")).toHaveTextContent("codex exec -s workspace-write");
    expect(screen.getByTestId("worker-preview-agy")).toHaveTextContent("agy --disable-slash-commands --mode accept-edits");

    await user.clear(screen.getByLabelText("claude のモデル"));
    await user.type(screen.getByLabelText("claude のモデル"), "sonnet");
    await user.selectOptions(screen.getByLabelText("claude の effort"), "medium");
    expect(screen.getByTestId("worker-preview-claude")).toHaveTextContent("--model sonnet --effort medium");

    await user.type(screen.getByLabelText("codex のモデル"), "gpt-5.4");
    await user.selectOptions(screen.getByLabelText("codex の effort"), "high");
    expect(screen.getByTestId("worker-preview-codex")).toHaveTextContent(
      "codex exec -s workspace-write -m gpt-5.4 -c model_reasoning_effort=high",
    );

    await user.type(screen.getByLabelText("agy のモデル"), "gemini-3-pro");
    await user.selectOptions(screen.getByLabelText("agy の effort"), "xhigh");
    expect(screen.getByTestId("worker-preview-agy")).toHaveTextContent(
      "agy --disable-slash-commands --mode accept-edits --model gemini-3-pro --effort xhigh",
    );

    await user.clear(screen.getByLabelText("作業エージェントのタイムアウト（秒）"));
    await user.type(screen.getByLabelText("作業エージェントのタイムアウト（秒）"), "900");

    await user.click(screen.getByRole("checkbox", { name: "agy を有効にする" }));
    await user.click(screen.getByRole("button", { name: "設定を保存" }));
    await waitFor(() => expect(api.data.settings.workers.enabled).toEqual(["claude", "codex"]));
    expect(api.data.settings.workers).toMatchObject({
      claude_model: "sonnet",
      claude_effort: "medium",
      codex_model: "gpt-5.4",
      codex_effort: "high",
      agy_model: "gemini-3-pro",
      agy_effort: "xhigh",
      timeout_secs: 900,
    });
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
