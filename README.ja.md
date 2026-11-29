<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/kantoku-logo-dark.png" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/kantoku-logo.png" />
    <img alt="Kantoku" src="docs/assets/kantoku-logo.png" width="320" />
  </picture>
</p>

<p align="center">
  <a href="README.md">English</a> | <strong>日本語</strong>
</p>

# Kantoku

**Kantoku（監督）** は、1 体の**俯瞰エージェント**を唯一の対話窓口として自律開発を進める macOS デスクトップアプリ（Tauri v2 + React）です。

「こういうものが欲しい」と自然言語で伝えるだけで、曖昧な仕様や重要な設計分岐があれば先に選択肢付きでヒアリングし、方針・前提・ステップを含むプランを提案します。承認後はシナリオを独立した**パーツ**に自動分解し、`git worktree` で隔離しながら複数の作業エージェント（`claude` / `codex` / `agy`）へ並列で振り分け、単体テスト・（任意の）パーツ確認・自動統合・[Daihon](https://github.com/maromocooo/Daihon) によるシナリオ検証を経て、動作確認済みの手順付き完了報告まで届けます。

対話・設計判断・用語はローカル SQLite に永続化されるため、「〇〇プロジェクトの△△ってどういう意味だっけ？」とプロジェクトを横断して出典付きで質問することもできます。

## 主な機能

- **単一の俯瞰窓口 × 複数作業エージェント**：対話相手は俯瞰エージェント（`claude` / `codex` / `agy` CLI、Anthropic API、OpenAI API）だけ。必要に応じて対象リポジトリを読み取り専用で参照しつつ、実装・テスト・ドキュメント作成は適材適所で作業エージェントへ任せます。
- **設計前の事前ヒアリング＆前提の明示**：プラン作成前に手戻りの大きい分岐点だけ選択肢付き（おすすめ・理由・自由記述・一括スキップ対応）で確認し、回答を設計判断として自動記録します。細部の仮決めもプランカード上に「今回の前提」として明示します。
- **シナリオ自動パーツ分解＆並列開発（`git worktree`）**：シナリオを上限なしのパーツに自動分割し、依存関係（Wave）に沿って指定した最大並列数（1〜16）まで隔離ワークツリーで同時開発・パーツ単体テストを実施。パーツごとのユーザー確認（OK／修正指示）チェックポイントもオン／オフ可能です。
- **非ブロッキングな実行中質問**：作業エージェントが人の判断なしに進められないときだけ該当パーツのみを「回答待ち」で一時停止し、独立した他パーツは裏で並列開発を継続します。
- **Daihon ＆ Kantoku 統一の双方向スマホ通知（`ntfy`）**：設定画面で 1 つのトピックを設定するだけで、設計前の確認質問・パーツ確認待ち・Daihon の全ステップ通過通知がスマホへ届き、通知ボタンのタップや返信メッセージからそのまま回答・承認できます。
- **Daihon 連携＆自動修正ループ**：プラン承認時の Daihon 自動初期化・台本登録、バックグラウンド自動見張り、ドリフト検知（`[DRIFT]`）、未達時の自動修正→再見張りループに対応しています。
- **バックグラウンド常駐（デーモン）＆実行ログ可視化**：`launchd` による常駐実行（`kantoku --daemon`）を選べば、ウィンドウを閉じても自律開発が止まりません。稼働中の全エージェント／サブエージェント一覧と、インスタンス単位の実行ログフィルタを備えています。
- **プロジェクト横断記憶＆コンテキストグラフ**：SQLite に蓄積したプロジェクト・設計判断・用語・Daihon シナリオの繋がりをインタラクティブな SVG グラフで探索できます。

## 動作要件

- macOS 11+、Node.js 20+、Rust（stable）、Xcode Command Line Tools
- ローカル CLI（Finder／Dock 起動時もログインシェルの `PATH` を自動補完して探索します）：`claude`（既定の俯瞰脳・作業役）、`codex`、`agy`、`daihon`
- または Anthropic / OpenAI の API キー（**設定**画面、または環境変数 `ANTHROPIC_API_KEY` / `OPENAI_API_KEY`）

## クイックスタート

```bash
npm install
npm run tauri dev                          # ホットリロード付き開発起動
npm run tauri build -- --bundles app       # リリース用 .app ビルド
open src-tauri/target/release/bundle/macos/Kantoku.app
```

**ブラウザ単体プレビュー（Tauri なし）**：`npm run dev` を起動して <http://localhost:1420> を開くと、組み込みデモデータで全画面を操作できます。URL 末尾に `#parts`・`#graph`・`#memory`・`#daihon`・`#settings` を付けると該当ビューを直接開けます。

データは `~/Library/Application Support/com.kantoku.desktop/kantoku.db` に保存されます（環境変数 `KANTOKU_DB_PATH` で変更可能）。

### ウィンドウなしでの疎通確認

```bash
src-tauri/target/release/bundle/macos/Kantoku.app/Contents/MacOS/kantoku \
  --headless-chat --project demo --db /tmp/kantoku-check.db "挨拶 CLI が欲しい"
```

GUI と同じ `AppState` を通して 1 ターン実行し、俯瞰エージェントの応答とプランを JSON で出力します（既定は `--provider deterministic` のためログイン不要）。

## 画面構成

| 画面 | できること |
| --- | --- |
| **俯瞰チャット** | 俯瞰エージェントとの対話画面。設計前ヒアリングカード、プラン承認カード（並列／順次切替・最大並列数・パーツ確認チェックポイント・前提一覧）、リアルタイム進捗バー、エージェント別実行ログドロワー、記憶の出典カード、動作確認済み完了レポートを表示します。 |
| **パーツボード** | パーツ並列開発の専用ボード。3 段階パイプライン進捗、並列枠メーター、ウェーブ別／ステータス別（カンバン）表示、各パーツの単体テスト結果、差分プレビューモーダル、インラインの承認／修正指示／質問回答に対応します。 |
| **コンテキストグラフ** | プロジェクト・設計決定・用語・Daihon シナリオ（PASS / FAIL / 親待 / DRIFT）を階層＋力学レイアウトの SVG で可視化。ズーム・パン・種別／プロジェクト絞り込み・検索・関連ノード移動が可能です。 |
| **記憶＆用語** | プロジェクト横断のライブ検索（出典付き）、設計決定（ADR）一覧、用語集、手動追記フォームを提供します。 |
| **Daihon＆作業状況** | シナリオ→ト書きツリーとチェック項目（`[x]` / `[!]` / `[ ]`）、ドリフト警告、最優先の停止箇所、手動 `daihon watch` 実行ボタン、直近の作業エージェント実行履歴・プラン履歴を確認できます。 |
| **設定** | 俯瞰エージェントの脳（ローカル CLI / Anthropic API / OpenAI API / オフライン）、各作業エージェントの CLI・モデル・effort、アプリ内／デーモン常駐、並列パーツ既定値、Daihon 連携、`ntfy` スマホ通知（テスト送信付き）を設定できます。 |

ライト／ダークモードは macOS の外観設定に自動追従します。

## 基本の使い方

1. サイドバーの **+** からプロジェクト名とローカルリポジトリのパスを登録します。
2. **俯瞰チャット**で作りたいものを伝えます（例：「名前を渡すと挨拶を表示する CLI が欲しい」）。
3. 確認が必要な分岐がある場合は**設計前ヒアリングカード**が表示されるので、選択肢を選んで送信します（「おすすめを全部選ぶ」「スキップしてお任せ」も可能）。
4. **プランカード**でパーツ分割・前提・並列数・パーツ確認の有無を確かめ、**承認して自律開発を開始**を押します。
5. **パーツボード**や進捗バーで並列開発・単体テスト・統合の様子を確認します（`ntfy` を有効にしていればスマホからの回答・承認も可能です）。
6. 完了レポートに記載された検証済みコマンドをコピーして成果物を試します。
7. いつでも「daihon プロジェクトのト書きってどういう意味だっけ？」のように、プロジェクト横断で過去の記憶を出典付きで質問できます。

## Daihon ＆ `ntfy` 通知連携

[Daihon](https://github.com/maromocooo/Daihon) はシナリオ駆動の開発ハーネスです（`scenarios/*.md` と `.daihon/` で状態を管理）。

- プラン承認時に Daihon の自動初期化およびシナリオ／ト書きへの自動登録を行えます（既存設定は上書きしません）。
- 実行中および完了後に Daihon の状態・ドリフト警告を確認し、未達項目が残っていれば自動で見張り→修正→再見張りのループを回します。
- **設定 → 通知・スマホ連携（Daihon ＆ Kantoku / ntfy）** でトピックを 1 つ設定すれば、Kantoku の質問／パーツ確認通知と Daihon の全ステップ通過通知（`DAIHON_NTFY_TOPIC` へ自動引き継ぎ）をまとめてスマホで受け取り、返信できます。

## 開発・テスト

```bash
npm test                                    # Vitest + React Testing Library
npm run build                               # tsc --noEmit + Vite 本番ビルド
cd src-tauri && cargo test                  # Rust ユニット / 統合 / E2E テスト
cd src-tauri && cargo clippy --all-targets -- -D warnings
```

### ディレクトリ構成

- `src/api.ts`: 全 41 個の Tauri IPC コマンドと `kantoku://orchestrator` イベントストリームの型付きラッパー
- `src/mockApi.ts`: ブラウザプレビュー・UI テスト用のインメモリ実装
- `src/views/`: Chat / PartsBoard / Graph / Memory / Daihon / Settings の各画面
- `src/components/`: PlanCard / ClarificationCard / ReportCard / RunStatusBar / ActiveAgentsPopover / RuntimeLogDrawer / Sidebar / Composer / Markdown
- `src-tauri/src/`: `memory`（SQLite）、`daihon`（連携・自動同期）、`graph`、`llm`（CLI / API / 決定論）、`workers`（ランナー・ルーター・`git worktree`）、`orchestrator`（順次＆並列実行・ヒアリング・検証・軌道修正）、`notify`（双方向 `ntfy`）、`daemon`（`launchd`）、`process`（PATH 補完・プロセスグループ制御）、`commands`（IPC）

## ドキュメント

- **English README**: [README.md](README.md)
- **Daihon × Kantoku 開発運用プレイブック**: [docs/daihon-kantoku-workflow.md](docs/daihon-kantoku-workflow.md)
