import { render, screen } from "@testing-library/react";
import Markdown, { parseBlocks } from "./Markdown";
import { brainLabel, errorText, planDetails } from "../api";
import { defaultSettings } from "../mockApi";

describe("Markdown", () => {
  it("parses block structure", () => {
    const blocks = parseBlocks("# T\n\npara\nline2\n\n1. a\n2. b\n\n> q\n\n---\n\n```js\nx\n```");
    expect(blocks.map((b) => b.t)).toEqual(["h", "p", "ol", "quote", "hr", "code"]);
  });

  it("renders inline code, bold, italics and only safe links, never raw HTML", () => {
    render(<Markdown text={"`a` **b** *c* [ok](https://example.com) [bad](javascript:alert(1)) <img src=x>"} />);
    expect(screen.getByText("a").tagName).toBe("CODE");
    expect(screen.getByText("b").tagName).toBe("STRONG");
    expect(screen.getByText("c").tagName).toBe("EM");
    expect(screen.getByRole("link", { name: "ok" })).toHaveAttribute("href", "https://example.com");
    expect(screen.queryByRole("link", { name: "bad" })).toBeNull();
    expect(document.querySelector("img")).toBeNull();
    expect(screen.getByText(/<img src=x>/)).toBeInTheDocument();
  });

  it("renders the backend's plan message format", () => {
    render(
      <Markdown text={"📝 プランを作成しました\n\n### 目標\n挨拶 CLI\n\n### ステップ\n1. 実装 — 推奨: **claude**（理由）\n2. テスト — 推奨: **codex**"} />,
    );
    expect(screen.getByRole("heading", { name: "目標" })).toBeInTheDocument();
    expect(screen.getAllByRole("listitem")).toHaveLength(2);
    expect(screen.getByText("codex").tagName).toBe("STRONG");
  });

  it("does not turn intraword underscores like LC_ALL or snake_case into italics", () => {
    const { container } = render(
      <Markdown
        text={"env -u LANG -u LC_ALL -u LC_CTYPE pbpaste\nLC_ALL=en_US.UTF-8 pbpaste\nこれは _本当の斜体_ です"}
      />,
    );
    expect(container).toHaveTextContent("env -u LANG -u LC_ALL -u LC_CTYPE pbpaste");
    expect(container).toHaveTextContent("LC_ALL=en_US.UTF-8 pbpaste");
    const ems = container.querySelectorAll("em");
    expect(ems).toHaveLength(1);
    expect(ems[0].textContent).toBe("本当の斜体");
  });
});

describe("api helpers", () => {
  it("labels the brain for the sidebar badge", () => {
    const s = defaultSettings();
    const view = { settings: s, anthropic_key_source: "none" as const, openai_key_source: "none" as const };
    expect(brainLabel(view)).toBe("CLI: claude claude-opus-5-5 (high)");
    expect(brainLabel({ ...view, settings: { ...s, brain: { ...s.brain, provider: "openai_api" } } })).toBe("API: gpt-6.1-sol");
    expect(brainLabel({ ...view, settings: { ...s, brain: { ...s.brain, provider: "deterministic" } } })).toContain("Offline");
    expect(brainLabel(null)).toBe("Offline");
  });

  it("parses plan details defensively and formats errors", () => {
    expect(planDetails(null)).toEqual({});
    expect(planDetails({ details_json: "{bad" } as never)).toEqual({});
    expect(planDetails({ details_json: '{"usage_commands":["x"]}' } as never).usage_commands).toEqual(["x"]);
    expect(errorText(new Error("e"))).toBe("e");
    expect(errorText("s")).toBe("s");
    expect(errorText({ a: 1 })).toBe('{"a":1}');
  });
});
