# Daihon × Kantoku 開発ワークフロー完全ガイド（Kantoku 1 窓口版）

「**`xxx` という新しいプロダクトをゼロから 1 本作って試す**」ための最短・迷わない手順書です。  
**ユーザーは Kantoku に 1 回話してプランを承認するだけ**。裏側で Daihon の初期化（`.daihon.toml` / `.gitignore`）とシナリオ・ト書き登録（`scenarios/*.md`）まで自動完結するため、`daihon register` との二重入力は不要です。

---

## 0. 全体像（役割分担）

```mermaid
flowchart LR
    U["ユーザー"] -->|"1. 要望・プラン承認 (1回話すだけ)"| K["Kantoku (俯瞰エージェント / macOSアプリ)"]
    K -->|"2. 承認時に裏で自動 init & 台本登録"| D["Daihon (scenarios/*.md / .daihon)"]
    K -->|"3. タスク自動委譲 & コピペ不要継続"| W["作業エージェント (claude / codex / agy)"]
    W -->|"4. コード実装"| R["対象リポジトリ (~/projects/xxx)"]
    D -->|"5. 別エージェント見張り / [DRIFT] 検知"| K
    K -->|"6. 逸脱時に自動軌道修正"| W
    D -->|"7. 全ステップ通過時のみ通知"| P["スマホ (ntfy)"]
    K -->|"8. 使い方付き完了レポート"| U
```

- **Kantoku（監督）**: 唯一の対話窓口。プランニング・作業エージェント委譲＆自律継続・**Daihon 自動初期化＆台本登録**・軌道修正・プロジェクト横断の記憶＆コンテキストグラフを担当。
- **Daihon（台本）**: 独立して動くシナリオ管理・検証ハーネス。Kantoku から自動生成された `scenarios/*.md` をそのまま `daihon tui` / `daihon watch` / `daihon fix` で扱える。

---

## 1. 初回だけの準備（マシンで 1 回だけ）

### 1-1. `daihon` とスマホ通知（任意）の確認
```bash
daihon --version

# スマホ通知（ntfy）を使う場合：~/.zshrc に追加して疎通テスト
export DAIHON_NTFY_TOPIC="your-private-topic"
daihon notify test
```

### 1-2. `Kantoku.app` の起動と設定確認
```bash
open ~/kantoku/target/release/bundle/macos/Kantoku.app
```
左サイドバー **「設定」** を 1 度だけ確認します（既定のままでも動きます）：
- **俯瞰エージェントの脳**: `ローカル CLI`（既定: `claude --model opus --effort high`）※ Anthropic / OpenAI API キー方式も選択可
- **Daihon 設定**:
  - **プラン承認時に Daihon を自動初期化・台本へ自動登録する**: **ON（既定）**
  - **プラン完了後に `daihon watch` を自動実行する**: 必要に応じて ON

---

## 2. Step 1：新プロダクト `xxx` の空リポジトリを作る（2 コマンドだけ）

```bash
mkdir -p ~/projects/xxx && cd ~/projects/xxx
git init
```

**これだけです！**（`daihon init` も `daihon register` も事前に打つ必要はありません）

> [!TIP]
> もし **Claude Code や Antigravity を別ターミナルからも直接触る予定** があるなら、お好みで連携フックだけ入れておいても OK です（Kantoku だけで回すなら不要）：
> ```bash
> daihon init-integration claude
> daihon init-integration agy
> ```

---

## 3. Step 2：Kantoku に `xxx` を登録 → 1 回話して承認するだけ！

### 3-1. プロジェクトを登録
1. Kantoku の左サイドバー・プロジェクト欄の **「+」** をクリック。
2. 以下を入力して作成：
   - **プロジェクト名**: `xxx`
   - **ローカルパス**: `~/projects/xxx`（フルパス）

### 3-2. 俯瞰エージェントとプランニング
1. **「俯瞰チャット」** で作りたいものを自然言語で伝える（`Enter` 送信 / `Shift+Enter` 改行 / 日本語 IME 変換中は誤送信なし）：
   > 例：「名前を渡すと挨拶を返す CLI ツール `xxx` を作りたい。まず方針とステップを決めよう」
2. 即実装せず、**プラン承認カード** が返ってきます：
   - 実装方針・ステップ一覧・各ステップの担当エージェント（`claude` / `codex` / `agy`）と選定理由・検証コマンド
   - カード下部に **`承認すると Daihon 台本へ自動登録されます（daihon register 不要）`** と表示されます
3. チャットで方針を微調整し、納得したら **「承認して自律開発を開始」** をクリック！

### 3-3. 承認後に裏で自動実行されること（放置 OK）
1. **Daihon 自動初期化**: `~/projects/xxx` に `.daihon.toml`・`scenarios/` が無ければ自動で作成し、`.gitignore` に `.daihon/` を重複なく追記（既存設定は上書きしません）。
2. **台本自動登録**:
   - **1 本目のプラン** → 本筋シナリオ（`P0`）として `scenarios/01-<id>.md` を生成し、`daihon validate` で形式保証。
   - **2 本目以降の追加要望プラン** → 既存ファイルを 1 バイトも壊さず、自動的に **ト書き（`kind: togaki`, `P1`）** として `scenarios/02-<id>.md` をぶら下げます。
   - チャットに折りたたまれたログ「`Daihon 台本へ自動登録しました`」が出て、カードが **`Daihon 連携済み: <id>`** に切り替わります。
3. **コピペ不要の自律継続＆軌道修正**:
   - ステップごとに適切な作業エージェント（`claude` / `codex` / `agy`）へ自動委譲し、結果を要約して次ステップへ自動継続。
   - 計画外ファイル変更・エラー停滞・Daihon の `[DRIFT]` 警告を検知したら、自動で軌道修正指示を出して再試行。
4. **検証＆完了レポート**:
   - 全ステップ完了後に検証コマンドを実実行し、**完了レポートカード**（概要・実行確認済みの起動コマンド・具体的な使い方）が届きます。

---

## 4. Step 3：進捗・グラフ・追加要件の確認（Kantoku でも `daihon tui` でも OK）

### 4-1. Kantoku の画面で俯瞰する
- **「Daihon＆作業状況」**: 自動登録されたシナリオ→ト書きツリー、各チェックの `[x]`/`[!]`/`[ ]`、`[DRIFT]` 警告、作業エージェント履歴（`worker_runs`）、**「今すぐ daihon watch」** ボタン。
- **「コンテキストグラフ」**: `Project` / `Decision` / `Term` / `DaihonScenario` の 4 種別ノードと関連エッジをズーム・パン・フィルタ・検索・隣接強調＆クリックでのホップ移動で探索。

### 4-2. ターミナルの `daihon tui` を横に開いて見る・手動チェックする
Kantoku が作った `scenarios/*.md` は純粋な Daihon 形式なので、そのまま `daihon` の全機能が使えます：

```bash
cd ~/projects/xxx

# TUI で一覧・優先度変更・ト書き追加・手動チェック消化
daihon tui

# 見張りを今すぐ 1 回（台本を daihon-core で読み、[auto] のチェックを 3 段で確かめて state/ に記録）
kantoku watch --root . --once
kantoku watch --root . --once --no-model --json   # モデルを呼ばず、スクリプトの再実行だけ

# 長時間開発の裏見張り（任意）：Kantoku のデーモン 1 本が引き受けます
kantoku daemon start                       # アプリの「デーモン実行」と同じ 1 本のデーモン
kantoku watch --root . --interval 15m      # 定期の見張りをデーモンに登録（1m 以上。--no-model も可）
kantoku status --root .                    # 見張りの状況
kantoku watch --root . --stop              # 停止
```

> `kantoku` は画面なしの CLI です（`cargo install --path crates/kantoku-cli`）。アプリがなくても、Ubuntu などコードのある機械で同じように動きます。旧来の `daihon watch --background` の常駐は、この Kantoku のデーモンに一本化していきます。
>
> 見張りの 3 段構え: (1) `state/scripts/<シナリオ>/<チェック>.sh` の再実行（モデルなし。0 = 通った、77 = この環境では実行できない、それ以外 = 落ちた）、(2) 判定モデル（`.kantoku/judge.toml`）、(3) 強いモデル（初回・古いスクリプト・判定が弱いとき・失敗の診断だけ。`KANTOKU_STRONG_MODEL=claude|codex|agy|none`）。強いモデルが残したスクリプトは Kantoku が走らせてから `by: script` で記録します。作業エージェントは台本（中身も `state/` も）を変えられず、変えたパーツは統合されません。旧来の `daihon watch` は `kantoku watch --runner daihon-cli` で呼べます。

### 4-3. 追加条件（ト書き）を後から足したいとき
どちらから足しても OK です（両方同じ `scenarios/` に統一されます）：
- **Kantoku から（おすすめ・実装まで一貫）**: 俯瞰チャットで「遅延を 50ms 以内にしたい」等と伝えてプラン承認 → 自動でト書き登録＋そのまま実装！
- **Daihon TUI から（先に要件だけメモしたいとき）**: `daihon tui` で親シナリオにカーソルを合わせて **`t`** キー → 自然言語で入力！

---

## 5. Step 4：完成確認 → 実機ドッグフーディング → 手動チェック完了

1. Kantoku の **完了レポートカード** の起動コマンドをワンクリックコピーして実機で試す。
2. 実機で問題なければ、`cd ~/projects/xxx && daihon tui` を開く：
   - 対象シナリオを選んで **`m`** キー（未確認 `[manual]` チェックへ即ジャンプ）
   - **`j` / `k`** で項目移動 → **`Space` / `x`** で `[x]` に切り替え（NG なら `!`、戻すなら `u`）
3. 全項目が通ると `[PASS]` になり、`DAIHON_NTFY_TOPIC` 設定済みならスマホに完了通知が届きます。

---

## 6. Step 5：別プロダクト `yyy` を作るときの横断記憶＆Q&A

`xxx` での対話・設計決定・用語は Kantoku の SQLite（`~/Library/Application Support/com.kantoku.desktop/kantoku.db`）に永続化されています。

1. `yyy` を作成・選択して作業している最中でも、**「俯瞰チャット」** でそのまま質問できます：
   - 「`xxx` プロジェクトの `〇〇` ってどういう意味だっけ？」
   - 「`xxx` で DB 選定どう決めたっけ？」
2. いま作業中の `yyy` のプランや文脈を汚さず、**意味・出典プロジェクト・背景文脈** を出典カード付きで回答します（未記録のことは捏造せず「見つからない」と返答）。
3. **「記憶＆用語」** 画面から設計判断（ADR）や用語を手動追記・横断検索することもできます。

---

## 7. （参考）Daihon を単体で使いたい場合

Kantoku を使わずターミナル（Claude Code / Codex / Antigravity）だけで開発するときは、従来どおり Daihon 単体で完結します：

```bash
cd ~/projects/my-cli
daihon init --register agy --developer claude --watcher codex
daihon init-integration claude
daihon register --priority P0 "一番試したい使い方"
daihon togaki "あとから足したい条件"
daihon tui        # 状況確認・優先度変更・ト書き追加・手動チェック
daihon watch      # 独立エージェントで見張り実行
daihon fix        # 停止ステップからタスク起票 → 開発役 → 再見張り
```

---

## 8. クイックチートシート

### `daihon tui` キーバインド早見表
| ペイン | キー | 操作 |
| :--- | :--- | :--- |
| **一覧** | `j` / `k`（`↑` / `↓`） | シナリオ／ト書き選択 |
| | `0`〜`3` | 優先度を `P0`〜`P3` へ即変更・並び替え |
| | `m` | 詳細ペインの未確認 `[manual]` 項目へ即ジャンプ |
| | `t` / `n` | ト書き追加 / 新規シナリオ追加モーダル |
| | `Tab` / `r` / `q` | ペイン切替 / 再読込 / 終了 |
| **詳細** | `j` / `k`（`↑` / `↓`） | チェック項目選択（`▸` カーソル） |
| | `Space` / `x` / `!` / `u` | 通過切替 / 失敗 / 未検証に戻す |
| | `J` / `K`（`PgDn` / `PgUp`） | 自由スクロール |

### トラブル時の確認先
- **今一番直す場所**: `<repo>/.daihon/NEXT_TASK.md`
- **見張り実行ログ**: `<repo>/.daihon/runs/*.json`
- **レート制限等の中断ログ**: `<repo>/.daihon/aborts/*.json`（`status` / TUI に `[中断]` 表示）
- **Kantoku DB**: `~/Library/Application Support/com.kantoku.desktop/kantoku.db`（テスト分離は `KANTOKU_DB_PATH`）
- **Kantoku デーモン**: `kantoku daemon status`（ログは `~/Library/Application Support/com.kantoku.desktop/state/kantokud.log`、状態フォルダは `KANTOKU_STATE_DIR` で変更可）
- **Kantoku の見張りの状態**: `kantoku status --root <repo>`（中身は `<repo>/.kantoku/watch/`。各回の結果は `watch/runs/*.json`、判定ログは `.kantoku/judge/log.jsonl`、チェックの結果と根拠は台本の `state/scenarios/<id>.json`）
- **`.daihon.toml` のおすすめ追加設定（任意）**:
  - `watcher_fallbacks = ["agy"]`（見張り役が上限到達したときの自動フォールバック）
  - `[agents.extra_args] claude = ["--model", "opus", "--effort", "high"]`
  - GUI アプリ時は `[environment] notes` にヘッドレス検証方針を記載
