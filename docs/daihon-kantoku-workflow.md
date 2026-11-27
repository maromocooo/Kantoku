# Daihon × Kantoku 開発ワークフロー完全ガイド

「**`xxx` という新しいプロダクトをゼロから 1 本作って試す**」ときに、迷わずそのまま叩けるコマンド＆画面操作ベースの手順書です。

---

## 0. 全体像（役割分担）

```mermaid
flowchart LR
    U["ユーザー"] -->|"1. 台本登録 (CLI/TUI)"| D["Daihon (台本)"]
    U -->|"2. 要望・プラン承認 (macOSアプリ)"| K["Kantoku (俯瞰エージェント)"]
    K -->|"3. タスク自動委譲 & 継続"| W["作業エージェント (claude / codex / agy)"]
    W -->|"4. コード実装"| R["対象リポジトリ (~/projects/xxx)"]
    D -->|"5. 別エージェントで裏見張り"| R
    D -->|"6. 進捗 / [DRIFT] 警告"| K
    K -->|"7. 逸脱時に自動軌道修正"| W
    D -->|"8. 全ステップ通過時のみ通知"| P["スマホ (ntfy)"]
    K -->|"9. 使い方付き完了レポート"| U
```

| ツール | 役割 | 触るタイミング |
| :--- | :--- | :--- |
| **Daihon（台本）** | 「一番試したい使い方（シナリオ／ト書き）」の定義・独立エージェント見張り・ドリフト検知・スマホ通知 | プロジェクト開始時・ト書き追加時・進捗/手動チェック確認時 |
| **Kantoku（監督）** | 唯一の対話窓口（俯瞰エージェント）・プランニング・作業エージェント自動委譲＆コピペ不要継続・プロジェクト横断の記憶＆コンテキストグラフ | 普段の開発のメイン窓口（macOS アプリ） |

---

## 1. 初回だけの準備（マシンで 1 回だけ）

### 1-1. `daihon` とスマホ通知（任意）の確認
```bash
# daihon が入っていることを確認
daihon --version

# スマホ通知（ntfy）を使う場合：~/.zshrc に追加してテスト送信
export DAIHON_NTFY_TOPIC="your-private-topic"
daihon notify test
```

### 1-2. `Kantoku.app` の起動と初期設定確認
```bash
# ビルド済みの Kantoku を開く（開発モードで動かすなら cd ~/kantoku && npm run tauri dev）
open ~/kantoku/src-tauri/target/release/bundle/macos/Kantoku.app
```
Kantoku が開いたら、左サイドバーの **「設定」** を 1 度だけ確認します：
- **俯瞰エージェントの脳**: 既定で **`ローカル CLI`**（`claude --model opus --effort high`）になっています（Anthropic / OpenAI API キー方式に切り替えたい場合もここから設定可能）。
- **Daihon 設定**: `daihon` のパス（既定: `daihon`）、プラン完了後の自動 `daihon watch`、最大軌道修正回数を確認。

---

## 2. Phase 1：新プロダクト `xxx` の箱と「台本（シナリオ）」を作る

ここでは例として `~/projects/xxx` に新しいプロダクトを作る流れです。

### 2-1. リポジトリ作成＋Daihon 初期化（3 コマンド）
```bash
mkdir -p ~/projects/xxx && cd ~/projects/xxx
git init

# .daihon.toml と scenarios/ を作成し、.gitignore に .daihon/ を自動追記
daihon init --register agy --developer claude --watcher codex

# Claude Code / Antigravity 連携（Skill・Always-On ルール・フック）を導入
daihon init-integration claude
daihon init-integration agy
```

### 2-2. `.daihon.toml` のおすすめ設定（必要に応じて）
作成された `~/projects/xxx/.daihon.toml` を開き、必要に応じて次の 2 箇所のコメントを外しておくと 24 時間運用が安定します：

```toml
[agents]
register = "agy"
developer = "claude"
watcher = "codex"
# codex が使用上限に達したときに自動で別の独立エージェントへ切り替える
watcher_fallbacks = ["agy"]

[agents.extra_args]
claude = ["--model", "opus", "--effort", "high"]
```

> [!TIP]
> **macOS GUI アプリ（Tauri / Electron / SwiftUI 等）を作る場合**は、`[environment]` の `notes` にヘッドレス検証コマンドの方針を書いておくと、サンドボックス内の見張り役が迷いません：
> ```toml
> [environment]
> notes = "サンドボックス内では macOS GUI (.app) の直接起動ができないため、[auto] はビルド・自動テスト・ヘッドレス CLI モードで検証し、実画面の操作感は [manual] に委ねること。"
> ```

### 2-3. 一番試したい本筋シナリオ（P0）を自然言語で登録
```bash
cd ~/projects/xxx

# 本筋の大きな E2E シナリオを自然言語で登録（経過時間スピナー付き）
daihon register --priority P0 "〜したい（一番最初にドッグフーディングしたい大きな使い方）"
```
生成されたステップ・重複チェック・優先度案を確認して `y` で保存します。

### 2-4. 思いついている枝葉の条件があれば「ト書き（Togaki）」を追加
親シナリオ ID を調べなくても追加できます（どちらも親ファイルは一切壊しません）：

```bash
# 方法 A：CLI から追加（親シナリオが 1 本だけなら自動選択、複数なら番号で選択）
daihon togaki "遅延が 50ms 以内に収まること"

# 方法 B：TUI を開いて親シナリオにカーソルを合わせ `t` キーを押す（おすすめ！）
daihon tui
```

### 2-5. 形式チェック＆初期コミット
```bash
daihon validate && daihon status
git add -A && git commit -m "chore: initialize project with Daihon scenarios"
```

---

## 3. Phase 2：Kantoku でプランニング → コピペ不要の自律開発を回す

ここからは **Kantoku（macOS アプリ）** がメインの作業場になります。

### 3-1. Kantoku に `xxx` プロジェクトを登録
1. Kantoku を開く（まだ開いていなければ `open ~/kantoku/src-tauri/target/release/bundle/macos/Kantoku.app`）。
2. 左サイドバーのプロジェクト欄にある **「+」** をクリック。
3. 以下を入力して作成：
   - **プロジェクト名**: `xxx`
   - **ローカルパス**: `~/projects/xxx`（フルパス）

### 3-2. 俯瞰エージェントとプランニング（即実装せず方針を固める）
1. 左サイドバーで **「俯瞰チャット」** を開く。
2. チャット入力欄に作りたいものを自然言語で伝える（`Enter` で送信、`Shift+Enter` で改行、日本語 IME 変換中は誤送信しません）：
   > 例：`xxx` の P0 シナリオを通す最小構成を作りたい。まず技術選定と実装ステップを一緒に決めたい。
3. 俯瞰エージェントは `.daihon` / `scenarios/` の現在地も読み取ったうえで、**プラン承認カード** を返します：
   - 実装方針
   - ステップ一覧と各ステップの担当作業エージェント（`claude` / `codex` / `agy`）＋選定理由
   - 完了後に実行する検証コマンド一覧
4. 気になる点があればチャットでやり取りして方針を調整します（承認するまでコードは書き換えられません）。

### 3-3. 承認して自律開発スタート（放置 OK）
1. プラン承認カードの **「承認して自律開発を開始」** ボタンをクリック。
2. 以降のサイクルは **コピペ仲介なしで自動進行** します：
   - ステップ 1 の作業エージェントを実行 → 完了を自動検知 → 俯瞰エージェントが要約・記憶してステップ 2 へ自動継続
   - 途中で作業エージェントが計画外ファイルを触ったり停滞したり、Daihon が `[DRIFT]` を出したら、俯瞰エージェントが **自動で軌道修正指示** を出して再試行
   - チャット画面の上部には静かなステータスバーだけが出て、生ログは 1 行に折りたたまれるため視界が汚れません
3. 全ステップ終了後、俯瞰エージェントが検証コマンドを実実行し、**完了レポートカード**（概要・実行確認済みの起動コマンド・具体的な使い方）を返します。

---

## 4. Phase 3：進行中の見守り・可視化・追加要件の投入

開発中いつでも以下の 2 つを行き来できます。

### 4-1. Kantoku 画面で見る
- **「Daihon＆作業状況」**: シナリオ→ト書きツリー、各チェックの `[x]`/`[!]`/`[ ]`、`[DRIFT]` バナー、直近の `worker_runs`（担当エージェント・終了コード・変更ファイル・時間）、**「今すぐ daihon watch」** ボタン。
- **「コンテキストグラフ」**: `Project` / `Decision` / `Term` / `DaihonScenario` の 4 種別ノードと関連エッジを可視化。ズーム・パン・種別／プロジェクトフィルタ・キーワード検索・ノード選択からの隣接ハイライト＆クリックでのホップ移動ができます。

### 4-2. ターミナルの `daihon` で見る・裏見張りデーモンを回す
```bash
cd ~/projects/xxx

# TUI でシナリオ・ト書き・進捗を一覧＆操作
daihon tui

# コミット時の裏見張りフックを入れる（任意）
daihon hook install

# コミットしない長時間開発でも 15 分おきに裏見張りする（変更なし時は自動スキップ）
daihon watch --interval 15m --background
daihon watch --daemon-status   # 稼働確認
daihon watch --stop            # 停止

# CLI から直接「今止まっているステップ」を直したいとき
daihon watch --dry-run-notify  # 独立見張り役で現在地を計測
daihon fix --plan-only         # 不足機能タスクの起票だけ確認
daihon fix                     # 承認 → claude で実装 → codex で再見張り
```

---

## 5. Phase 4：全自動チェック通過 → 実機ドッグフーディング → 完了！

1. P0 シナリオの `[auto]` 項目がすべて通ると：
   - 状態が **`[WAIT]` (`ready_for_manual`)** になり、スマホ（`ntfy`）に通知が届きます（途中ステップや失敗時は鳴りません）。
   - この瞬間に、親にぶら下がっていた **ト書き（Togaki）の `[親待]` が自動解除** され、ト書きの見張り・開発が動き始めます。
2. Kantoku の **完了レポートカード** に表示された起動コマンドをワンクリックコピーして実機で試します。
3. 実機で OK だったら、**`daihon tui` からそのまま手動チェックを完了** させます：
   ```bash
   cd ~/projects/xxx && daihon tui
   ```
   - 対象シナリオを選んで **`m`** キー（未確認の `[manual]` 項目へ即ジャンプ）
   - **`j` / `k`** で項目を選び、**`Space`**（または **`x`**）で `[x]` 通過に切り替え！（NG なら `!`、戻すなら `u`）
   - （CLI で付けたい場合: `daihon check <scenario-id> <check-id> --pass`）
4. 全 `[manual]` 項目が `[x]` になるとシナリオが **`[PASS]`** になります。

---

## 6. Phase 5：2 つ目のプロダクト `yyy` を作るときのプロジェクト横断記憶＆Q&A

`xxx` で交わした対話・設計判断・用語は Kantoku のローカル SQLite（`~/Library/Application Support/com.kantoku.desktop/kantoku.db`）に永続化されています。

1. `yyy` プロジェクトを作成・選択して作業している最中でも、そのまま **「俯瞰チャット」** に聞けます：
   - 「`xxx` プロジェクトの `〇〇` ってどういう意味だっけ？」
   - 「`xxx` でデータベース選定どう決めたっけ？」
2. Kantoku は **いま作業中の `yyy` のプランや文脈を汚さずに**、全プロジェクト横断検索を実行し、**意味・出典プロジェクト・決定の背景** を折りたたみ出典カード付きで回答します（記録がないことは捏造せず「見つからない」と返答）。
3. **「記憶＆用語」** 画面から、重要な用語や設計判断（ADR）を手動で追記・検索することもできます。

---

## 7. クイックチートシート

### よく使う Daihon コマンド
| やりたいこと | コマンド |
| :--- | :--- |
| 新規プロジェクト初期化 | `daihon init --register agy --developer claude --watcher codex` |
| エージェント連携導入 | `daihon init-integration claude` / `daihon init-integration agy` |
| 本筋シナリオ登録 | `daihon register --priority P0 "自然言語の要望"` |
| ト書き（枝葉条件）追加 | `daihon togaki "追加条件"`（または TUI で `t`） |
| 現在の進捗を一覧表示 | `daihon status` / `daihon tui` |
| 独立エージェントで見張り実行 | `daihon watch`（通知なしなら `--dry-run-notify`） |
| 停止ステップを修正ループ | `daihon fix --plan-only` / `daihon fix` |
| 形式チェック | `daihon validate` |

### `daihon tui` キーバインド早見表
| 画面 | キー | 操作 |
| :--- | :--- | :--- |
| **一覧ペイン** | `j` / `k`（`↑` / `↓`） | シナリオ／ト書き選択 |
| | `0` / `1` / `2` / `3` | 選択項目の優先度を `P0`〜`P3` へ即変更・並び替え |
| | `t` | 選択シナリオ（またはその親）へト書き追加モーダル |
| | `n` | 新規本筋シナリオ追加モーダル |
| | `m` | 詳細ペインの未確認 `[manual]` チェックへ即ジャンプ |
| | `Tab` / `r` / `q` | ペイン切替 / 再読込 / 終了 |
| **詳細ペイン** | `j` / `k`（`↑` / `↓`） | チェック項目の選択移動（`▸` カーソル） |
| | `Space` / `x` | 選択チェックの通過 `[x]` ↔ 未検証 `[ ]` 切替 |
| | `!` / `u` | 失敗 `[!]` / 未検証 `[ ]` に変更 |
| | `J` / `K`（`PgDn`/`PgUp`） | 詳細テキストを自由スクロール |

### トラブル時の確認先
- **今一番直す場所**: `<repo>/.daihon/NEXT_TASK.md`
- **見張り実行ログ**: `<repo>/.daihon/runs/*.json`
- **レート制限等で見張りが中断した記録**: `<repo>/.daihon/aborts/*.json`（`status` と TUI に `[中断]` と表示されます）
- **Kantoku の永続 DB**: `~/Library/Application Support/com.kantoku.desktop/kantoku.db`（テスト時は `KANTOKU_DB_PATH` で分離可能）
