/**
 * Plan readability helpers: approach text → Markdown, command → purpose.
 */
import { describeCommand, formatApproachMarkdown } from "./planFormat";
import { parseBlocks } from "./Markdown";

const WALL =
  "【構成】録音・変換・評価の 3 層に分けます。 - 段階A：DSP で低遅延の変換を作る - 段階B：AI エンジンを差し替え可能にする " +
  "【ペルソナ声の作り方】(1) 5 分の録音を集める (2) 特徴量を抽出する (3) ペルソナとして保存する " +
  "【守ること】遅延は 50ms 以内。【参照した記憶】voicekit の決定「DSP 優先」";

describe("formatApproachMarkdown", () => {
  it("turns 【見出し】, inline ' - ' bullets and (1)(2)(3) into headings and real lists", () => {
    const md = formatApproachMarkdown(WALL);
    expect(md).toContain("#### 構成\n");
    expect(md).toContain("#### ペルソナ声の作り方\n");
    expect(md).toContain("#### 守ること\n");
    expect(md).toContain("#### 参照した記憶\n");
    expect(md).toContain("\n- 段階A：DSP で低遅延の変換を作る\n- 段階B：AI エンジンを差し替え可能にする");
    expect(md).toContain("\n1. 5 分の録音を集める\n2. 特徴量を抽出する\n3. ペルソナとして保存する");
    expect(md.startsWith("#### 構成")).toBe(true);
    expect(md).not.toMatch(/\n{3,}/);

    const blocks = parseBlocks(md);
    expect(blocks.filter((b) => b.t === "h").map((b) => (b as { text: string }).text)).toEqual([
      "構成",
      "ペルソナ声の作り方",
      "守ること",
      "参照した記憶",
    ]);
    const ul = blocks.find((b) => b.t === "ul") as { items: string[] };
    expect(ul.items).toEqual(["段階A：DSP で低遅延の変換を作る", "段階B：AI エンジンを差し替え可能にする"]);
    const ol = blocks.find((b) => b.t === "ol") as { items: string[] };
    expect(ol.items).toEqual(["5 分の録音を集める", "特徴量を抽出する", "ペルソナとして保存する"]);
  });

  it("handles full-width （1） and circled numbers, and leaves a single (1) alone", () => {
    expect(formatApproachMarkdown("手順：（1）準備する（2）実行する")).toBe("手順：\n1. 準備する\n2. 実行する");
    expect(formatApproachMarkdown("流れ ①集める ②まとめる")).toBe("流れ\n1. 集める\n2. まとめる");
    expect(formatApproachMarkdown("仕様書 (1) を参照して実装します。")).toBe("仕様書 (1) を参照して実装します。");
  });

  it("keeps text that is already Markdown exactly as written", () => {
    const md = "### 構成\n\n小さく作ります。\n\n- 段階A - 低遅延\n- 段階B\n\n1. 準備 (1) と (2) を確認\n\n```bash\nnpm test - x\n```";
    expect(formatApproachMarkdown(md)).toBe(md);
  });

  it("is safe on empty input", () => {
    expect(formatApproachMarkdown("")).toBe("");
    expect(formatApproachMarkdown(null)).toBe("");
  });
});

describe("describeCommand", () => {
  it("prefers the overseer's command_purposes", () => {
    expect(describeCommand("npm test", { "npm test": "全テストが通ることを確かめる" })).toBe("全テストが通ることを確かめる");
  });

  it("infers purposes of common tools when no purpose was given", () => {
    expect(describeCommand("uv sync")).toContain("依存パッケージ");
    expect(describeCommand("uv run pytest -q")).toMatch(/^pytest で自動テストを実行し、すべて通ることを確かめます/);
    expect(describeCommand("cargo test")).toContain("Rust");
    expect(describeCommand("npm test")).toContain("テストスイート");
    expect(describeCommand("npm run build")).toContain("ビルド");
    expect(describeCommand("bash tests/test_greet.sh")).toContain("テストスクリプト test_greet.sh");
  });

  it("explains app subcommands and well-known flags in natural Japanese", () => {
    expect(describeCommand("uv run voicekit devices")).toBe("利用できるオーディオ入出力デバイスの一覧を表示します。");
    expect(describeCommand("uv run voicekit record --duration 5 --output takes/me.wav")).toBe(
      "マイクから音声を録音し、5 秒間だけ実行し、結果を takes/me.wav に保存します。",
    );
    expect(describeCommand("uv run voicekit build-persona --input takes/")).toBe(
      "takes/ を入力に、録音した音声からペルソナ（声のモデル）を作成します。",
    );
    expect(describeCommand("uv run voicekit live --engine dsp --report-latency")).toBe(
      "DSP（信号処理）エンジンで、リアルタイム変換（ライブモード）を起動し、処理の遅延（レイテンシ）も計測して報告します。",
    );
    expect(describeCommand("voicekit convert-video in.mp4 --engine ai")).toBe(
      "AI（ニューラル）エンジンで、動画の音声トラックを変換して書き出します。",
    );
    expect(describeCommand("voicekit evaluate --json")).toBe("変換結果の品質を評価し、数値で確かめ、結果を JSON で出力します。");
    expect(describeCommand("./greet.sh --help")).toContain("ヘルプを表示");
  });

  it("falls back to a generic but honest description", () => {
    expect(describeCommand("./greet.sh Bob", undefined, "usage")).toContain("使い方の例として greet.sh を実行");
    expect(describeCommand("mytool")).toBe("`mytool` を実行し、エラーなく（終了コード 0 で）完了することを確かめます。");
  });
});
