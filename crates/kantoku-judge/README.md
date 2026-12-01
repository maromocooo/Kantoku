# kantoku-judge

Kantoku の見張りの 2 段目「判定モデル」の層です（設計メモ 5.4）。

- 判定器は**判定するだけ**です。手順は実行しません。返すのは「はい／いいえ＋確率」「候補から 1 つ＋確率」「点数＋確からしさ」「分からない」のどれかと、根拠の短い文、答えた判定器の名前です。
- 判定器は差し替えられます。モデルを使わない決め打ちの `HeuristicJudge`、外部コマンドを呼ぶ `CommandJudge`（ローカルの判定モデルや、将来の Jev のラッパーを差し込む口）、常に「分からない」を返す `OffJudge`、テスト用の `MockJudge` があります。
- 判定の結果をどう使うかは、方針の層（`decide`）が決めます。純粋な関数です。決まりは「**検証待ちに戻すのは広く、通ったに上げるのは慎重に**」です。
- 判定はすべて JSONL のログに残ります。Jev とローカルを同じ問いで比べるための関数も入っています。

tauri や daihon には依存しません。入力は素の構造体（`Question` / `Context`）で受け取ります。

## 使い方

```rust
use kantoku_judge::*;

// 設定（<root>/.kantoku/judge.toml。ファイルがなければ既定値）を読み、判定器を組み立てる
let cfg = JudgeConfig::load_for_root(root)?;
let judge = build_judge(&cfg)?;          // Box<dyn Judge>。ログやシャドウの包みも含む

// 問いを作る
let q = Question::new(QuestionKind::LogMatches, "サーバーが起動したか")
    .with_id("s1-c2")
    .with_context(Context {
        check_id: Some("s1-c2".into()),
        expected: Some(Expectation {
            contains: vec!["listening".into()],
            exit_code: Some(0),
            ..Default::default()
        }),
        log: Some(log_text),
        exit_code: Some(0),
        ..Default::default()
    });

// 判定する（判定器がエラーを返したら「分からない」になる）
let verdict = judge_or_unknown(judge.as_ref(), &q);

// 方針の層で、取るべき行動を決める
let d = decide(q.kind, &verdict.answer, ScriptResult::Absent, &cfg.thresholds);
match d.action {
    Action::RevertToPending => { /* 検証待ちに戻す（d.target があればそのチェック） */ }
    Action::PromoteToPassed => { /* 通ったに上げる */ }
    Action::Escalate        => { /* 強いモデルに回す */ }
    Action::Keep            => { /* そのまま */ }
}
```

### 問いの種類（`QuestionKind`）

| 種類 | 意味 | 主に使う文脈 |
|---|---|---|
| `needs_reverify` | このチェックを再検証すべきか。`format = choice` なら候補から最初に再検証するチェックを選ぶ | `check_id`, `checks`（チェックと関連パス）, `changed_files` |
| `log_matches` | ログ（と終了コード）が期待結果に合っているか | `expected`, `log`, `exit_code` |
| `drift` | 作業がシナリオからずれていないか | `checks`, `changed_files`, `log` |
| `stuck` | 詰まっていないか | `attempts`, `secs_since_progress` |
| `other` | そのほか。外部の判定器向け | `prompt`, `extra` |

答えの形は `format`（`yes_no`／`choice`／`score`）で指定します。`probability` は「**返した値が正しい確率**」です（はい／いいえの P(はい) が要るときは `Answer::p_yes()` を使います）。点数は 0〜1 です。

### 方針の層（`decide`）

| 問い | 検証待ちに戻す | 通ったに上げる | 強いモデルに回す |
|---|---|---|---|
| `log_matches` | スクリプトが失敗したとき。または「合わない」の確率が `revert_min` 以上のとき | スクリプトが通っていて、判定器が「合わない」と言っていないとき（「分からない」でもよい）。またはスクリプトの結果がなく、「合う」の確率が `promote_without_script` 以上のとき | 「分からない」（かつスクリプトが通っていない）。確率が `escalate_below` 未満。スクリプトは通ったが、判定器が弱く「合わない」と言っているとき |
| `needs_reverify` | スクリプトが失敗したとき。または P(はい) が `reverify_min` 以上のとき（選択なら選ばれたチェックの確率） | しない | 「分からない」。または自信のない選択 |
| `drift` / `stuck` | しない | しない | 「はい」「分からない」、または自信のない「いいえ」 |

点数の答えは、`score_pass` 以上を「はい」、確からしさを確率として読みます。しきい値はすべて「以上」で比べます。`escalate_below` だけは「未満」です。

| しきい値 | 既定値 | 意味 |
|---|---|---|
| `promote_without_script` | 0.95 | スクリプトの結果がないとき、「合う」で通ったに上げる最低の確率 |
| `revert_min` | 0.6 | 「合わない」で検証待ちに戻す最低の確率 |
| `reverify_min` | 0.3 | 再検証で戻す最低の P(はい)。戻すのは安いので、わざと低くしている |
| `escalate_below` | 0.7 | これ未満の確率は強いモデルに回す |
| `score_pass` | 0.5 | 点数をはいとみなす下限 |

`HeuristicJudge` の確率は 0.9 で頭打ちです。そのため、スクリプトの結果がない限り、ヒューリスティックだけで「通った」に上がることはありません。

## 設定（TOML）

`<root>/.kantoku/judge.toml` に置く想定です（`JudgeConfig::default_path(root)`）。どの項目も省略でき、空のファイルは既定値になります。

```toml
kind = "command"                      # heuristic（別名 local）| command | off。既定は heuristic
log_path = ".kantoku/judge/log.jsonl" # 既定値。"" でログを取らない。相対パスは root からの位置

[command]
program = "/path/to/local-judge"
args = ["--model", "small"]
timeout_ms = 10000                    # 既定 10 秒
name = "local-small"                  # ログでの名前。省略すると cmd:<プログラム名>
# cwd = "tools"

[thresholds]
promote_without_script = 0.95
revert_min = 0.6
reverify_min = 0.3
escalate_below = 0.7
score_pass = 0.5

[heuristic]
stuck_repeat = 3        # 同じエラーがこの回数続いたら詰まり
no_progress_runs = 3    # 進捗なしがこの回数続いたら詰まり
stall_secs = 1800       # この秒数進捗がなければ詰まり

# 任意: 同じ問いを別の判定器にも投げ、答えはログにだけ残す（比較用）
[shadow]
kind = "command"
log_path = ""           # "" なら本体と同じログに書く
[shadow.command]
program = "/path/to/jev-wrapper"
```

API でできること:

- `JudgeConfig::load` / `save` / `from_toml_str` / `to_toml_string`：読み書き
- `JudgeConfig::load_for_root(root)`：読み込んで、相対パスを root からの位置に直す
- `JudgeConfig::apply_use("local" | "off" | "cmd:<コマンド>")`：`kantoku judge --root R --use …` 用。`cmd:` の後ろはシェルと同じように引用符で区切る
- `JudgeConfig::judge_name()`：組み立てたときの判定器の名前
- `build_judge(&cfg)`：`Box<dyn Judge>` を返す

## 判定器の差し替え方

- **設定で**：`kind` を `heuristic`／`command`／`off` に変えます。コードは変わりません。
- **外部コマンドで**：ローカルの判定モデルや Jev のラッパーを、下のプロトコルに合わせた小さなコマンドにして、`kind = "command"` で指します。
- **コードで**：`Judge` トレイト（`Send + Sync`、`name()` と `judge()`）を実装し、`LoggedJudge::new(my_judge, JudgeLog::new(path))` で包めば、ログにも残ります。

## `CommandJudge` のプロトコル（`kantoku-judge/1`）

1 回の判定ごとにコマンドを 1 回起動します。

**標準入力**：JSON を 1 行渡し、そのあと閉じます。

```json
{"protocol":"kantoku-judge/1","question":{
  "id":"s1-c2","kind":"log_matches","format":"yes_no","prompt":"サーバーが起動したか",
  "context":{"check_id":"s1-c2","expected":{"contains":["listening"],"exit_code":0},
             "log":"listening on :8080","exit_code":0}}}
```

`question` は `Question` を JSON にしたものです。空の欄は省かれます。`context` に入りうる欄は `check_id`、`check_title`、`expected`（`description`, `contains`, `not_contains`, `regex`, `exit_code`, `ignore_case`）、`log`、`exit_code`、`changed_files`、`checks`（`id`, `title`, `related_paths`）、`attempts`（`summary`, `error`, `progressed`）、`secs_since_progress`、`extra`（自由な JSON）です。選択の問いでは `candidates` も付きます。

**標準出力**：JSON を 1 つ出して、終了コード 0 で終わります。

```json
{"answer":{"type":"yes_no","value":true,"probability":0.93},"rationale":"listening が出ている","model":"local-small-v1"}
```

`answer` は次のどれかです。

- `{"type":"yes_no","value":true|false,"probability":0.0〜1.0}`
- `{"type":"choice","value":"<候補のどれか>","probability":0.0〜1.0}`
- `{"type":"score","value":0.0〜1.0,"probability":0.0〜1.0}`
- `{"type":"unknown"}`（分からない。強いモデルに回る）

`rationale` と `model` は省略できます。

**決まり**：

- 答えの形は、問いの `format` と同じにします（`unknown` はいつでもよい）。確率と点数は 0〜1、選択は `candidates` の中から選びます。外れていればエラーになります。
- 標準出力の全体が JSON として読めないときは、最後の空でない行を JSON として読みます。モデルの読み込みメッセージなどを前に出しても構いません。
- 標準エラー出力は、終了コードが 0 でないときにエラー文として使われます。
- タイムアウト（既定 10 秒）を過ぎると、コマンドを止めてエラーにします。

エラー（起動できない、タイムアウト、0 以外の終了、壊れた JSON、範囲外の値）は `JudgeError` として返ります。`judge_or_unknown` を通せば「分からない」になり、方針の層は強いモデルに回します。エラーで「通った」に上がることはありません。

`tests/fixtures/*.sh` が、このプロトコルの最小の実装例です。

## 判定ログと比べ方

`log_path` を設定すると、判定のたびに 1 行の JSON が追記されます（`LoggedJudge`）。

```json
{"ts":"2026-12-02T01:23:45Z","question_hash":"9f3c…","question_id":"s1-c2","kind":"log_matches","format":"yes_no",
 "summary":"log_matches [s1-c2] サーバーが起動したか","judge":"heuristic","answer":{"type":"yes_no","value":true,"probability":0.9},
 "rationale":"all 2 expected criteria met","elapsed_ms":0}
```

- `question_hash`：問いの中身（`id` を除く）の FNV-1a 64 ビットハッシュです。同じ問いなら、どの判定器のログでも同じ値になります。
- `error`：判定器がエラーを返したときに入ります（このとき `answer` は `unknown`）。
- `truth`：あとから正解を書き足す欄です。`JudgeLog::set_truth(hash, &Truth::new(TruthValue::Bool(true)).by("strong-model"))` で、そのハッシュの全レコードに書き込みます。値は、はい／いいえなら真偽値、選択なら文字列、点数なら数値です。

読み出しと集計（`kantoku judge log --root R [--json]` 用）:

```rust
let records = read_log(&cfg.log_path)?;     // ファイルがなければ空。壊れた行は飛ばす
let summary = summarize(&records);          // 判定器ごとの件数・分からない・エラー・平均時間・正解率
println!("{}", summary.to_text());          // --json なら serde_json::to_string(&summary)
```

2 つの判定器を比べる:

```rust
// ログが判定器ごとに分かれているとき
let c = compare_logs(&read_log(a)?, &read_log(b)?);
// 1 つのログに 2 つの判定器が入っているとき（シャドウを使ったとき）
let c = compare_judges(&records, "heuristic", "local-small");
println!("{}", c.to_text());
```

`Comparison` には、共通の問いの数、両方が答えた数と一致率（`agreement_rate`）、それぞれの「分からない」の数、正解が付いた問いでの正解率、平均時間、種類ごとの一致、食い違った問いの一覧が入ります。同じ問いが何度もあるときは、いちばん新しいレコードを使います。点数は差が 0.1 以内なら一致とみなします。

例:

```sh
cargo run --manifest-path crates/kantoku-judge/Cargo.toml --example compare_logs -- jev.jsonl local.jsonl
cargo run --manifest-path crates/kantoku-judge/Cargo.toml --example compare_logs -- log.jsonl --judges heuristic local-small
cargo run --manifest-path crates/kantoku-judge/Cargo.toml --example compare_logs   # 引数なしはデモ
```

## テスト

```sh
cargo test --manifest-path crates/kantoku-judge/Cargo.toml
cargo clippy --manifest-path crates/kantoku-judge/Cargo.toml -- -D warnings
```

テストは本物のモデルも外部サービスも呼びません。`CommandJudge` のテストは `tests/fixtures/` のシェルスクリプトを相手にします（Unix のみ）。
