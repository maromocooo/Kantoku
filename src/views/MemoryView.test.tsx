import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import MemoryView from "./MemoryView";
import { fakeApi } from "../test/fakes";

function setup() {
  const { api } = fakeApi();
  const user = userEvent.setup();
  render(<MemoryView api={api} projects={api.data.projects} currentProjectId="p-kantoku" />);
  return { api, user };
}

describe("memory view", () => {
  it("lists decisions (ADR) and the glossary across projects with their source", async () => {
    const { user } = setup();
    const decisions = await screen.findAllByTestId("decision-card");
    expect(decisions).toHaveLength(3);
    expect(within(decisions[0]).getByText("記憶はローカル SQLite に保存する")).toBeInTheDocument();
    expect(within(decisions[0]).getByText("トレードオフ")).toBeInTheDocument();
    expect(within(decisions[0]).getByText("kantoku")).toBeInTheDocument();

    await user.click(screen.getByRole("tab", { name: /用語辞典/ }));
    const terms = screen.getAllByTestId("term-card");
    expect(terms.map((t) => t.querySelector("strong")!.textContent)).toEqual(
      expect.arrayContaining(["ト書き", "DRIFT", "俯瞰エージェント"]),
    );
  });

  it("filters the lists by project", async () => {
    const { user } = setup();
    await screen.findAllByTestId("decision-card");
    await user.selectOptions(screen.getByRole("combobox", { name: "表示するプロジェクト" }), "p-daihon");
    await waitFor(() => expect(screen.getAllByTestId("decision-card")).toHaveLength(1));
    expect(screen.getByText("ト書きは親シナリオ通過後に検証する")).toBeInTheDocument();
  });

  it("searches across projects in real time and shows provenance", async () => {
    const { api, user } = setup();
    const spy = vi.spyOn(api, "searchMemory");
    await user.type(screen.getByRole("searchbox", { name: "記憶を横断検索" }), "ト書き");
    const results = await screen.findByRole("region", { name: "検索結果" });
    await waitFor(() => expect(within(results).getAllByTestId("search-hit").length).toBeGreaterThan(0));
    expect(spy).toHaveBeenLastCalledWith("ト書き", "p-kantoku", 20);
    const hit = within(results).getAllByTestId("search-hit")[0];
    expect(within(hit).getByText("daihon")).toBeInTheDocument();
    expect(within(hit).getByText(/出典:/)).toBeInTheDocument();
    expect(within(hit).getByText(/背景:/)).toBeInTheDocument();

    await user.clear(screen.getByRole("searchbox", { name: "記憶を横断検索" }));
    await waitFor(() => expect(screen.queryByRole("region", { name: "検索結果" })).toBeNull());
  });

  it("adds a decision and a term manually", async () => {
    const { api, user } = setup();
    await screen.findAllByTestId("decision-card");
    await user.click(screen.getByRole("button", { name: "設計判断を追加" }));
    const form = screen.getByRole("form", { name: "設計判断の追加" });
    await user.click(within(form).getByRole("button", { name: "記録する" }));
    expect(within(form).getByRole("alert")).toHaveTextContent("必須");
    await user.type(within(form).getByLabelText("タイトル"), "IPC は 23 コマンドに揃える");
    await user.type(within(form).getByLabelText("結論"), "list_plans を追加する");
    await user.type(within(form).getByLabelText("理由・背景"), "Daihon 画面でプラン履歴を出すため");
    await user.click(within(form).getByRole("button", { name: "記録する" }));
    expect(await screen.findByRole("status")).toHaveTextContent("設計判断「IPC は 23 コマンドに揃える」を記録しました");
    expect(screen.getAllByTestId("decision-card")).toHaveLength(4);
    expect(api.data.decisions.at(-1)).toMatchObject({ project_id: "p-kantoku", source_ref: "manual" });

    await user.click(screen.getByRole("button", { name: "用語を追加" }));
    const termForm = screen.getByRole("form", { name: "用語の追加" });
    await user.selectOptions(within(termForm).getByLabelText("プロジェクト"), "p-daihon");
    await user.type(within(termForm).getByLabelText("用語"), "見張り役");
    await user.type(within(termForm).getByLabelText("意味"), "シナリオを検証する別エージェント");
    await user.click(within(termForm).getByRole("button", { name: "記録する" }));
    await waitFor(() => expect(screen.getAllByTestId("term-card")).toHaveLength(4));
    expect(api.data.terms.at(-1)).toMatchObject({ project_id: "p-daihon", term: "見張り役" });
  });
});
