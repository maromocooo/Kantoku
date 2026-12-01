# Daihon × Kantoku 開発ワークフロー完全ガイド（Kantoku 1 窓口版）

新しいプロダクト `xxx` を 1 本作って試すまでの手順です。流れは 3 つだけです。

1. **`sakka` で台本を書く**（ペルソナ・シナリオ・要件・手順。台本の中身を書くのは Sakka だけ）
2. **`kantoku` が開発を動かし、見張る**（アプリ・CLI・デーモン。チェックの結果と根拠を台本の `state/` に書くのは Kantoku だけ）
3. **`daihon status` で進み具合を見る**（人が実機で確かめた結果は `daihon check` かアプリのボタンで記録する）

Kantoku は台本を Daihon の共通クレート `daihon-core` で直接読み書きします。**`daihon` コマンドは Kantoku の動作には要りません**（PATH に無くても、アプリ・CLI・デーモンのすべてが動きます）。`daihon` コマンドは、人が進み具合を見たり、形式を確かめたり、実機の確認を記録したりするときに使います。

---

## 0. 全体像（役割分担）

```mermaid
flowchart LR
    U["ユーザー"] -->|"1. 対話で台本を書く"| S["Sakka（sakka write）"]
    S -->|"中身: spec・ペルソナ・シナリオ"| D["台本 daihon/"]
    U -->|"2. 要望・プラン承認"| K["Kantoku（アプリ / kantoku CLI / デーモン）"]
    K -->|"3. タスクを任せる"| W["作業エージェント（claude / codex / agy）"]
    W -->|"4. コードを書く"| R["対象リポジトリ"]
    K -->|"5. 見張り: スクリプト → 判定 → 強いモデル"| D
    U -->|"6. daihon status / 実機の確認"| D
```

| 役 | やること | 台本に書くもの |
| --- | --- | --- |
| Sakka | 対話で台本を書く・直す・相談する | 中身（`spec.md`・`personas/`・`scenarios.md`・`scenarios/`） |
| Kantoku | プラン・作業エージェントへの委譲・見張り・修正ループ・通し稽古・知らせ | 状態（`state/` のチェックの結果と根拠） |
| Daihon | 台本の形式と進み具合（`daihon-core` と `daihon` コマンド） | 人の確認（`daihon check` は `by: human`） |
| 作業エージェント・Yakusha | コードを書く・ペルソナとして試す | 書かない |

---

## 1. 初回だけの準備

### 1-1. Kantoku を入れる
```bash
cd ~/kantoku
npm install
npm run tauri build -- --bundles app       # target/release/bundle/macos/Kantoku.app
cargo install --path crates/kantoku-cli    # 画面なしの kantoku コマンド
```

### 1-2. Sakka を入れる
Sakka の README の手順で `sakka` を入れ、対象リポジトリでエージェントにスキルを入れます。
```bash
sakka install --target claude   # Claude Code（codex・agy も選べる）
```

### 1-3. 見張りの強いモデル
見張りの 3 段目（初めて確かめるチェック、古くなったスクリプトの作り直し、判定が迷ったとき）はエージェントの CLI を使います。
```bash
export KANTOKU_STRONG_MODEL=claude   # claude（既定）・codex・agy・none
```
`none` か `kantoku watch --no-model` なら、モデルを一切呼ばずにスクリプトの再実行だけで確かめます。

### 1-4. アプリの設定（既定のままでも動きます）
- **俯瞰エージェントの脳**: ローカル CLI（既定）か API キー
- **Daihon**: 「プラン承認時に Daihon を自動初期化・台本へ自動登録する」（v1 の台本と台本の無いリポジトリだけ。v2 の台本には足さず、合うシナリオがあれば紐づけるだけ）、「自律実行の完了後に見張りを自動で走らせる」
- **通知（ntfy）**: 1 つのトピックで、俯瞰エージェントの質問・パーツのレビュー待ち・見張りでシナリオが通ったことをスマホに知らせる

---

## 2. 台本を書く（`sakka`）

```bash
mkdir -p ~/projects/xxx && cd ~/projects/xxx && git init
sakka write --root .            # 対話で daihon/ を作る（台本があれば追加・変更）
sakka summary                   # 今回足した・変えたシナリオ
daihon validate                 # 形式チェック（daihon が無ければ sakka validate）
git add daihon && git commit -m "台本を書く"
```

あとから 1 行だけ足すなら `sakka add "<要望>"`、先行調査の結果や発見を踏まえて相談するなら `sakka consult --spike <id>`／`sakka consult --finding <id>` です。

---

## 3. Kantoku で動かす（アプリ）

1. 左のプロジェクト欄の **「+」** で、名前とローカルパス（`~/projects/xxx` のフルパス）を登録します。
2. **俯瞰チャット** で作りたいものを伝えます。決めるべき分かれ道があれば先に質問が来て、なければプランの承認カードが出ます。
3. 承認すると、パーツごとに作業エージェントへ任せ、検証し、統合します。統合しただけでは「できること」は「検証待ち」のままで、見張りが確かめて初めて「通った」になります（Daihon が正本）。
4. **「Daihon＆作業状況」** の画面で進み具合を見ます。
   - **今すぐ見張りを走らせる**: CLI・デーモンと同じ見張り（`daihon-core` で台本を読み、3 段で確かめて `state/` に記録）をアプリの中で 1 回走らせます。結果はチェックごとに出ます。
   - 未検証・更新済みのシナリオがあると、プロジェクトを開いたときに裏で自動で見張ります（前回からコードが変わっていなければ飛ばします）。
   - v2 の台本では、シナリオの 1 行・優先度・ペルソナ・チェックの進み具合・チェックごとの根拠（誰が何を根拠に付けたか）・依存待ち・見送り（理由つき）が出ます。
   - `[manual]` のチェックには **確認OK／NG** のボタンが出ます。押すと `by: human` で台本に記録されます（`daihon check` と同じ）。

---

## 4. 見張る（画面なしの CLI・デーモン）

```bash
kantoku watch --root ~/projects/xxx --once            # 1 回だけ
kantoku watch --root ~/projects/xxx --once --no-model # モデルを呼ばない
kantoku watch --root ~/projects/xxx --interval 15m    # 定期（デーモンが動いていれば引き受ける）
kantoku watch --root ~/projects/xxx --stop
kantoku status --root ~/projects/xxx
kantoku daemon start                                   # プランの実行と定期の見張りを 1 本で
```

- 見張りの状態は `<repo>/.kantoku/`（Git には入らない）、チェックの結果と根拠は台本の `state/` です。
- アプリの見張りも同じ仕組みなので、`kantoku status` で「アプリ」が走らせた回も見えます。

---

## 5. 進み具合を見る・人が確かめる・直す

```bash
daihon status                                     # 一覧・止まっている所・依存待ち
kantoku manual --root .                           # 人の確認が要るチェック（操作と期待つき）
daihon check <シナリオ> <チェック> --pass          # 実機で確かめた結果を記録（アプリのボタンでもよい）
kantoku fix --root . --scenario <シナリオ>         # 落ちたチェックから起票 → 作業エージェント → 見張り直し
kantoku rehearse --root . <シナリオ>               # Yakusha がペルソナとして目的まで辿り着けるか試す
kantoku spike list                                 # 先行調査の問い・期限・結果
```

見張りや通し稽古で見つかった「発見」は `state/findings/` に置かれます。台本に反映するかどうかは `sakka consult --finding <id>` で決めます。

---

## 6. 前の流れからの読み替え

Daihon は「形式と進み具合」に絞られ、次のコマンドはなくなりました（打つと案内が出て終了コード 2）。

| 前 | 今 |
| --- | --- |
| `daihon watch` | `kantoku watch`、アプリの「今すぐ見張りを走らせる」 |
| `daihon watch --interval`・`daihon hook install` | `kantoku watch --interval 15m`（デーモンが引き受ける） |
| `daihon fix` | `kantoku fix` |
| `daihon register`・`daihon togaki` | `sakka add`、`sakka write` |
| `daihon notify` | Kantoku の設定の通知（ntfy） |

残っている `daihon` コマンドは `validate`・`status`・`context`・`check`・`approve`・`diff`・`spec`・`migrate`・`init` です。v1 の台本（`scenarios/*.md`）は Kantoku がそのまま読めます。v2 に移すときは `daihon migrate` を使います。

---

## 7. うまくいかないとき

| 症状 | 見る所 |
| --- | --- |
| 見張りが「台本が見つかりません」 | `daihon/spec.md`（v2）か `scenarios/*.md`（v1）があるか、`.daihon.toml` の `script_dir` |
| チェックが `needs_model` のまま | `KANTOKU_STRONG_MODEL` が `none` になっていないか、`--no-model` を付けていないか |
| チェックが「この環境では実行できない」 | 再実行用スクリプトが終了コード 77 を返している（必要なコマンドが PATH に無いなど） |
| 見張りが走らない・飛ばされる | `kantoku status --root .`（前回からのコード変更・別の見張りが実行中か）、アプリの「実行ログ」 |
| 台本の形式エラー | `daihon validate`（または `sakka validate`） |
