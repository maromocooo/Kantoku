import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import App from "./App";

describe("App shell", () => {
  it("renders the brand and opens on the overseer chat view", () => {
    render(<App />);
    expect(screen.getByRole("heading", { level: 1, name: "Kantoku" })).toBeInTheDocument();
    expect(screen.getByRole("heading", { level: 2, name: "俯瞰エージェント" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "俯瞰エージェント" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
  });

  it("switches to the context graph view from the sidebar", async () => {
    const user = userEvent.setup();
    render(<App />);
    await user.click(screen.getByRole("button", { name: "コンテキストグラフ" }));
    expect(screen.getByRole("heading", { level: 2, name: "コンテキストグラフ" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "コンテキストグラフ" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
    expect(screen.getByRole("button", { name: "俯瞰エージェント" })).toHaveAttribute(
      "aria-pressed",
      "false",
    );
  });
});
