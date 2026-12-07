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

[![CI](https://github.com/maromocooo/Kantoku/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/maromocooo/Kantoku/actions/workflows/ci.yml)

**Kantoku（監督）** は、1 体の**俯瞰エージェント**を唯一の対話窓口として自律開発を進める macOS デスクトップアプリ（Tauri v2 + React）です。

「こういうものが欲しい」と自然言語で伝えるだけで、曖昧な仕様や重要な設計分岐があれば先に選択肢付きでヒアリングし、方針・前提・ステップを含むプランを提案します。承認後はシナリオを独立した**パーツ**に自動分解し、`git worktree` で隔離しながら複数の作業エージェント（`claude` / `codex` / `agy`）へ並列で振り分け、単体テスト・（任意の）パーツ確認・自動統合・[Daihon](https://github.com/maromocooo/Daihon) によるシナリオ検証を経て、動作確認済みの手順付き完了報告まで届けます。

対話・設計判断・用語はローカル SQLite に永続化されるため、「〇〇プロジェクトの△△ってどういう意味だっけ？」とプロジェクトを横断して出典付きで質問することもできます。

Kantoku は [Gekidan](https://github.com/maromocooo/Gekidan) エコシステムの一部です。[Daihon](https://github.com/maromocooo/Daihon) が台本の形式を決め、[Sakka](https://github.com/maromocooo/Sakka) が対話で台本を書き、Kantoku が開発を動かして見張り、Yakusha（Kantoku の見張り役のモード）がペルソナとして使ってみます。

**動く環境：** デスクトップのアプリは macOS のみで、見張りと CLI（`kantoku`）は Linux でも動きます。

## 主な機能

- **単一の俯瞰窓口 × 複数作業エージェント**：対話相手は俯瞰エージェント（`claude` / `codex` / `agy` CLI、Anthropic API、OpenAI API）だけ。必要に応じて対象リポジトリを読み取り専用で参照しつつ、実装・テスト・ドキュメント作成は適材適所で作業エージェントへ任せます。
- **設計前の事前ヒアリング＆前提の明示**：プラン作成前に手戻りの大きい分岐点だけ選択肢付き（おすすめ・理由・自由記述・一括スキップ対応）で確認し、回答を設計判断として自動記録します。細部の仮決めもプランカード上に「今回の前提」として明示します。
- **シナリオ自動パーツ分解＆並列開発（`git worktree`）**：シナリオを上限なしのパーツに自動分割し、依存関係（Wave）に沿って指定した最大並列数（1〜16）まで隔離ワークツリーで同時開発・パーツ単体テストを実施。パーツごとのユーザー確認（OK／修正指示）チェックポイントもオン／オフ可能です。
- **非ブロッキングな実行中質問**：作業エージェントが人の判断なしに進められないときだけ該当パーツのみを「回答待ち」で一時停止し、独立した他パーツは裏で並列開発を継続します。
- **Daihon ＆ Kantoku 統一の双方向スマホ通知（`ntfy`）**：設定画面で 1 つのトピックを設定するだけで、設計前の確認質問・パーツ確認待ち・見張りでシナリオが通ったことがスマホへ届き、通知ボタンのタップや返信メッセージからそのまま回答・承認できます。
- **Daihon 連携＆自動修正ループ**：台本（v1・v2）を Daihon の共通クレート `daihon-core` で直接読み書きし（`daihon` コマンドは要りません）、プラン後とバックグラウンドで自前の見張り（`kantoku watch` と同じもの）を走らせ、未達時の自動修正→再見張りループを回します。プラン承認時には v1 の台本へ自動登録できます（v2 の台本には足さず、合うシナリオに紐づけるだけ。シナリオは `sakka` で書きます）。
- **常駐デーモンは 1 本＆実行ログ可視化**：常駐実行を選べば、ウィンドウを閉じても自律開発が止まりません。デーモンはアプリからは `kantoku-app --daemon`、画面なしの CLI からは `kantoku daemon start`、`launchd` からも起動でき、どれも同じ 1 本のデーモンです。定期の見張りも同じデーモンが受け持ちます。稼働中の全エージェント／サブエージェント一覧と、インスタンス単位の実行ログフィルタを備えています。
- **画面なしの CLI（`kantoku`）**：アプリなしでデーモンと見張りを動かせます（画面のない Linux マシンでも）。[画面なしの CLI](#画面なしの-clikantoku) を参照。
- **プロジェクト横断記憶＆コンテキストグラフ**：SQLite に蓄積したプロジェクト・設計判断・用語・Daihon シナリオの繋がりをインタラクティブな SVG グラフで探索できます。

## 動作要件

- デスクトップアプリ：macOS 11+、Node.js 20+、Rust（stable、1.90 以上）、Xcode Command Line Tools
- 画面なしの CLI だけ：Rust（stable、1.89 以上）。macOS でも Linux でも可
- ローカル CLI（Finder／Dock 起動時もログインシェルの `PATH` を自動補完して探索します）：`claude`（既定の俯瞰脳・作業役）、`codex`、`agy`。`daihon` コマンドは Kantoku の動作には要りません（進み具合を見るときに `daihon status` を使います）
- または Anthropic / OpenAI の API キー（**設定**画面、または環境変数 `ANTHROPIC_API_KEY` / `OPENAI_API_KEY`）

## クイックスタート

```bash
npm install
npm run tauri dev                          # ホットリロード付き開発起動
npm run tauri build -- --bundles app       # リリース用 .app ビルド
open target/release/bundle/macos/Kantoku.app
```

**ブラウザ単体プレビュー（Tauri なし）**：`npm run dev` を起動して <http://localhost:1420> を開くと、組み込みデモデータで全画面を操作できます。URL 末尾に `#parts`・`#graph`・`#memory`・`#daihon`・`#settings` を付けると該当ビューを直接開けます。

データは `~/Library/Application Support/com.kantoku.desktop/kantoku.db` に保存されます（環境変数 `KANTOKU_DB_PATH` で変更可能）。

### ふだんとは別のデータベースでアプリを試す

ふだんのデータに触らずにアプリを試すときは、`KANTOKU_DB_PATH` に新しいファイルの場所を指定して起動します（絶対パスで指定します。フォルダがなければ作られます）。

```bash
KANTOKU_DB_PATH="$HOME/kantoku-try/kantoku.db" npm run tauri dev
# ビルドしたアプリの場合（`open` では環境変数が渡らないので、中の実行ファイルを直接起動します）:
KANTOKU_DB_PATH="$HOME/kantoku-try/kantoku.db" target/release/bundle/macos/Kantoku.app/Contents/MacOS/kantoku-app
```

`KANTOKU_DB_PATH` を指定して起動したアプリは、ふだんのデータベース（`~/Library/Application Support/com.kantoku.desktop/kantoku.db`）には触りません。開きも書き換えもしないので、更新日時も変わりません。新しいデータベースと `state/` フォルダ（デーモンの状態やログ）は、指定した場所の隣に作られます。試し終わったらそのフォルダごと消してかまいません。試している間は、**設定** から `launchd` のデーモンを登録しないでください（ふだんの環境と共有されます）。

Rust 側は Cargo ワークスペースです。`crates/kantoku-core`（画面なしで動く部分すべて）、`crates/kantoku-cli`（画面なしの `kantoku` コマンド）、`src-tauri`（デスクトップアプリ。バイナリ名は `kantoku-app`）。ビルド結果はリポジトリ直下の `target/` に出ます。

> **分割前のビルドから更新する場合**：`Kantoku.app` の中のバイナリ名が `kantoku`（旧）から `kantoku-app` に変わりました。`launchd` のデーモンを登録していた場合は、**設定** から（または `kantoku daemon install` で）一度登録し直してください。

### ウィンドウなしでの疎通確認

```bash
target/release/bundle/macos/Kantoku.app/Contents/MacOS/kantoku-app \
  --headless-chat --project demo --db /tmp/kantoku-check.db "挨拶 CLI が欲しい"
# .app を作らずに試す場合: cargo run -p kantoku-app -- --headless-chat ...
```

GUI と同じ `AppState` を通して 1 ターン実行し、俯瞰エージェントの応答とプランを JSON で出力します（既定は `--provider deterministic` のためログイン不要）。

## 画面なしの CLI（`kantoku`）

`crates/kantoku-cli` が `kantoku` コマンドを作ります。依存は `kantoku-core` だけで Tauri を含まないので、Linux でもビルドできます。

```bash
cargo install --path crates/kantoku-cli        # または: cargo build -p kantoku-cli --release

# 常駐デーモン（プランの自律実行と定期の見張り）
kantoku daemon start | stop | status [--json]   # バックグラウンドで起動。status は停止中なら終了コード 3
kantoku daemon run                              # 前面で実行（launchd や start が実行するもの）
kantoku daemon install | uninstall              # macOS の launchd に登録／解除

# 見張り（リポジトリだけで動く。DB もアプリも不要）
kantoku watch  --root ~/projects/xxx --once [--json]        # 1 回だけ
kantoku watch  --root ~/projects/xxx --once --no-model      # スクリプトだけ。モデルを呼ばない
kantoku watch  --root ~/projects/xxx --once --no-model --ignore-dependencies # 依存（after:）が満たされていないシナリオも確かめる（1 回だけの見張りで）
kantoku watch  --once --scenario <id> --no-model --no-record # 再実行だけ。記録は変えない（開発役向け）
kantoku watch  --root ~/projects/xxx --interval 15m         # 定期的に（1m 以上）
kantoku watch  --root ~/projects/xxx --stop
kantoku status --root ~/projects/xxx [--json]

# この実行ファイルを作ったときの情報と、いまのソースと同じか
kantoku build-info [--json]
```

- デーモンの DB と状態フォルダは `--db` / `--state-dir`、なければ `KANTOKU_DB_PATH` / `KANTOKU_STATE_DIR`、なければアプリと同じ場所です。macOS では CLI とアプリが同じ 1 本のデーモンを使います。Linux の既定の DB は `$XDG_DATA_HOME/kantoku/kantoku.db` です。
- `kantoku watch` の状態は `<リポジトリ>/.kantoku/` に置きます（このフォルダは自分自身を Git の対象外にします）。前回の見張りからコードが変わっていなければ飛ばし（`--force` で実行）、同じリポジトリで見張りを二重に走らせません。`--interval` のとき、デーモンが動いていればデーモンが定期の見張りを引き受けます。動いていなければ前面でループします（`--foreground` で強制）。
- 見張りは、リポジトリの台本（v2 の `daihon/`、または v1 の `scenarios/`）を Daihon の共通クレート `daihon-core` で読み、着手できるシナリオ（依存が満たされている・見送りでない・詳細がある）の `[auto]` のチェックを 3 段で確かめます。(1) モデルなしで `state/scripts/<シナリオ>/<チェック>.sh` を再実行（終了コード 0 は通った、77 はこの環境では実行できない、それ以外は落ちた）。(2) 判定モデル（`kantoku-judge`。設定は `<リポジトリ>/.kantoku/judge.toml`、既定はモデルを使わない決め打ち）。(3) 強いモデル（エージェント CLI。`KANTOKU_STRONG_MODEL=claude|codex|agy|none|cmd:<コマンド>`）は、初回・古くなったスクリプト・判定が弱いとき・失敗の診断だけ。強いモデルが残した再実行用スクリプトを Kantoku 自身が走らせてから記録します。結果は根拠つき（`by: script`・`judge`・`model`）で台本の `state/` に書きます。見張りが書くのはそれと `.kantoku/` だけです。`[manual]` のチェックは人だけが付けます。
- 見張り・先行調査（`kantoku spike run`）・通し稽古（`kantoku rehearse`）は、始めた時点の作業中のフォルダの中身（commit していない変更を含む）の写しで走ります。再実行用スクリプト・強いモデル・Yakusha は写しの中で動くので、最中に作業中のフォルダを変えてかまいません（人の確認の記録、Sakka による台本の書き換え、報告の書き込み、commit を待たなくてよく、結果も捨てられません）。結果は始めた時点の中身を確かめたもので、作業中のフォルダに書かれます（チェックの記録。最中に書かれた人の記録は消しません。再実行用スクリプト、先行調査の結果と試作の箱 `prototypes/<id>/`、通し稽古の記録とやりとり）。同じ見張りが付けた記録は、作業中のフォルダに書くたびに写しの中の同じ記録にも入るので、あとから写しの中で走るチェック（再実行用スクリプト・強いモデル）は、同じ見張りのそこまでの記録を読みます（修正ループの中の見張りも同じ。見張りを始めたあとに作業中のフォルダで起きたほかの変更は写しに入りません）。最中に定義が変わったチェックは、始めた時点の定義で記録されるので「通った」ではなく検証待ちとして出ます。見張りの最中に作業中のフォルダが変わったときは、そのこと・結果は始めた時点の中身を確かめたものであること・次の見張りで確かめ直すことを 1 行で出し、次の見張りはそれを「変わっていない」として飛ばしません。強いモデルや Yakusha が自分の写しでファイルを変えたときは、今までどおり結果を使いません（見張りはリポジトリのファイル、先行調査と通し稽古は台本ディレクトリ）。その変更は作業中のフォルダに持ち込まれません。写しを置く場所は `$TMPDIR/kantoku-snapshots/<id>/`（`KANTOKU_SNAPSHOT_DIR` があればそのフォルダ）で、隣に `<id>.json`（どのフォルダの写しか）と `<id>.lock`（使っているあいだ握る印）を置きます。git では、写しはリポジトリの `git clone --shared` に作業中のファイルを重ねたもので（サブモジュールも同じ。`target/` や `node_modules/` などの無視されたフォルダは写さずにリンクを置く）、作業中のフォルダのリポジトリには何も足しません（`git worktree list` と `git branch` は増えません）。写しは走り終えると片づきます。落ちたり止められたりした見張りの写しは、遅くとも次の見張り（または先行調査・通し稽古）で片づきます。手で片づけるときは、何も走っていないときに `$TMPDIR/kantoku-snapshots/` を消します。`KANTOKU_SNAPSHOT=off` で写しを使わずに作業中のフォルダで走らせます（以前のふるまい）。
- 今の定義の再実行用スクリプトが（新しく）落ちたときは、強いモデルが手順を踏み直し、`KANTOKU_VERIFY_CAUSE: product|script|unknown` で答えます。`script`（プロダクトは定義を満たしていて、スクリプトが定義より厳しい・古い出力の形や環境に頼っている）のときだけ書き直しを出させ、Kantoku がそれを走らせて通ったときだけスクリプトを置き換えて `passed`（`by: script`）を記録します。根拠には `x-kantoku-script-repair`、`--json` には `repair` が出ます。古いスクリプトは `.kantoku/watch/replaced-scripts/` に退避し、書き直しが落ちたら置き換えずに `failed` です。`product`・`unknown` は今までどおり診断を添えて `failed`、`--no-model` では作り直しません。
- 甘くしすぎないよう、プロンプトで「期待に書かれたことは全部確かめ、書かれていないことは確かめない」と指示し、作り直しは 1 回の見張りで 1 度まで、同じ定義のままなら続く 2 回の見張りでは作り直しません（作り直さずに `failed` とし、詰まりの知らせを出す。回数と記録は `.kantoku/watch/repairs.json`）。`kantoku fix` の中の見張りでも同じで、試行ごとに `repaired_scripts` が出ます。
- `--no-model` はモデルを一切呼ばず、モデルが要るチェックは状態を変えずに `needs_model` と報告します。`--json` は、チェックごとの結果（`passed`・`failed`・`skipped`・`needs_model`・`stale_script`・`kept`）、`model_calls`、コードが変わっておらず飛ばしたときの `skipped_run: true` を出します（v2 の `state/` と `.kantoku/` の変化は数えず、台本の中身の書き換えは数えます）。
- `--scenario <id>` で名指しした 1 回だけの見張りが、依存が満たされていないために 1 つも確かめなかったときは、結果の行が「合格」でも「不合格」でもなく「確かめていない」で始まります（終了コードは今までどおり 0）。満たされていない依存ごとに、通っていないもの（シナリオなら通っていない自動のチェックを `<シナリオ>/<チェック>` の形で、先行調査なら `spike:<id>`）と、次の一手として、同じフォルダでそのまま打てる `kantoku watch --once --scenario <id> --ignore-dependencies` が出ます。この回は見張り終えたことにしないので、次の見張りを「変わっていない」で飛ばしません。名指ししない見張りでも、依存のせいで確かめなかったシナリオの行に同じ形で通っていないものが出ます（結果の行と終了コードは今までどおり）。
- `--no-record` は、今の定義の再実行用スクリプトだけを（`--scenario` のシナリオ、なければ全部のシナリオについて）走らせ、記録を一切変えません。モデルを呼ばず、台本ディレクトリ（中身も `state/` も）にも `.kantoku/` にも書かず、見張りのロックも取らないので、`kantoku fix` の開発役が「終わった」と言う前に走らせても修正ループは止まりません。チェックごとに、通った・落ちた（終了コードと出力の最後の行）・走らせていない（人の確認・スクリプトがない・古い・終了コード 77）が出て、最後に「記録は変えていません」と出ます。落ちたチェックがあれば終了コードは 0 になりません。`--root` を省くといまのフォルダです。
- 置く前の時間の上限: 強いモデルが書いたスクリプトは、置く前に続けて 2 回走らせ、1 回ごとにかかった時間（走らせ始めてからスクリプト本体が終わるまで）も測ります。どちらかが置く前の時間の上限（`KANTOKU_PRE_PLACE_TIMEOUT_SECS=60` か、`.kantoku/scripts.json` の `{"pre_place_timeout_secs": 60}` で設定。既定 60 秒）を超えたら置かず、2 回の時間と上限と裏で動かしたものの決まりを添えて、同じ見張りの中で強いモデルに書き直させます。この書き直しも、検査・続けて 2 回の確かめと合わせて 2 回までに数えます（使い切ったら置かず、通ったにせず、詰まりとして知らせます）。
- 1 個ごとの時間の上限: 再実行用スクリプトは、どの走らせ方（新しいスクリプトの確かめ、見張りの再実行、`--no-record`）でも、1 個ごとの時間の上限（`KANTOKU_SCRIPT_TIMEOUT_SECS=300` か、`.kantoku/scripts.json` の `{"script_timeout_secs": 300}` で設定。既定 300 秒）を超えたら Kantoku が止め、落ちた理由を「時間切れ（上限 N 秒）」にして落とします（終了コード 124 で記録）。環境変数がファイルより優先です。スクリプトはそれぞれ自分だけのプロセスのまとまりで走らせ、本体が終わったら、まとまりに残った子プロセス（出力の口を握ったままのものも）をまとめて止めて、終わったと見なします。強いモデルへの指示には、裏で動かしたものは終わりまでに全部止めることと、時間切れの見張り番（sleep して kill する形）を中に書かないことがあります。
- 落ちた理由の行: 再実行用スクリプトが落ちたとき、見張りは出力の中から失敗らしい行（頭が `NG`・`FAIL`・`ERROR` など）を選んで落ちた理由として出します。強いモデルへの依頼文の「スクリプトの決まり」には、落ちるときは原因を `NG:` で始まる 1 行で出すこと（出したあと続けても、すぐ終わってもよい）と、通ったときは `NG:` で始まる行を出さないことがあり（初回の検証・作り直し・切り分けのどの依頼文にも）、新しく書かれるスクリプトでは落ちた理由が原因の 1 行になります。既にあるスクリプトは書き直しません。
- 本物のモデル（エージェントの CLI やモデルの API）を呼ぶ再実行用スクリプトには、先頭近く（10 行以内）に `# kantoku: real-model` の 1 行の印を付けます。印のあるスクリプトは、本物のモデルを 2 回呼ばないよう、置く前に続けて 2 回ではなく 1 回だけ走らせ、初めて通ったときの 2 回目（下）も走らせません。強いモデルへの指示には、本物のモデルを呼ぶスクリプトにだけ印を付けることがあります。
- 初めて通ったときの 2 回目: 前回の記録が「通った」でないチェック（記録が無い・落ちた・検証待ち）で再実行用スクリプトが通ったときは、モデルを使わずにすぐもう 1 回続けて走らせ、2 回目も通ったときだけ「通った」にします（見張りの出力に「初めて通ったので、続けてもう 1 回走らせ」と出ます）。強いモデルが書いて置く前に 2 回通った直後は、さらにもう 1 回は走らせません。2 回目が落ちたら、製品の落ちではなくスクリプトの書き方の落ち（前の回の残りに頼っている）として、切り分けを飛ばし、2 回の終了コードと出力の最後の行と「続けて何度走らせても同じ結果になるように書く」決まりを添えて、同じ見張りの中で強いモデルに書き直させます（書き直しは検査と続けて 2 回の確かめを通ってから古いスクリプトを退避して置き換え、上の 2 回までの書き直しに数えます）。`--no-model` では書き直させられないので、「通った」にせず、初めて通ったあとの 2 回目が落ちたことを理由に落とします。
- 目印を外す書き方: 再実行用スクリプトは、作業エージェントの目印 `DAIHON_AGENT`（目印のある所からは人の確認の記録と承認が断られる環境変数）を外しません。目印 `DAIHON_AGENT` を外す 4 つの書き方 — `unset DAIHON_AGENT`、`env -u DAIHON_AGENT`（`--unset` も）、空の値にする代入（`DAIHON_AGENT=`・`DAIHON_AGENT=""`・`DAIHON_AGENT=''`。コマンドの前に置く形も、1 行の代入も、`export DAIHON_AGENT=` も）、環境ごと消す `env -i`（`--ignore-environment` も）— は検査で作り直しになります。強いモデルの下書きなら置かずに、引っかかった行と決まりを添えて、同じ見張りの中で書き直させます（上の 2 回までの書き直しに数えます）。空でない値を付ける書き方（`DAIHON_AGENT=outer-test sakka write …`）と、目印を調べるだけの書き方（`[ -n "${DAIHON_AGENT:-}" ]`）はかまいません。目印の無いシェルが要るチェックは、`DAIHON_AGENT` があれば理由を 1 行出して終了コード 77 で終えます（強いモデルへの指示にもあります）。この目印の検査だけは、置いてあるスクリプトにも走らせる前に行います（見張り、`kantoku fix` の中の見張り直し、`--no-record` のどれでも）。引っかかったスクリプトは走らせません。強いモデルが使える見張りでは同じ見張りの中で作り直させ、使えないとき（`--no-model`、強いモデルの設定が無い）は記録を変えずにモデルが要るチェック（`--json` の `needs_model`）に数え、チェックの id と、目印を外す書き方なので走らせなかったことと、引っかかった行を出します。`--no-record` では、同じ理由つきで「走らせていない」と出ます。同じ検査は、中から呼ばれた印 `GEKIDAN_INSIDE_RUN`（修正ループや Sakka の実行の中で付き、入口が仕事を増やす頼みを断る印）にも当たります。`unset GEKIDAN_INSIDE_RUN`、`env -u GEKIDAN_INSIDE_RUN`（`--unset` も）、空の値にする代入（`GEKIDAN_INSIDE_RUN=`・`GEKIDAN_INSIDE_RUN=""`・`GEKIDAN_INSIDE_RUN=''`。コマンドの前に置く形も、1 行の代入も、`export GEKIDAN_INSIDE_RUN=` も）、`env -i` も、同じように検査で作り直しになります（開発役がスクリプトを手で走らせても、その中から入口に頼めないように）。空でない値を付ける書き方（`GEKIDAN_INSIDE_RUN=kantoku-fix …`）と、印を調べるだけの書き方（`[ -n "${GEKIDAN_INSIDE_RUN:-}" ]`）はかまいません。印の無いシェルが要るチェックは、`GEKIDAN_INSIDE_RUN` があれば理由を 1 行出して終了コード 77 で終えます（強いモデルへの指示にもあります）。
- `kantoku build-info` は、実行ファイルを作ったときの commit（git が無ければ分からないと出す）、作ったときのソースの場所、作ったときのソースのハッシュ、いまのソースのハッシュ、いまのソースと同じか（同じ／違う／比べられない）を出します。`--json` では、キーがちょうど `name`（`kantoku`）・`version`（`kantoku --version` の版と同じ）・`commit`（40 桁の 16 進数か `null`）・`source`・`source_hash`（`sha256:` と 64 桁の 16 進数）・`source_hash_now`（同じ形か `null`）・`source_check`（`same`・`different`・`unknown`）の 1 つのオブジェクトを出します。終了コードは 0 です。ソースのハッシュは、ソースの場所の中のファイルのうち、`.git` と `target/` と git が無視するものを除いた全部（`.rs` 以外も。git の管理下にないときは `.git` と `target/` を除いた全部）の、場所（ソースの場所からの相対）と中身から作ります。ファイルの時刻と権限は入らないので、merge・ブランチの切り替え・stash で時刻だけが変わっても `same` のままです。作り直すたびに、そのときのソースのハッシュが実行ファイルに入ります（`.rs` 以外のファイルだけが変わったときも）。
- 環境変数 `KANTOKU_BUILD_SOURCE` に場所を渡すと、`kantoku build-info`（と `fix` の道具の比べ）はそこをいまのソースとして比べ、`source` にもその場所が出ます。その場所が無いときは `source_check` が `unknown`、`source_hash_now` が `null` で、終了コードは 0 のままです。
- `kantoku daemon start` は、すでに動いていれば 2 本目を立ち上げません。`kantoku status --root R --json` の `periodic` に、定期の見張りの間隔・次に走る時刻・最後に走った時刻と、走らせたのがデーモンかが出ます。
- 作業エージェントはチェックを付けられません。台本（中身でも `state/` でも）を変えたパーツのブランチは統合しません。
- `launchd` 関係のパスは、試験用に差し替えられます：`KANTOKU_LAUNCH_AGENTS_DIR`、`KANTOKU_LAUNCHD_LABEL`、`KANTOKU_LAUNCHCTL`（`none` で `launchctl` を呼ばない）。

## 画面構成

| 画面 | できること |
| --- | --- |
| **俯瞰チャット** | 俯瞰エージェントとの対話画面。設計前ヒアリングカード、プラン承認カード（並列／順次切替・最大並列数・パーツ確認チェックポイント・前提一覧）、リアルタイム進捗バー、エージェント別実行ログドロワー、記憶の出典カード、動作確認済み完了レポートを表示します。 |
| **パーツボード** | パーツ並列開発の専用ボード。3 段階パイプライン進捗、並列枠メーター、ウェーブ別／ステータス別（カンバン）表示、各パーツの単体テスト結果、差分プレビューモーダル、インラインの承認／修正指示／質問回答に対応します。 |
| **コンテキストグラフ** | プロジェクト・設計決定・用語・Daihon シナリオ（PASS / FAIL / 親待 / DRIFT）を階層＋力学レイアウトの SVG で可視化。ズーム・パン・種別／プロジェクト絞り込み・検索・関連ノード移動が可能です。 |
| **記憶＆用語** | プロジェクト横断のライブ検索（出典付き）、設計決定（ADR）一覧、用語集、手動追記フォームを提供します。 |
| **Daihon＆作業状況** | シナリオのツリーとチェック項目（`[x]` / `[!]` / `[ ]`）。v2 の台本では、シナリオの 1 行・優先度・ペルソナ・チェックの進み具合・チェックごとの根拠（誰が何を根拠に付けたか）・依存待ち・見送り（理由つき）が出ます。「今すぐ見張りを走らせる」（自前の見張り。結果はチェックごと）、`[manual]` の確認OK／NG（`by: human` で記録）、ドリフト警告、直近の作業エージェント実行履歴・プラン履歴。 |
| **設定** | 俯瞰エージェントの脳（ローカル CLI / Anthropic API / OpenAI API / オフライン）、各作業エージェントの CLI・モデル・effort、アプリ内／デーモン常駐、並列パーツ既定値、Daihon 連携、`ntfy` スマホ通知（テスト送信付き）を設定できます。 |

ライト／ダークモードは macOS の外観設定に自動追従します。

## 知らせ・人の確認・先行調査・判定モデル（モデルを使わない部分）

リポジトリの Daihon v2 の台本を `daihon-core` で読み、モデルは呼びません。知らせは**試験用の出力先** `<リポジトリ>/.kantoku/notifications.jsonl`（1 行 1 件の JSON）にだけ書き、外部には送りません（既存の `ntfy` は使いません）。

```bash
kantoku notify --root . --test                 # 決まった形の詰まりの知らせ（見本）を試験用の出力先に 1 件。出した先と本文を表示
kantoku manual --root . [--json]               # 人の確認が要る項目をシナリオごとに。理由・操作・期待・記録する `daihon check …`
kantoku manual --root . --notify               # リストを 1 回だけ知らせる。中身が変わったときだけ次を出す
kantoku spike list --root . [--json]           # 先行調査の問い・期限・結果・期限切れ・待っているシナリオ、先に片づける先行調査、次に着手できるシナリオ
kantoku spike list --root . --notify           # 期限を過ぎて未決の先行調査を 1 回だけ知らせる
kantoku judge --root . [--use local|off|cmd:<コマンド>] [--json]   # 判定モデルの表示・切り替え（.kantoku/judge.toml に保存）
kantoku judge log --root . [--json] [--compare <a> <b>]           # 判定ログの要約、2 つの判定器の一致率
```

- `manual` に載るのは、auto が全部通ったシナリオの未確認の `[manual:…]` のチェック、土台確認待ちのチェック（そのシナリオの先行調査の結果が出てから）、仮想テストの穴（`daihon check … --fail --gap <auto のチェック>`）です。
- 詰まりの知らせ（設計メモ 6.2）は形が決まっています。止まっている「できること」（シナリオの 1 行）、試したこととだめだった理由、原因の見立てと確からしさ、選択肢（別方式で続行・範囲を縮める・見送り）とその影響、止まっている間も進んでいる作業。オーケストレータでパーツが試行を使い切って失敗すると、この知らせを 1 件書き、同じ内容を Sakka への発見（`state/findings/`、kind `stuck`）にも置いて、本文に `sakka consult --finding <id>` を入れます。同じ詰まりは 1 回だけで、ほかのパーツは止めません。設定は `<リポジトリ>/.kantoku/notices.json`（例: `{"stuck": {"enabled": true, "unresolved_minutes": 120}}`）。
- 送った知らせは `<リポジトリ>/.kantoku/notices/sent.json` に記録します。


## エージェントを動かす流れ（通し稽古・先行調査・修正ループ）

エージェント CLI を呼びます。Yakusha と先行調査は `KANTOKU_STRONG_MODEL`（`claude`（既定）・`codex`・`agy`・`none`・`cmd:<コマンド>`）の強いモデル、`fix` の開発役は `--worker`（または `KANTOKU_WORKER`。既定 `claude`。値は同じ）です。終了コード `5` は、条件を満たさず何も走らせなかったことを表します（条件はモデルを用意する前に確かめます）。

```bash
kantoku rehearse --root . <シナリオ> [--persona <id>] [--force] [--json]    # Yakusha がペルソナを演じる。通し稽古と発見を記録
kantoku spike run --root . [<先行調査>] [--force] [--json]                   # 省くと先に片づけるもの。可・条件つき可・不可と根拠を記録
kantoku fix --root . [--scenario <id>] [--dry-run] [--yes] [--max-retries 3] [--worker claude|codex|agy|cmd:<コマンド>] [--no-model] [--json]
kantoku fix --root . --queue | --enqueue <id> | --dequeue <id> [--json]   # 順番待ちを見る・作るとして入れる・外す（GEKIDAN_INSIDE_RUN があると断る。DAIHON_AGENT だけなら受け付ける）
kantoku watch --root . --once --rehearse                                    # auto が全部通ったシナリオで、見張りのあとに通し稽古
```

- `rehearse` が Yakusha に渡すのは、ペルソナのファイルとシナリオの 1 行・概要だけ（`daihon_core::yakusha_context`）。手順・要件・チェック・状態・`spec.md` は渡しません。auto が全部通り、ペルソナが承認済み（`daihon approve persona <id>`）になるまでは断ります。結果はシナリオの状態（`rehearsals`）に、発見は `state/findings/`（`from: yakusha`）に置き、`sakka consult --finding <id>` を案内します。見張りのあとの自動の通し稽古は既定で切ってあり、`.kantoku/rehearse.json` の `{"auto": true}` か `kantoku watch --rehearse` で入れます（`--no-model` では走りません）。
- `spike run` は問い・合格条件・期限を渡し、できるだけ本物の条件で試して試作を `prototypes/<先行調査>/` に残すよう頼み、結果を `record_spike` で記録します。不可・条件つき可なら発見（`spike-result`）と、試験用の出力先への知らせを 1 件出し、`sakka consult --spike <id>` を案内します。期限を過ぎて未決なら、先に「続ける・方式を変える・範囲を縮める」を決めるよう促します（`--force` で続行）。
- `fix`（`daihon fix` の後継）は `.kantoku/tasks/` にタスクを起票し（作業エージェント向けの文脈と、落ちたチェックの操作・期待・理由。`--dry-run` はここまで）、確認のあと開発役に着手させ、そのシナリオの見張りを回します。`--max-retries` 回まで繰り返します。開発役が台本の場所（台本ディレクトリ。台本・チェックの定義・`state/` と再実行用スクリプト）か原本の場所（下記）を変えたら、見張りの結果にかかわらずその試行を失格にします。見張りは回さず（記録を「通った」にしない）、理由として変えたファイルを出し、それを書いた `script_guard` の詰まりの知らせを `.kantoku/notifications.jsonl` に書いて止まり、「merge しない」で終えます（終了コードは 0 でない。Kantoku はファイルを戻しません）。それ以外の場所（見本を写した先など）の変更は開発中のプロダクトなので、いつもどおり見張ります。タスクには、この決まりと、終える前に `kantoku watch --once --scenario <id> --no-model --no-record` を走らせることと、再実行用スクリプトで確かめられるチェック・確かめられないチェック（スクリプトがない・古い・人の確認）が理由つきで書かれます。
- `fix --scenario <id>` で名指ししたシナリオに落ちている自動のチェックが無く、検証待ち（記録が無い、または定義が変わって記録が古い）の自動のチェックがあるときは、開発役を呼ぶ前に、依存が満たされていなくても、それを強いモデルで先に確かめ、確かめたチェックを「検証待ち」の語とともに `<シナリオ>/<チェック>` の形で出します。落ちたものがあれば、そのまま修正ループ（開発役の作業と見張り直し）に入ります。全部通れば開発役を呼ばず、修正ループの締めと同じく台本全体をモデルなしで見張り直して判定を出します。`--no-model`・`--dry-run` のときと、強いモデルを設定していない（`KANTOKU_STRONG_MODEL=none`）ときは確かめず、開発役も呼ばず（`--dry-run` ではタスクも作らない）、確かめられずに検証待ちが残ったチェックを `<シナリオ>/<チェック>` の形で出します。`--dry-run` では判定を出さず、終了コードは今までどおり 0 です。それ以外は、今までどおり台本全体をモデルなしで見張り直し（修正ループの前から落ちていたチェックは「前から落ちていた」に出て、今までどおり修正ループの順番待ちに入ります）、判定は「merge しない」になります（終了コードは 0 でない）。最後の判定の行の頭は今までどおり 2 つ（`判定: merge してよい`・`判定: merge しない`）のままで、その行に、検証待ちが残っていて確かめていないことと、そのチェックを `<シナリオ>/<チェック>` の形で出します。その直前の行には、強いモデルを使える打ち方で打ち直す次の一手 `kantoku fix --scenario <id> --yes`（`--no-model` は付かない）が出ます。`--json` では `merge` が `blocked`、`merge_reason` に検証待ちのチェック、`rechecked` は `true` です。ほかの形の判定は変わりません（名指ししたシナリオの検証待ちを強いモデルで確かめて全部通ったとき、名指ししたシナリオの外に検証待ちがあるとき）。開発役が落ちていたチェックを直した回で、名指ししたシナリオの別のチェックが検証待ちのまま残ったときも、判定は「merge しない」になります（下を参照）。`--scenario` を付けない `fix` は今までどおり落ちているチェックのあるシナリオだけを選び、それが無いときは、検証待ちの自動のチェックのあるシナリオの id を並べた 1 行を `kantoku fix --scenario <id>` の打ち方つきで出します。
- 原本の場所は、道具のリポジトリにある試験台・見本の原本の場所です。プロダクトごとに違うので、リポジトリごとに、ルートの `.kantoku-guard.json` の 1 か所で決めます（リポジトリのルートからの相対パス。フォルダでもファイルでもよく、git のサブモジュールの中でもよい）。このファイルは git で追跡して commit します。clone しただけの別の場所でも同じ決めごとが使われます。同じ書き方の手元だけの `.kantoku/guard.json` も読んで合わせます（`.kantoku/` を追跡しないリポジトリでは clone に渡りません）。

  ```json
  { "original_dirs": ["testbed"] }
  ```

  どちらのファイルもなければ原本の場所はありません（台本の場所はいつも守ります）。変更は試行の前後の `git status` の比較で見つけ、変更のあるサブモジュールは中まで見るので、サブモジュール `tool` の中の `tool/examples/sample-cli` を変えればそのファイルとして出ます。開発役を動かす前に読むので、試行の途中で書き換えても効きません。リポジトリの外（別のリポジトリの見本）は書けないので、そのリポジトリの側で決めます。全部の試行が通らなければ詰まりの知らせを出します。見張りでも、チェックが `unresolved_minutes` 分落ち続けたら詰まりの知らせを出します。知らせは止まっているシナリオ（できること）ごとに 1 件で、落ちているチェックは本文に並べます。重複を防ぐ鍵もシナリオ単位です。
- 開発役のプロセスには目印として環境変数 `DAIHON_AGENT=kantoku-developer` を付けます（`cmd:` の偽物の開発役にも付きます）。目印（空でない `DAIHON_AGENT`）のある環境から打った `daihon check`・`daihon approve` は、開発役からは記録できないことを理由に出して断り（終了コードは 0 でない）、状態を変えません。目印のある環境で出したページ（`DAIHON_AGENT=kantoku-developer daihon view --serve`）は、記録のボタンの送信（`POST /record`）を 403 と理由の JSON（`{"ok":false,"error":"…"}`）で断ります。見張りが走らせる再実行用スクリプトには目印を付けません（開発役が打った `kantoku watch --once --no-record` の中でも外します）。
- 開発役が動いているあいだに人が `daihon check`・`daihon approve`・ページのボタンで付けた記録は、台本の場所の変更として失格に数えず、その試行は見張りの結果どおりに記録します。Daihon は人の記録を書いたあと、書いたファイルの中身のハッシュを git の管理フォルダの中の `daihon/human-records.log` に足し、Kantoku は試行の前後で変わった状態のファイルのうち、いまの中身がその試行のあいだに足された行と同じものだけを人の記録とみなします。状態のファイルを直接書き換えた試行は、書いた記録が `by: human` でも今までどおり失格です（git の管理下にないリポジトリでは控えがないので、人の記録も失格に数えます）。
- `fix` で担当のシナリオが通ったら、続けて台本全体をモデルなしで見張り直し（依存が満たされていないシナリオも確かめ、結果は見張り役の記録として残す）、最後に「merge してよい」か「merge しない」を言い切ります。落ちたチェックは「修正ループのあいだに落ちるようになったもの」と「前から落ちていたもの」（修正ループの前の状態で落ちていたもの。manual も含む）に分けて理由の 1 行つきで出し、前者が 1 つでもあれば「merge しない」です。再実行用スクリプトがない・古いチェックは落ちたに数えず、「モデルが要るチェック」として件数と id を別に出します。担当のシナリオが通らずに終わったときは見張り直さずに「merge しない」と理由を出します。終了コードは merge してよいときだけ 0、`--json` では `merge`（`ok`/`blocked`）・`merge_reason`・`rechecked`・`newly_failed`・`already_failed`・`needs_model`・`failures`（理由）が並びます。merge そのものはしません。
- その台本全体の見張り直しのあと、修正ループの対象のシナリオ（`--scenario` で名指ししたシナリオ、または順番待ちなどから選ばれたシナリオ）の自動のチェックに、通っていないもの（落ちている、検証待ち＝記録が無いか定義が変わって記録が古い、見張りの中でエラーになって確かめられなかった）が 1 つでもあれば、開発役を呼んだか、強いモデルを使えたかによらず、理由によらず判定は「merge しない」になります（終了コードは 0 でない）。判定の行には、通っていない自動のチェックが `<シナリオ>/<チェック>` の形で出て、落ちているのでないものには `検証待ち` か `確かめられなかった` の語が添います。その直前の次の一手の行には、対象のシナリオを名指しした `kantoku fix --scenario <id>` が出ます。人の確認（manual）のチェックは判定に数えません（今までどおり人の確認の一覧に出るだけ）。対象のシナリオの外の検証待ちと、修正ループの前から落ちていたチェックの扱いは今までどおりです。修正ループの締めには「確かめられなかったチェック」の一覧が出ます。修正ループの中の見張り（開発役のあとの確かめと、台本全体の見張り直し）で確かめられずに終わった自動のチェックを、対象のシナリオの外のものも含めて、1 行に 1 つずつ `<シナリオ>/<チェック>` と理由（分かるとき。例: 強いモデルを使わなかった、再実行用スクリプトに絶対パスが入っていて置かなかった）つきで出します。1 つも無ければ一覧は出ません。対象のシナリオの外のものは判定を変えません。`--json` では `merge` が `blocked`、`merge_reason` に通っていないチェックの `<シナリオ>/<チェック>` が入り、一覧は `unverified`（要素ごとに `check` と `reason`。理由が分からなければ `reason` は `null`。無ければ空の配列）に出ます。
- `fix` の締めには、判定の行（と次の一手の行）より前に、読む人への手がかりとして 2 つの一覧が出ます。判定は変わりません。1 つめは、担当のシナリオの自動のチェックのうち、着手前（修正ループを始めた時点）から通っていたもの（通った記録があり、定義も変わっていない。直しの証拠にはならない）と、着手前は確かめていなかったのに作業のあとの見張りで初めて通ったもので、別々の行に `<シナリオ>/<チェック>` の形で並びます。着手前から通っていたもののうち、今回足した・変えたチェック（着手前の記録で、いまの定義のハッシュでの最初の記録の日時が、最後に merge した時点の控え `.kantoku/merged-baseline.json` の `at` より新しいもの。控えはこの修正ループが書き換える前の値を使い、無い・読めないときは印を付けない）には、id のうしろに「（今回足した・変えた）」の印が付き、1 つ以上あれば、直す前から通っているので直しの前後を見分けているか確かめる旨の 1 文も出ます。2 つめは、作業中のフォルダの commit していない変更のうち、前からあった文書とテストで、ファイルごとに `+<足した行数> -<消した行数>` つきで出ます。文書は、名前が `README` で始まるもの・台本ディレクトリの外の `.md`・`docs/` の下、テストは、`tests/`・`test/` の下と、名前に `_test.`・`.test.`・`_spec.` を含むか `test_` で始まるものです。サブモジュールの中も親からの場所で出ます。新しく足したファイルと、台本ディレクトリ・`.kantoku/` の中は出ません。名前と場所ではテストでも文書でもない前からあったファイルのうち、ソースの中のテストの行を消した・変えたものも「ソースの中のテスト」として出ます。ソースの中のテストの行は見当で決めます（Rust では、元のファイルで `#[cfg(test)]` の付いた `mod` の中の行と `#[test]` の付いた関数の中の行。どの言語でも `assert` を含む行。消えた行のどれかが当たるファイルだけで、足しただけのファイルは出ない）。無ければ「無し」と出ます。`--json` では `passed_before`・`passed_before_new`（今回足した・変えたチェック。無ければ空の配列）・`unchecked_before`・`changed_existing`（`path`・`kind`（`doc`/`test`/`source_test`）・`added`・`removed`）が並びます。`source_test` は `#[cfg(test)]`・`#[test]`・`assert` を見る見当で、拾えない書き方もあります。判定は、台本のチェックが通ったことを言うだけで、差分の中身は見ない。merge の前に差分を読む。
- `fix` は、判定のための台本全体の見張り直しの前に、道具の実行ファイルをいまのソースと中身で比べます（`build-info`）。比べるのは、いま動いている `kantoku` 自身と、`PATH` にある `daihon`・`sakka`（`build-info --json` で聞く）のうち、ソース（`source`）が修正ループのリポジトリのルートの中にあるもの（実体の場所で比べる）、つまりその道具自身を作っているときだけです。ルートの外にソースがある道具と `PATH` に無い道具は、何も出さず判定にも数えません。比べた道具が 1 つでも `different` なら、見張り直しを走らせず、いまのソースと違う道具を 1 行で出し、判定の直前の次の一手の行で、作り直してから `kantoku fix --scenario <id> --yes` を打つよう言い、判定を「merge しない」にします（判定の行に違う道具の名前が入る）。Kantoku は道具を自分で作り直しません。どれも `same` なら、判定の前に、道具がいまのソースと同じことを道具の名前と commit の頭 7 桁つきで 1 行に出します。`PATH` にあるのに `build-info --json` に答えない道具（口を持たない古い版など）と、ルートの中にソースがあって `source_check` が `unknown` の道具は、比べられないことを名前つきで 1 行に出します。どちらも判定は変えません。`--json` には `tools`（比べた道具と答えない道具ごとに `name`・`commit`・`source`・`source_check`。答えない道具は `commit` と `source` が `null`。当たる道具が無ければ空の配列）が並び、見張り直しを走らせなかったときは今までどおり `rechecked` が `false` です。
- `fix` は、開発役の各試行の前と後に、リポジトリのルートの git と、その中のサブモジュールごとに、HEAD の commit・stash の数・HEAD の reflog の件数を控えます。前と後で HEAD の commit が違う、stash の数が違う、HEAD の reflog が増えた、のどれかがあれば、締めの判定の行と次の一手の行より前に、リポジトリごとに 1 行で、試行の番号つきで git の動きを出します（ルートは `.`、サブモジュールは親からの場所。動いたときは HEAD の前と後の commit の頭 7 桁、違うときは stash の数の前と後、増えた reflog の行の文（たとえば `reset: moving to HEAD`））。開発役は git stash・git reset・git clean を使わない決まりなので、決まりを破ったことに気づくための知らせです。判定は変えず、試行も失格にしません。`--json` には `git_moves`（動いたリポジトリと試行ごとに `attempt`・`repo`・`head_before`・`head_after`（40 桁）・`stash_before`・`stash_after`・`reflog`（増えた reflog の行の文の配列）。動いていなければ空の配列）が並びます。
- 前の修正ループの変更が merge されずに作業中のフォルダに残っているあいだは、「前から落ちていた」を、この修正ループを始めた時点と、最後に merge した時点（merge していない変更が無かった最後の修正ループを始めた時点。そのとき落ちていたチェックを `.kantoku/merged-baseline.json` に控える）の 2 つで判定します。両方の時点で落ちていたチェックだけを「前から落ちていた」に数え、それ以外の落ちたチェックは「修正ループのあいだに落ちるようになったもの」に数えて「merge しない」にし、修正ループの順番待ちにも入れません。前の回が壊したまま merge していないチェックが、次の回で「前から落ちていた」に紛れないようにするためです。最後に merge した時点を基準に使ったときは、そのことと日時を 1 行で出します（`--json` では `merged_base_at`）。merge していない変更に数えるのは `git status` に出る変更（commit していない変更と追跡していないファイル）で、台本の状態（`state/`。v1 の台本はシナリオのフォルダ全体）と、Kantoku・Daihon の実行時ディレクトリ（`.kantoku/`・`.daihon/`）と、見張りがほかにも無視するもの（`.agents/`・`.claude/`・`target/`・`node_modules/`・`.daihon.toml`・`AGENTS.md`・`CLAUDE.md`・`GEMINI.md`・`.gitignore`）は数えません。merge していない変更が無いとき（前の回の変更が merge されたあと）と git の管理下にないときは、今までどおり、この修正ループを始めた時点だけを基準にします。
- `fix` の見張り直しで前から落ちていた自動のチェックは、merge してよいかに関わらず、そのシナリオを修正ループの順番待ち（台本の `state/fix-queue.json`。形式は daihon-core）に入れ、入れたことを出します。同じシナリオは 2 度入りません。`kantoku fix --root . --queue` で、シナリオごとに 1 行の説明・落ちているチェックと理由・入った日時を入った順に見られます（空なら空と出ます）。`--scenario` を付けない `fix` は順番待ちの一番古いシナリオを先に選び、そう出します。落ちていたチェックがどれも落ちていなくなる（見張りで通る、定義が変わる、見送る）と順番待ちから消えます。タスクを作っただけでは消えません。1 件以上あるときは、`kantoku manual` と `daihon view` の進み具合の欄に件数が出ます（人の確認には数えません）。
- `kantoku fix --root . --enqueue <id>` で、作ってほしいシナリオを、入った理由「作る」（`reason: build`）と日時つきで修正ループの順番待ちに入れ、入れたことを 1 行で出します。もう入っているシナリオは 2 度入らず、もう入っていることを出します（終了コードは 0）。一覧に無い、見送り、詳細が無い、依存を満たさない（満たさない依存を出す）、使うペルソナが承認されていない（そのペルソナを出す）、もう作り終わっている（通った、人の確認待ち）シナリオは入れず、理由を全部出して 0 でない終了コードで終わり、順番待ちは変えません。`kantoku fix --root . --dequeue <id>` で、入った理由によらずシナリオを順番待ちから外します。入っていないシナリオなら、そう出して 0 でない終了コードで終わります。修正ループや Sakka の実行の中から呼ばれたエージェントが自分で次の仕事を増やせないように、中から呼ばれた印 `GEKIDAN_INSIDE_RUN`（空でない値）のある所からは、`--enqueue` も `--dequeue` も受け付けず、`GEKIDAN_INSIDE_RUN` を含む理由を出して 0 でない終了コードで終わり、順番待ちは変えません。Kantoku は、起動する開発役に、目印 `DAIHON_AGENT` と一緒に `GEKIDAN_INSIDE_RUN` を付けます（親の環境に空でない値があればその値、無ければ `kantoku-fix`）。目印 `DAIHON_AGENT` だけの所（秘書など、外から呼ぶエージェント）からは受け付けます。`--queue` の各行には入った理由（「作る」か「前から落ちていた」）が出て、`--json` の各項目には `reason`（`build` か `failing`）があります。「作る」で入れたシナリオは、見張りのあとも、作り終わる（通った、人の確認待ち）か、見送るか、外すまで残ります。`--scenario` を付けない `fix` は、「作る」の項目も含めて、順番待ちのいちばん古いシナリオを選びます（そのときのタスクは、まだ確かめていない自動のチェックも通すよう開発役に頼みます）。
- 開発役の報告には、`KANTOKU_SUMMARY` とは別に原因の欄の行を必ず書きます: `KANTOKU_CAUSE: 製品`・`KANTOKU_CAUSE: 台本`・`KANTOKU_CAUSE: 分からない`（`product`・`script`・`unknown` も読みます。最後の行を使います）。製品: 製品を直せば通る。台本: チェックの定義・再実行用スクリプト・試験台の原本と製品が食い違っていて、製品を直しても通らない（どこがどう食い違うかを `KANTOKU_SUMMARY` に書く）。分からない: 決められない。原因の欄が無い報告は「分からない」と同じに扱います。`fix` が起票するタスクにこの書き方が載り、`--json` の試行ごとに `cause` が出ます。
- 原因が「台本」の行には、食い違うチェックの id を書けます: `KANTOKU_CAUSE: 台本（食い違うチェック: s2-c1, s2-c2）`（`KANTOKU_CAUSE: script (checks: s2-c1, s2-c2)` も読みます。複数なら `,` か `、` で区切る）。`fix` が起票するタスクにこの書き方が載ります。書いたチェックは、止めたときの詰まりの知らせと発見に出ます（発見の目印にも `checks` として残ります）。
- 開発役の原因が「台本」なら、`fix` はその試行のあとの見張り直しも残りの試行も回さずに止まり、開発役が台本の側の食い違いと報告したので止めたことを出して、「merge しない」で終えます（終了コードは 0 でない）。止まったものは詰まりとして Sakka に渡します: 試験用の出力先（`.kantoku/notifications.jsonl`）にほかの詰まりと同じ形の知らせを 1 つ書き（知らせの設定は要りません）、同じ中身を発見（`kind: stuck`、目印 `kantoku_fix_stop`）として置きます。どちらにも、シナリオ、開発役が書いたどこがどう食い違うか、`sakka consult --finding <id>` が入ります。原因が「製品」「分からない」か欄の無い報告は今までどおり見張り直し、落ちていれば `--max-retries` まで次の試行に進みます。
- こうして止まったシナリオは Sakka の仕分け待ちになり、`--scenario` を付けない `fix` には選ばれず、選ばなかった理由（Sakka の仕分け待ちと発見の id）が出ます。`--queue` にも出ません。Sakka が `triage.md` でその発見を `[declined]`（台本の側ではない。理由はその行の説明）と仕分けても `[applied]`（台本を直した）と仕分けても、修正ループの順番待ちに戻ります。`kantoku fix --queue` に、そのシナリオと戻った理由（Sakka が台本の側ではないと仕分けた／台本を直したことと、発見の id）が出て、次のタスクに前の報告の文と Sakka の仕分けの説明が載ります。
- `[declined]` で戻ったあと、シナリオが通る前に開発役がまた「台本」と報告したら、`fix` は同じく止まり、知らせと発見に、Sakka が前に台本の側ではないと仕分けたこと・前の発見の id・Sakka の理由・オーナーの判断が要ることが加わります。このシナリオはオーナーの判断待ちになり、Sakka が新しい発見を `[declined]` と仕分けても順番待ちに戻らず、`--scenario` を付けない `fix` はオーナーの判断待ちと発見の id を出して選びません（`[applied]` なら上のとおり戻ります）。`[declined]` で戻ったあとのタスクに、このことが書かれます。
- この「また台本」の報告がどちらに回るかは、原因の行に書かれた食い違うチェックで決まります。前の発見の食い違うチェックと 1 つも重ならなければ、違う食い違いとして扱います。`fix` は同じく止めて知らせと発見を置き、そこに前の発見とは違う食い違いであること（前の発見の id と、両方の食い違うチェック）を書いて、Sakka の仕分け待ちにします（オーナーの判断待ちにしません）。1 つでも重なるとき、またはどちらかの報告に食い違うチェックが書かれていないときは、同じ食い違いとして、上のとおりオーナーに回ります。
- オーナーの判断待ちの発見は、`daihon view --serve` のページの判断のカードに、選択肢「修正ループの順番待ちに戻す」を、選ぶとどうなるかの 1 行つきで並べます（発見が daihon-core の `choices` として持ちます）。押すと、ほかの選択肢と同じく、選んだ選択肢の文と元の発見の id を持つ発見（`from: human`）が 1 件置かれ、台本の中身は変わらず、押したカードは消えます。そのシナリオは修正ループの順番待ちに戻り、`kantoku fix --queue` に戻った理由（オーナーがページで順番待ちに戻したことと発見の id）が出て、`--scenario` を付けない `fix` に選ばれ、そのタスクにオーナーがページで戻したことが書かれます。
- Sakka の仕分け待ちやオーナーの判断待ちのシナリオも、`--scenario <id>` で名指しすれば回せます（待っていることを出したうえで、名指しされたので回します）。
- `spike list` は、結果が不可の先行調査を「結果待ち」と出しません。待っているシナリオに「先行調査が不可。代替案か見送りを決める」と `sakka consult --spike <id>` の案内を出します。条件つき可は、条件と同じ案内を出します。
- エージェントとのやりとりは `.kantoku/` に残します（git には載せません）。

### モデルの代わりに外部コマンドを差す（`cmd:`）

`KANTOKU_STRONG_MODEL`・`KANTOKU_WORKER`・`fix --worker` は `cmd:<コマンド行>` も受け付けます（`kantoku judge --use cmd:…` と同じ考え方）。本物のモデルを呼ばずに、初回の検証・通し稽古・先行調査・修正ループ・「開発役が台本を書き換えたら取り込まない」を偽のコマンドで観察するため、またローカルのモデルを差すための口です。デーモンは、これまでどおり自分の環境の `KANTOKU_STRONG_MODEL` を読みます。

- コマンド行はシェルと同じように引用符で区切ります（シェルは通しません）。カレントディレクトリはリポジトリのルートです。
- プロンプトは標準入力で渡します。同じ中身のファイルの場所を `$KANTOKU_PROMPT_FILE`、ルートを `$KANTOKU_ROOT` で渡します。
- 標準出力を答えとして読みます。プロンプトが求める `KANTOKU_…:` の行を出してください。書いたファイルはエージェントの変更として扱います（台本ディレクトリを書いたら、答えは使わない・修正の試行は失敗）。
- エージェントの時間切れで止めます。`actor` には `cmd:<ファイル名>` を記録します。

```bash
KANTOKU_STRONG_MODEL="cmd:$PWD/fake-model.sh" kantoku watch --root . --once     # 初回の検証 → 再実行用スクリプト → by: script
KANTOKU_WORKER="cmd:$PWD/fake-model.sh" kantoku fix --root . --yes
```

最小の `fake-model.sh`（実行権をつける）:

```sh
#!/bin/sh
# fake-model.sh — prints fixed answers instead of calling a model
prompt=$(cat)                                   # the prompt (also in "$KANTOKU_PROMPT_FILE")
case "$prompt" in
  *KANTOKU_VERIFY_RESULT*)                      # the watch's strong model: write the re-run script draft
    draft=$(printf '%s\n' "$prompt" | sed -n 's/^- 書く場所（リポジトリのルートから）: //p' | head -n 1)
    mkdir -p "$(dirname "$draft")"
    { echo '#!/usr/bin/env bash'
      printf '%s\n' "$prompt" | grep -E '^# (daihon-check|def-hash):' | head -n 2
      echo 'exit 0'; } > "$draft"
    echo 'KANTOKU_VERIFY_RESULT: passed'
    echo 'KANTOKU_VERIFY_SUMMARY: fake: wrote a script that exits 0' ;;
  *KANTOKU_SPIKE_RESULT*)                       # a spike run
    echo 'KANTOKU_SPIKE_RESULT: no_go'
    echo 'KANTOKU_SPIKE_EVIDENCE: fake: did not reach the app' ;;
  *KANTOKU_REHEARSAL_OUTCOME*)                  # a Yakusha rehearsal
    echo 'KANTOKU_REHEARSAL_OUTCOME: reached'
    echo 'KANTOKU_REHEARSAL_SUMMARY: fake: got there' ;;
  *)                                            # the developer of fix (try: edit daihon/state/… to see the guard)
    echo 'KANTOKU_SUMMARY: fake: changed nothing' ;;
esac
```

### デーモンが順番待ちを回す（`kantoku auto-fix`）

既定では、デーモンは修正ループを自分では回しません。リポジトリを有効にすると、機械に 1 つのデーモンが、そのリポジトリの順番待ち（`state/fix-queue.json`）を、オーナーが決めた上限の中で 1 本ずつ回します。

```sh
kantoku auto-fix --enable [--root REPO] [--worker cmd:<コマンド行>] [--max-retries N]
kantoku auto-fix --disable [--root REPO]
kantoku auto-fix --release <シナリオ> [--root REPO]   # 入れられずに終わった回を 0 に戻し、また選ぶ
kantoku auto-fix --resume                             # デーモン全体の止まりを外す
kantoku daemon status [--json]                        # auto_fix: limits・day・runs_today・stopped・repos
```

- `--root` を付けなければ今いるフォルダが対象。`--worker` が無ければ、修正ループはデーモンの環境の `KANTOKU_WORKER`（それも無ければ今までの既定）を使います。登録はデーモンの状態のフォルダに残り、デーモンが動いていなくてもでき、起こし直しても続きます。
- 上限は、機械に 1 つの設定ファイル `<デーモンの状態のフォルダ>/auto-fix.json` に書きます。`runs_per_day`（1 日に始める修正ループの本数。全部のリポジトリを合わせて数える）・`run_time`（1 本あたりの時間）・`poll`（順番待ちを見る間隔。無ければ `5m`）・`agent_limit_patterns`（開発役の出力にあれば、エージェントの使用量の上限とみなす文の一覧）。時間は `40s`・`20m`・`1h` の形。ファイルが無い、または `runs_per_day` か `run_time` が無いときは回しません（理由 `no_limits`）。書き換えは、起こし直さなくても次に見るときから効きます。
- 始める前に、作業中のフォルダに commit していない変更があれば待ち（`dirty`。台本の `state/`・`.kantoku/`・`.daihon/` は数えない）、その変更を戻しません。
- 回した 1 本が直しを残し、作業中のフォルダのブランチが `dev` で、サブモジュールの無いリポジトリなら、デーモンは直しを `dev` の先頭から切ったシナリオごとのブランチ `auto-fix/<シナリオ>`（名前が既にあれば `auto-fix/<シナリオ>-2`・`-3`…。上書きも削除もしない）に commit して、作業中のフォルダを `dev` の先頭に戻します。回し始める時点で commit していなかった台本の `state/` の変更（ページで人が押した記録など）は、その commit に入らず、作業中のフォルダにそのまま残ります。
  - 判定が「merge してよい」で、締めの一覧（今回足した・変えたチェックのうち着手前から通っていたもの、開発役が変えた前からある文書とテスト、修正ループの前からあった変更、git の動き、道具がいまのソースと「違う」か「比べられない」）がどれも空で、担当のシナリオの自動のチェックが全部通っているなら、そのブランチを `dev` に早送りでない merge で入れます（`data.reason` が `merged`、結果 `merged`）。
  - 担当のシナリオの自動のチェックが全部通っているかは、判定と締めの一覧とは別の条件で、デーモン自身が修正ループの終わりの台本の状態から数えます（判定の文は読みません）。人の確認（manual）のチェックは数えず、担当のシナリオの外のチェック（締めの「確かめられなかったチェック」のうち外のものを含む）は入れない理由にしません。通っていないもの（落ちている・検証待ち）が 1 つでもあれば、判定によらず `dev` に入れず、判定が「merge しない」のときと同じく、直しをブランチに残して、入れられずに終わった回に数えます（`data.reason` が `merge_blocked`、結果 `kept`）。知らせの `data.unpassed` と本文に、通っていないチェックが `<シナリオ>/<チェック>` の形で並びます。`kantoku daemon status --json` の `.auto_fix.repos[].last.unpassed` は、その回に数えた、担当のシナリオの通っていない自動のチェックの配列です（全部通っていれば空の配列。数えなかった回は `null`）。
  - 判定が「merge しない」（か `run_time`）なら、直しはブランチに残したまま、次のシナリオに進みます（結果 `kept`）。入れられずに終わった回の数え方は下のとおりです。
  - 判定が「merge してよい」でも締めの一覧に 1 つでも出たら、入れずに、直しをブランチに残して、オーナーの判断待ちにします（`data.reason` が `owner_decision`、結果 `decision`。入れられずに終わった回には数えない）。台本の `state/findings/` に、締めの一覧に出たものとブランチの名前を書いた `kind: stuck` の発見を、3 つの選択肢（`choices`）つきで置きます。ページ（`daihon view --serve`）の「あなたがやること」の判断に、`dev に入れる`（ブランチを `dev` に入れる）・`修正ループの順番待ちに戻す`（ブランチを残したまま、そのシナリオをまた回す）・`このシナリオを止める`（ブランチを残して、3 回入れられずに終わったときと同じく止める。`--release` で外れる）の 3 つのボタンつきで出ます。決まるまで、そのシナリオは回しません。選ばれたら、デーモンが次に見るときに反映して知らせます。
- デーモンは push せず、`main` には入れず、ブランチを切り替えず、サブモジュールの指す先も動かしません。作業中のフォルダのブランチが `dev` でないリポジトリと、サブモジュールのあるリポジトリでは git を書き換えず、今までどおり、回した 1 本が変更を残したら、判定によらず、人が commit するか戻すまで待ち（`fix_left`）、そのあと自分で続けます。知らせに、入れなかったわけ（`dev` でない、またはサブモジュールがある）が書かれます。
- `kantoku daemon status --json` の `.auto_fix.repos[].last` に `outcome`（直しが残った回は `merged`・`kept`・`decision`・`left` のどれか）と `branch`（無ければ `null`）が、`.auto_fix.repos[]` に `decisions`（判断待ちごとに `scenario`・`finding`・`branch`）が出ます。ブランチに残した回の知らせには、`data.branch` にその名前が入ります。
- 止まり方: その日の本数が `runs_per_day` に来たら、手元の時刻の 0 時まで待ちます（`daily_limit`）。`run_time` を超えた回は、開発役ごと止めます（`run_time`）。判定が「merge しない」か `run_time` で終わった回と、担当のシナリオの自動のチェックが全部通っていなかった回は、そのシナリオの入れられずに終わった回に 1 を足し（`merge_blocked`）、3 回でそのシナリオを止めます（`scenario_stopped`。チェックの定義が変わるか `--release` で外れる）。開発役の CLI が 0 でない終了コードで終わったとき（`worker_failed`。出力が `agent_limit_patterns` に当たれば `agent_limit`）と、道具がいまのソースと違うとき（`tool_stale`）は、`--resume` を打つまでデーモン全体を止めます。`kantoku daemon stop` は、回している修正ループと開発役も止めます。
- 道具の作り直しは 1 回だけ: リポジトリのルートの `.kantoku-guard.json` に、`original_dirs` と並べて、作り直しのコマンド `rebuild`（文字列。リポジトリのルートで `sh -c` で実行する）を書けます（例: `{ "original_dirs": [], "rebuild": "cargo build --release" }`）。回した 1 本が、道具がいまのソースと違うことだけで「merge しない」になったとき（`rechecked` が `false` で、`tools` に `different` がある）、デーモンは `rebuild` を 1 回だけ実行し、開発役を呼ばずに、同じシナリオの判定だけを出し直します（`kantoku fix --rejudge <前の --json の出力>`。道具をもう一度比べ、台本全体を見張り直す）。出し直した判定から先は上のとおりです。作り直しのコマンドが 0 でない終了コードで終わったとき、作り直したあとも道具が違うとき、`rebuild` が無いときは、デーモン全体を `tool_stale` で止めます。`stopped.detail` と知らせには、違う道具の名前と、作り直しを試したかと、作り直しの出力の最後の数行が入ります。入れられずに終わった回には数えません。作り直して判定を出し直したかは、`kantoku daemon status --json` の `.auto_fix.repos[].last.rebuilt`（`true` か `false`）と、その回の知らせ（`data.rebuilt`）に出ます。
- `.kantoku-guard.json` は守るファイルです。原本の場所と作り直しのコマンドを決めるので、開発役は変えられません。変えた試行は、台本の場所や原本の場所を変えたときと同じく失格になり、判定は「merge しない」で、判定の行に `.kantoku-guard.json` が出ます。デーモンから回したときも、`kantoku fix` を手で打ったときも同じです。
- 動いているデーモン（`kantoku daemon run`）の実行ファイルが新しくなったら、デーモンは修正ループを回していない合間に（回している途中では起き直さない）、新しい実行ファイルで起き直します（プロセス番号は変わる）。有効なリポジトリ・上限・入れられずに終わった回の数・止まりは、デーモンの状態のフォルダに残るので、起き直したあとも同じです。
- 待ち・止まり・入れられずに終わった回は、それぞれ 1 回だけ `<REPO>/.kantoku/notifications.jsonl` に `kind: auto_fix`・`data.reason` つきで書きます（外部には送らない）。回しているあいだは `<REPO>/.kantoku/auto-fix-running.json` に `pid`・`scenario`・`started_at`・`ends_by` があります。
- 目印 `DAIHON_AGENT` があるときは、`--enable`・`--disable`・`--release`・`--resume` を断ります（エージェントが自分で有効にしない）。

## 基本の使い方

1. サイドバーの **+** からプロジェクト名とローカルリポジトリのパスを登録します。
2. **俯瞰チャット**で作りたいものを伝えます（例：「名前を渡すと挨拶を表示する CLI が欲しい」）。
3. 確認が必要な分岐がある場合は**設計前ヒアリングカード**が表示されるので、選択肢を選んで送信します（「おすすめを全部選ぶ」「スキップしてお任せ」も可能）。
4. **プランカード**でパーツ分割・前提・並列数・パーツ確認の有無を確かめ、**承認して自律開発を開始**を押します。
5. **パーツボード**や進捗バーで並列開発・単体テスト・統合の様子を確認します（`ntfy` を有効にしていればスマホからの回答・承認も可能です）。
6. 完了レポートに記載された検証済みコマンドをコピーして成果物を試します。
7. いつでも「daihon プロジェクトのト書きってどういう意味だっけ？」のように、プロジェクト横断で過去の記憶を出典付きで質問できます。

## Daihon ＆ `ntfy` 通知連携

[Daihon](https://github.com/maromocooo/Daihon) は台本の形式（v2 の `daihon/`、または v1 の `scenarios/*.md`）と進み具合を受け持ちます。流れは次のとおりです。

1. **`sakka` で台本を書く**（`sakka write --root .`）：ペルソナ・シナリオ・要件・手順。
2. **`kantoku` が開発を動かして見張る**（アプリ・`kantoku` CLI・デーモン）。台本は共通クレート `daihon-core` で読み書きし、`daihon` コマンドは使いません（PATH に無くても動きます）。
3. **`daihon status` で進み具合を見る**。人が実機で確かめた結果は `daihon check` かアプリの確認OK／NG で記録します。

- プラン承認時に、v1 の台本の用意とシナリオ／ト書きへの自動登録を行えます（既存のファイルは変えません）。v2 の台本は Sakka のものなので、Kantoku は合うシナリオに紐づけるだけです。
- プランの後と、シナリオが新しい・書き換わったときのバックグラウンドで自前の見張りを走らせ、未達項目が残っていれば見張り→修正→再見張りのループを回します。パーツを統合しただけでは「できること」は通ったになりません（見張りが確かめてから）。
- **設定 → 通知・スマホ連携（Daihon ＆ Kantoku / ntfy）** でトピックを 1 つ設定すれば（`DAIHON_NTFY_TOPIC` でも指定可）、Kantoku の質問／パーツ確認通知と、見張りでシナリオが通った知らせをまとめてスマホで受け取り、返信できます。
- 手順の詳細: [docs/daihon-kantoku-workflow.md](docs/daihon-kantoku-workflow.md)

## 開発・テスト

```bash
npm test                                    # Vitest + React Testing Library
npm run build                               # tsc --noEmit + Vite 本番ビルド
cargo test --workspace                      # Rust ユニット / 統合 / E2E テスト（全クレート）
cargo clippy --workspace --all-targets
```

### Daihon の版の固定

`daihon-core` は、`crates/kantoku-core/Cargo.toml` で Daihon の 1 つの commit を `rev = "<40 桁の commit>"` で指して固定しています（`branch` も `tag` も書きません）。`Cargo.lock` ごと clone しても、`Cargo.lock` を使わずに `cargo install --git` で入れても、同じ組み合わせになります。Kantoku・Sakka・その Daihon の commit の版の番号はそろえます。Daihon を上げるときは、`Cargo.toml` の `rev` の 1 行を Daihon の `dev` の新しい commit に直し、`cargo update -p daihon-core` で `Cargo.lock` を更新して、2 つを一緒に commit します。

### ディレクトリ構成

- `src/api.ts`: 全 41 個の Tauri IPC コマンドと `kantoku://orchestrator` イベントストリームの型付きラッパー
- `src/mockApi.ts`: ブラウザプレビュー・UI テスト用のインメモリ実装
- `src/views/`: Chat / PartsBoard / Graph / Memory / Daihon / Settings の各画面
- `src/components/`: PlanCard / ClarificationCard / ReportCard / RunStatusBar / ActiveAgentsPopover / RuntimeLogDrawer / Sidebar / Composer / Markdown
- `crates/kantoku-core/src/`: `memory`（SQLite）、`daihon`（連携・自動同期）、`graph`、`llm`（CLI / API / 決定論）、`workers`（ランナー・ルーター・`git worktree`）、`orchestrator`（順次＆並列実行・ヒアリング・検証・軌道修正）、`notify`（双方向 `ntfy`）、`daemon`（1 本のデーモンと `launchd`）、`watch`（画面なしの見張りの枠組み）、`process`（PATH 補完・プロセスグループ制御）、`app_state`（IPC コマンドの中身）
- `crates/kantoku-cli/`: 画面なしの `kantoku` コマンド
- `src-tauri/src/`: `commands`（Tauri IPC の薄い包み）と `run()`（ウィンドウの起動）

## ドキュメント

- **English README**: [README.md](README.md)
- **Daihon × Kantoku 開発運用プレイブック**: [docs/daihon-kantoku-workflow.md](docs/daihon-kantoku-workflow.md)

## ライセンス

次のどちらかのライセンスを選んで使えます。

- MIT License（[LICENSE-MIT](LICENSE-MIT)）
- Apache License, Version 2.0（[LICENSE-APACHE](LICENSE-APACHE)）

とくに断りがない限り、このプロジェクトに取り込まれることを意図して送られた貢献（Apache-2.0 のライセンスで定めるもの）は、追加の条件なしに、上の 2 つのライセンスの両方で提供されるものとします。
