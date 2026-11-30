import { describe, expect, it } from "vitest";
import { formatPartSummary, humanPartScope, splitPartInstructions } from "./partFormat";

describe("partFormat", () => {
  it("strips legacy embedded raw requests and clarification Q&A transcripts from card scope while keeping Q&A collapsible for modal", () => {
    const raw = `要望「Kantoku の herdr プラグインできれば作れないですかね？ Spaces, agents, の並びに Kantoku を足してほしい。

## 設計前の確認質問へのユーザー回答（必ず反映すること）
- **Q1 入口をどう置きますか？**: 「Kantoku」専用の Space を作る
- **Q2 本体の関係**: デーモンにローカル API を足す
」を満たす最小構成と各パーツ間のインターフェース・ファイル配置を定義する。Daihon の最優先シナリオ [P0] を通すことを本筋とする。過去の判断との一貫性を保つこと: Q1=専用Space`;

    const parsed = splitPartInstructions(raw);
    expect(parsed.cardScope).toBe("この要望を満たす最小構成と各パーツ間のインターフェース・ファイル配置を定義する。");
    expect(parsed.cardScope).not.toContain("## 設計前の確認質問");
    expect(parsed.cardScope).not.toContain("過去の判断");
    expect(parsed.clarifications).toContain("## 設計前の確認質問へのユーザー回答");
    expect(parsed.clarifications).toContain("Q1 入口をどう置きますか？");
    expect(humanPartScope(raw)).toBe(parsed.cardScope);
  });

  it("formats a dense single-line Japanese summary into a lead sentence and scannable bullets without splitting inside parentheses", () => {
    const dense =
      "herdr プラグインの共通設計を確定した。「Kantoku」Space（俯瞰チャット/パーツボード/Daihon/作業状況）とプランごとの Space（概要+パーツごとのログタブ、エージェント一覧への状態報告）、段階 0〜3 のリリース計画、Kantoku デーモンのローカル API v1 (docs/protocol.md、src/protocol.ts)、モジュールの型 (src/contracts.ts)、manifest と起動スクリプトを作り、単体テスト 61 件が通ることを確認した。Kantoku 本体側の API 実装は別リポジトリの作業として残る。";

    const formatted = formatPartSummary(dense);
    expect(formatted.lead).toBe("herdr プラグインの共通設計を確定した。");
    expect(formatted.bullets.length).toBeGreaterThanOrEqual(5);
    expect(formatted.bullets[0]).toContain("「Kantoku」Space（俯瞰チャット/パーツボード/Daihon/作業状況）");
    // Does not break inside `(docs/protocol.md、src/protocol.ts)`.
    expect(formatted.bullets.some((b) => b.includes("docs/protocol.md、src/protocol.ts"))).toBe(true);
    expect(formatted.bullets[formatted.bullets.length - 1]).toBe(
      "Kantoku 本体側の API 実装は別リポジトリの作業として残る。",
    );
  });

  it("keeps short single-sentence summaries as a single lead with no bullets", () => {
    const formatted = formatPartSummary("認証ミドルウェアを実装して単体テストを通した。");
    expect(formatted).toEqual({
      lead: "認証ミドルウェアを実装して単体テストを通した。",
      bullets: [],
    });
  });
});
