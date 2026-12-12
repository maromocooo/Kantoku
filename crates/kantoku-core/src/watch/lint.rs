//! The model-free check of a re-run script written by the strong model,
//! before it is placed (or replaces the current script).
//!
//! Two checks, both mechanical:
//!
//! 1. `bash -n` — the syntax check.
//! 2. `$name` immediately followed by a non-ASCII character (`"「$x」"`).
//!    macOS ships bash 3.2, which reads such a variable name wrongly
//!    (the multibyte bytes become part of the name) and the script fails with
//!    `unbound variable` although the product is fine.
//! 3. Dropping the agent mark `DAIHON_AGENT` or the inside-run mark
//!    `GEKIDAN_INSIDE_RUN` ([`agent_mark_issues`]). This one is also run on a
//!    placed script before it runs (the other two only before placing).
//!
//! The check itself does not tell languages apart (an awk or jq program
//! inside the script is checked the same way); the advice given back to the
//! strong model ([`FIX_ADVICE`]) does.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use super::limits::{secs_ja, REAL_MODEL_MARK};

/// What a script failed on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LintKind {
    /// `bash -n` reported a syntax error.
    Syntax,
    /// `$name` is immediately followed by a non-ASCII character.
    NonAsciiAfterVar,
    /// The script drops the agent mark (`DAIHON_AGENT`) or the inside-run
    /// mark (`GEKIDAN_INSIDE_RUN`): `unset`, `env -u`, an empty value, or
    /// `env -i` that does not pass the mark on (script-keep-mark r1,
    /// script-keep-inside-mark r1, script-env-i-keep-marks r1/r2).
    DropsAgentMark,
}

/// One finding of the check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LintIssue {
    pub kind: LintKind,
    /// 1-based line number (`None` when `bash -n` did not say).
    pub line: Option<usize>,
    /// The offending line (or `bash -n`'s message for a syntax error). Lines
    /// joined by a trailing `\` are shown as one command.
    pub text: String,
    /// The marks this finding drops (only for [`LintKind::DropsAgentMark`];
    /// empty for the others).
    pub marks: Vec<&'static str>,
}

impl LintIssue {
    /// One line for people and for the strong model.
    pub fn render(&self) -> String {
        let at = self.line.map(|n| format!("{n} 行目")).unwrap_or_else(|| "行は不明".into());
        match self.kind {
            LintKind::Syntax => format!("{at}（bash -n の文法の検査）: {}", self.text),
            LintKind::NonAsciiAfterVar => {
                format!("{at}（変数のすぐ後ろに ASCII でない文字が続く書き方）: {}", self.text)
            }
            LintKind::DropsAgentMark => {
                format!("{at}（{} を外す書き方）: {}", mark_label(std::slice::from_ref(self)), self.text)
            }
        }
    }
}

/// The environment variable that marks a process started by a work agent
/// (Sakka's agents, the developer of the fix loop). People's checks and
/// approvals are refused where it is set, so a re-run script must not drop it.
pub const AGENT_MARK_VAR: &str = "DAIHON_AGENT";

/// The environment variable that marks a process started inside a fix loop
/// or a Sakka run (the entry points refuse to add work where it is set), so a
/// re-run script must not drop it either (script-keep-inside-mark r1).
pub const INSIDE_RUN_MARK_VAR: &str = crate::workers::INSIDE_RUN_ENV;

/// Every mark a re-run script must not drop.
pub const MARK_VARS: [&str; 2] = [AGENT_MARK_VAR, INSIDE_RUN_MARK_VAR];

/// The marks the findings drop, for messages (`目印 DAIHON_AGENT`,
/// `中から呼ばれた印 GEKIDAN_INSIDE_RUN`, or both joined with `・`). Only the
/// marks a finding actually drops are named: an `env -i` that passes one mark
/// names the other one only (script-env-i-keep-marks r3).
pub fn mark_label(issues: &[LintIssue]) -> String {
    let inside = issues.iter().any(|i| i.marks.contains(&INSIDE_RUN_MARK_VAR));
    let agent = issues.iter().any(|i| i.marks.contains(&AGENT_MARK_VAR));
    let mut parts = Vec::new();
    if agent {
        parts.push(format!("目印 {AGENT_MARK_VAR}"));
    }
    if inside {
        parts.push(format!("中から呼ばれた印 {INSIDE_RUN_MARK_VAR}"));
    }
    parts.join("・")
}

/// The rule about the agent mark, given to the strong model whenever it
/// writes a script (script-keep-mark r4) and with a rewrite request for a
/// script that dropped the mark (r3).
pub const AGENT_MARK_RULE: &str = "- 目印 `DAIHON_AGENT` を外したり空にしたりしない（`unset`・`env -u`・空の値・印を渡さない `env -i` を書かない）。目印の無いシェルが要るチェックは、目印があれば（`[ -n \"${DAIHON_AGENT:-}\" ]`）理由を 1 行出して終了コード 77 で終える。\
目印を外す書き方のスクリプトは使われず（置かれず、置いてあっても走らせない）、書き直しを頼まれる。空でない値を付ける書き方（`DAIHON_AGENT=outer-test …`）と、目印を調べるだけの書き方はかまわない。\n\
- 中から呼ばれた印 `GEKIDAN_INSIDE_RUN` も外したり空にしたりしない（`unset`・`env -u`・空の値・印を渡さない `env -i` を書かない）。印の無いシェルが要るチェックは、印があれば（`[ -n \"${GEKIDAN_INSIDE_RUN:-}\" ]`）理由を 1 行出して終了コード 77 で終える。\
この印を外す書き方も、目印と同じく使われず、書き直しを頼まれる。空でない値を付ける書き方（`GEKIDAN_INSIDE_RUN=kantoku-fix …`）と、印を調べるだけの書き方はかまわない。\n\
- 環境を空にしたいとき（製品を環境変数の無いきれいな環境で試すときなど）は、`env -i PATH=\"$PATH\" DAIHON_AGENT=\"${DAIHON_AGENT-}\" GEKIDAN_INSIDE_RUN=\"${GEKIDAN_INSIDE_RUN-}\" <コマンド>` の形で書く（ほかに要る変数は足してよい）。\
2 つの印を両方渡す `env -i` は外す書き方に数えない（片方しか渡さなければ、渡していない印を外す書き方として書き直しを頼まれる）。\
perl の `%ENV` や bash の `exec -c` のような、検査から見えない書き方で環境を空にしない。\n";

/// The rule about commands that depend on the OS, given to the strong model
/// whenever it writes a script (script-os-rule r1; portable-scripts r5・r3).
/// One line, so the rule, the exit code 77 and the OS to check stay together.
pub const OS_RULE: &str = "- OS に依存するコマンドは避け、使うときは別の OS では終了コード 77 で抜ける。使うときは、そのコマンドより前で OS を確かめ（`[ \"$(uname -s)\" = Darwin ]` など）、macOS でないときは理由を標準エラーに 1 行出して終了コード 77 で抜ける（macOS にしかない道具を、確かめずに使わない）。\n";

/// The rule about how Kantoku hands its request to the built-in agents,
/// given to the strong model whenever it writes a script
/// (kantoku-prompt-not-arg r9). One line, so "stdin", "fake agent" and
/// "not the last argument" stay together.
pub const AGENT_STDIN_RULE: &str = "- 組み込みのエージェント（claude・codex・agy）への頼みは、引数でなく標準入力で届く（agy は 1 行の JSON に包んで届く）。スクリプトの中に偽のエージェントを置くときは、頼みを標準入力から読み、最後の引数から読まない。\n";

/// The findings that drop the agent mark.
pub fn mark_issues(issues: &[LintIssue]) -> Vec<LintIssue> {
    issues.iter().filter(|i| i.kind == LintKind::DropsAgentMark).cloned().collect()
}

/// Lines that drop the agent mark `DAIHON_AGENT` or the inside-run mark
/// `GEKIDAN_INSIDE_RUN` (r1; written below for `DAIHON_AGENT`): `unset DAIHON_AGENT`,
/// `env -u DAIHON_AGENT` (`--unset`), an empty value (`DAIHON_AGENT=`,
/// `DAIHON_AGENT=""`, `DAIHON_AGENT=''`, before a command, alone, or after
/// `export`), and `env -i` (`--ignore-environment`, `env -`) unless the same
/// `env` passes the mark on with a non-empty value before the command it runs
/// (`env -i PATH="$PATH" DAIHON_AGENT="${DAIHON_AGENT-}" …`,
/// script-env-i-keep-marks r1/r2). A non-empty value
/// (`DAIHON_AGENT=outer-test …`) and only reading the mark
/// (`[ -n "${DAIHON_AGENT:-}" ]`) are fine (r2). Whole-line comments and what
/// follows a `#` word are skipped. Lines continued with a trailing `\` are
/// read as one command (script-env-i-keep-marks r4); the finding points at its
/// first line. This is the only check run on a script that is already placed,
/// before it runs (r5).
pub fn agent_mark_issues(text: &str) -> Vec<LintIssue> {
    let mut out = Vec::new();
    for (start, line) in logical_lines(text) {
        let marks = dropped_marks(&line);
        if !marks.is_empty() {
            out.push(LintIssue { kind: LintKind::DropsAgentMark, line: Some(start), text: line.trim().to_string(), marks });
        }
    }
    out
}

/// The lines of `text` with whole-line comments left out and lines ending in
/// an unescaped `\` joined to the next one (the `\` and the line break
/// become one space). Each comes with its 1-based first line number. A `\` on
/// the last line, or before a comment line, joins nothing: the line is read on
/// its own (so an `env -i` there is still found).
fn logical_lines(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut cur: Option<(usize, String)> = None;
    for (i, line) in text.lines().enumerate() {
        let is_comment = line.trim_start().starts_with('#');
        if is_comment {
            // A comment does not continue a command: read what came before on its own.
            if let Some(c) = cur.take() {
                out.push(c);
            }
            continue;
        }
        let (body, continues) = match continued(line) {
            Some(b) => (b, true),
            None => (line, false),
        };
        let entry = cur.get_or_insert_with(|| (i + 1, String::new()));
        if !entry.1.is_empty() {
            entry.1.push(' ');
        }
        entry.1.push_str(if entry.1.is_empty() { body } else { body.trim_start() });
        if !continues {
            out.extend(cur.take());
        }
    }
    out.extend(cur.take());
    out
}

/// The line without its trailing `\` when it ends in an odd number of them
/// (an escaped line break), otherwise `None`.
fn continued(line: &str) -> Option<&str> {
    let trimmed = line.trim_end_matches([' ', '\t']);
    let n = trimmed.chars().rev().take_while(|&c| c == '\\').count();
    // Only a backslash right at the end of the line escapes the line break.
    (n % 2 == 1 && trimmed.len() == line.len()).then(|| &trimmed[..trimmed.len() - 1])
}

/// One word of a shell line, or the end of a command (`;`, `&`, `|`, `(`,
/// `)`, a backquote).
#[derive(Debug, PartialEq, Eq)]
enum Tok {
    Word(String),
    End,
}

/// Split a line into words and command ends. Quotes stay in the words (the
/// split ignores them, so a quoted command is looked at too).
fn shell_tokens(line: &str) -> Vec<Tok> {
    let mut toks = Vec::new();
    let mut cur = String::new();
    let flush = |cur: &mut String, toks: &mut Vec<Tok>| {
        if !cur.is_empty() {
            toks.push(Tok::Word(std::mem::take(cur)));
        }
    };
    for c in line.chars() {
        match c {
            c if c.is_whitespace() => flush(&mut cur, &mut toks),
            ';' | '&' | '|' | '(' | ')' | '`' => {
                flush(&mut cur, &mut toks);
                toks.push(Tok::End);
            }
            c => cur.push(c),
        }
    }
    flush(&mut cur, &mut toks);
    // A word starting with `#` begins a comment.
    if let Some(at) = toks.iter().position(|t| matches!(t, Tok::Word(w) if w.starts_with('#'))) {
        toks.truncate(at);
    }
    toks
}

fn unquoted(w: &str) -> &str {
    w.trim_matches(['"', '\'', '\\'])
}

/// The marks a command line drops, in the order of [`MARK_VARS`].
fn dropped_marks(line: &str) -> Vec<&'static str> {
    // `env -i` can drop a mark the line does not name, so a line with `env`
    // is checked for every mark.
    let has_env = line.contains("env");
    MARK_VARS.iter().copied().filter(|m| (has_env || line.contains(m)) && drops_mark(line, m)).collect()
}

#[cfg(test)]
fn drops_agent_mark(line: &str) -> bool {
    !dropped_marks(line).is_empty()
}

fn drops_mark(line: &str, mark: &str) -> bool {
    let toks = shell_tokens(line);
    let word = |i: usize| match toks.get(i) {
        Some(Tok::Word(w)) => Some(w.as_str()),
        _ => None,
    };
    // The value of `mark=…` in a word (quotes around the word or the value
    // are left out); `None` when the word is not an assignment to the mark.
    let assigned = |w: &str| -> Option<String> {
        let w = w.trim_start_matches(['"', '\'']);
        w.strip_prefix(mark).and_then(|rest| rest.strip_prefix('=')).map(|v| v.trim_matches(['"', '\'']).to_string())
    };
    let empty_assignment = |w: &str| assigned(w).is_some_and(|v| v.is_empty());
    for i in 0..toks.len() {
        let Some(w) = word(i) else { continue };
        if empty_assignment(w) {
            return true;
        }
        let cmd = unquoted(w);
        let cmd = cmd.rsplit('/').next().unwrap_or(cmd);
        if cmd == "unset" {
            let mut j = i + 1;
            while let Some(arg) = word(j) {
                if unquoted(arg) == mark {
                    return true;
                }
                j += 1;
            }
        } else if cmd == "env" {
            // The options and assignments before the command env runs. An
            // `env -i` drops the mark unless it is passed on there with a
            // non-empty value (script-env-i-keep-marks r1/r2).
            let mut clears = false;
            let mut passes = false;
            let mut j = i + 1;
            while let Some(arg) = word(j) {
                let a = unquoted(arg);
                if a == "-" || a == "-i" || a == "--ignore-environment" {
                    clears = true;
                    j += 1;
                    continue;
                }
                if assigned(arg).is_some_and(|v| !v.is_empty()) {
                    passes = true;
                    j += 1;
                    continue;
                }
                if a == "-u" || a == "--unset" {
                    if word(j + 1).map(unquoted) == Some(mark) {
                        return true;
                    }
                    j += 2;
                    continue;
                }
                if a == format!("--unset={mark}") {
                    return true;
                }
                if let Some(short) = a.strip_prefix('-').filter(|s| !s.starts_with('-') && !s.is_empty()) {
                    // A cluster of short options (`-iv`, `-uDAIHON_AGENT`).
                    for (k, c) in short.char_indices() {
                        match c {
                            'i' => clears = true,
                            'u' => {
                                let rest = &short[k + 1..];
                                if rest == mark {
                                    return true;
                                }
                                if rest.is_empty() && word(j + 1).map(unquoted) == Some(mark) {
                                    return true;
                                }
                                break;
                            }
                            c if c.is_ascii_alphanumeric() => {}
                            _ => break,
                        }
                    }
                    j += 1;
                    continue;
                }
                if a.starts_with("--") || (a.contains('=') && !a.starts_with('=')) {
                    j += 1;
                    continue;
                }
                break;
            }
            if clears && !passes {
                return true;
            }
        }
    }
    false
}

/// How to fix the findings, split by language (given to the strong model).
pub const FIX_ADVICE: &str = "直し方:\n\
- bash と Perl の中は、変数を `${名前}` のように波かっこで囲む（例: `\"「$x」\"` は `\"「${x}」\"` に直す）。\n\
- awk や jq の中は `${…}` と書けないので、変数と日本語のあいだを区切る書き方に直す\
（awk は `x \"」\"` のように文字列を分けてつなぐ、jq は `\"\\($x)」\"` か `$x + \"」\"` のように書く）。\n\
- bash -n の文法の誤りは、知らせにある行の前後を見て直す（閉じていない `if`・`fi`・引用符・かっこなど）。\n";

/// The rule given to the strong model whenever it writes a script.
pub const STYLE_RULE: &str = "- 変数は `${code}` のように波かっこで囲んで書く。とくに変数のすぐ後ろに日本語などの文字（全角のかっこ・かぎかっこなど）が続くときは必ず囲む\
（macOS の bash 3.2 は囲んでいない変数名を読み違えて落ちる）。awk や jq の中では、変数と日本語のあいだを区切る書き方にする。\n\
- 書いたスクリプトは、置く前にモデルなしの検査（`bash -n` の文法の検査と、`$名前` のすぐ後ろに ASCII でない文字が続く書き方の検査と、目印 `DAIHON_AGENT` と中から呼ばれた印 `GEKIDAN_INSIDE_RUN` を外す書き方の検査）を通す。引っかかったスクリプトは使われず、書き直しを頼まれる。\n";

/// The rule that a script gives the same result however many times it is run
/// in a row (given to the strong model whenever it writes a script).
pub const RERUN_RULE: &str = "- 再実行用スクリプトは、続けて何度走らせても同じ結果になるように書く。毎回新しい一時フォルダを作って使い（`d=\"$(mktemp -d)\"; trap 'rm -rf \"${d}\"' EXIT` など）、\
前の回（自分の前の回やほかのチェック）の残りに頼らない。決まった場所のフォルダやファイルを作りっぱなしにしない。\n\
- 書いたスクリプトは、置く前にモデルなしで続けて 2 回走らせ、2 回の結果（終了コードが 0・77・それ以外のどれか）が同じときだけ置く。違ったスクリプトは使われず、書き直しを頼まれる。\n";

/// The rule that a failing script says its cause on one `NG:` line (Issue #50).
/// The watch picks failure-like lines whose head is `NG` as the failure
/// reason, so a script written with this rule gives the cause as the reason.
pub const NG_LINE_RULE: &str = "- 落ちるときは、終了する前に原因を `NG:` で始まる 1 行で出す（例: `echo \"NG: list に beta が出ない\"`。出したあと続けても、すぐ終わってもよい）。\
見張りはこの行を落ちた理由として出す。通ったときは `NG:` で始まる行を出さない。\n";

/// The rules about background processes and time limits (given to the
/// strong model whenever it writes a script, and with a rewrite request for a
/// script that took too long).
pub const BACKGROUND_RULE: &str = "- 裏で動かしたもの（`&` で動かしたプロセスや、起動したデーモンなど）は、スクリプトの終わりまでに全部止める（`trap` で止めるなど）。\
止めずに残すと、裏に残ったプロセスが出力の口を握ったままになり、見張りが待たされる。出力の口を握らせない。\n\
- スクリプトの中に、時間切れの見張り番（裏で sleep して kill する形）を書かない。時間切れは Kantoku が見る（1 個ごとの時間の上限を超えたスクリプトは Kantoku が止めて落とし、\
本体が終わったら裏に残ったプロセスも Kantoku が止める）。\n\
- 待つ必要のない sleep を入れない。置く前にモデルなしで走らせるときはかかった時間も測り、置く前の時間の上限（既定 60 秒）を超えたスクリプトは使われず、書き直しを頼まれる。\n";

/// The rule about the mark of a script that calls a real model (r18).
pub fn real_model_rule() -> String {
    format!(
        "- 本物のモデル（Claude などのモデルの API やエージェントの CLI）を呼ぶスクリプトにだけ、先頭 10 行以内に `{REAL_MODEL_MARK}` の 1 行の印を付ける。\
印のあるスクリプトは、呼ぶ回数を増やさないよう、続けて 2 回ではなく 1 回だけ走らせる。本物のモデルを呼ばないスクリプトには印を付けない。\n"
    )
}

/// One run of a draft for the run-twice check (r9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftRun {
    /// `None`: no exit code (timed out, killed, could not start).
    pub exit_code: Option<i32>,
    /// The last output line (or why it did not run).
    pub last_line: String,
    /// From the start until the script itself ended.
    pub elapsed: Duration,
    /// Processes were still there after the script itself ended (r20).
    pub leftovers: bool,
}

impl DraftRun {
    /// 0, 77 or anything else (no exit code counts as anything else).
    pub fn class(&self) -> i32 {
        match self.exit_code {
            Some(0) => 0,
            Some(77) => 77,
            _ => 1,
        }
    }

    pub(crate) fn render(&self) -> String {
        let code = self.exit_code.map(|c| c.to_string()).unwrap_or_else(|| "なし".into());
        format!("終了コード {code}（出力の最後の行: {}）", self.last_line)
    }
}

/// The two runs in one line (for the watch output and the stuck notice).
pub fn rerun_one_line(first: &DraftRun, second: &DraftRun) -> String {
    format!("1 回目は{} / 2 回目は{}", first.render(), second.render())
}

/// The section added to the prompt when the two runs of a draft differed.
/// `private_path`: the draft also carries an absolute path that keeps it from
/// being placed.
pub fn rerun_request(first: &DraftRun, second: &DraftRun, private_path: bool) -> String {
    let mut s = String::from(
        "前に書いたスクリプトは、置く前にモデルなしで続けて 2 回走らせたところ、2 回の結果が違ったため、使っていません（置いていません）。\
         続けて何度走らせても同じ結果になるように直したスクリプトを、もう一度同じ場所に書き直してください。手順を踏み直す必要はありません。\n\n\
         続けて 2 回走らせた結果:\n",
    );
    s.push_str(&format!("- 1 回目: {}\n", first.render()));
    s.push_str(&format!("- 2 回目: {}\n\n", second.render()));
    s.push_str("決まり:\n");
    s.push_str(RERUN_RULE);
    if private_path {
        s.push_str("- ホームディレクトリ・一時フォルダ・リポジトリのルートの絶対パスを書かない（絶対パスが入ったスクリプトは置かれない）。\n");
    }
    s
}

/// The section added to the prompt when a placed script that had not passed
/// before passed for the first time, and the run right after it failed (r16):
/// the script leans on what an earlier run left behind.
pub fn first_pass_request(first: &DraftRun, second: &DraftRun) -> String {
    let mut s = String::from(
        "このチェックの今の再実行用スクリプトは、それまで通っていなかったところ初めて通ったため、モデルなしで続けてもう 1 回走らせたところ、2 回目が落ちました。\
         製品の落ちではなく、スクリプトの書き方の落ち（前の回の残りに頼っている）と見なし、落ちた理由の切り分けは飛ばしています。\
         続けて何度走らせても同じ結果になるように直したスクリプトを、上の場所に書き直してください。手順を踏み直す必要はありません。\n\n\
         初めて通ったあと続けて 2 回走らせた結果:\n",
    );
    s.push_str(&format!("- 1 回目: {}\n", first.render()));
    s.push_str(&format!("- 2 回目: {}\n\n", second.render()));
    s.push_str("決まり:\n");
    s.push_str(RERUN_RULE);
    s
}

/// The runs before placing and the limit in one line, when a run took longer
/// than the limit (for the watch output and the stuck notice).
pub fn slow_one_line(runs: &[DraftRun], limit: Duration) -> String {
    let each: Vec<String> =
        runs.iter().enumerate().map(|(i, r)| format!("{} 回目 {}", i + 1, secs_ja(r.elapsed))).collect();
    format!("かかった時間 {}（置く前の時間の上限 {} 秒を超えた）", each.join("・"), limit.as_secs())
}

/// The section added to the prompt when a run before placing took longer
/// than the limit (r12).
pub fn slow_request(runs: &[DraftRun], limit: Duration, private_path: bool) -> String {
    let mut s = format!(
        "前に書いたスクリプトは、置く前にモデルなしで走らせたところ、かかった時間が置く前の時間の上限（{} 秒）を超えたため、使っていません（置いていません）。\
         上限の中で終わるように直したスクリプトを、もう一度同じ場所に書き直してください。手順を踏み直す必要はありません。\n\n\
         かかった時間（走らせ始めてからスクリプト本体が終わるまで）:\n",
        limit.as_secs()
    );
    for (i, r) in runs.iter().enumerate() {
        s.push_str(&format!("- {} 回目: {}（{}）\n", i + 1, secs_ja(r.elapsed), r.render()));
    }
    s.push_str(&format!("- 上限: {} 秒\n\n", limit.as_secs()));
    s.push_str("決まり:\n");
    s.push_str(BACKGROUND_RULE);
    if private_path {
        s.push_str("- ホームディレクトリ・一時フォルダ・リポジトリのルートの絶対パスを書かない（絶対パスが入ったスクリプトは置かれない）。\n");
    }
    s
}

/// Which runs before placing left processes behind, in one line (for the
/// watch output and the stuck notice).
pub fn leftover_one_line(runs: &[DraftRun]) -> String {
    let which: Vec<String> =
        runs.iter().enumerate().filter(|(_, r)| r.leftovers).map(|(i, _)| format!("{} 回目", i + 1)).collect();
    format!("スクリプト本体が終わったあとも裏にプロセスが残っていた（{}。Kantoku が止めた）", which.join("・"))
}

/// The section added to the prompt when a run before placing left processes
/// behind after the script itself ended (r20).
pub fn leftover_request(runs: &[DraftRun], private_path: bool) -> String {
    let mut s = String::from(
        "前に書いたスクリプトは、置く前にモデルなしで走らせたところ、時間は上限の中でしたが、スクリプト本体が終わったあとに裏にプロセスが残っていたため、使っていません（置いていません）。\n\
         残っていたプロセスは Kantoku が止めました。裏で動かしたものを本体の終わりまでに全部止めるように直したスクリプトを、もう一度同じ場所に書き直してください。手順を踏み直す必要はありません。\n\n\
         置く前に走らせた結果:\n",
    );
    for (i, r) in runs.iter().enumerate() {
        let left = if r.leftovers { "本体が終わったあとに裏にプロセスが残っていた" } else { "裏に残ったプロセスは無かった" };
        s.push_str(&format!("- {} 回目: {left}（{}、{}）\n", i + 1, secs_ja(r.elapsed), r.render()));
    }
    s.push_str("\n決まり:\n");
    s.push_str(BACKGROUND_RULE);
    if private_path {
        s.push_str("- ホームディレクトリ・一時フォルダ・リポジトリのルートの絶対パスを書かない（絶対パスが入ったスクリプトは置かれない）。\n");
    }
    s
}

/// The lines that carried an absolute path, in one line (for the watch
/// output and the stuck notice). `hits` are already masked
/// (`<n> 行目: <line>` with the paths replaced by `~`, `$TMPDIR`, `.`).
pub fn abspath_one_line(hits: &[String]) -> String {
    if hits.is_empty() {
        "絶対パスが入っていた".to_string()
    } else {
        format!("絶対パスが当たった行（伏せ字）: {}", hits.join(" / "))
    }
}

/// The section added to the prompt when the draft carried a home / temp /
/// repository absolute path. `hits` are already masked: the real path never
/// goes back to the model.
pub fn abspath_request(hits: &[String]) -> String {
    let mut s = String::from(
        "前に書いたスクリプトには、ホームディレクトリ・一時フォルダ・リポジトリのルートの絶対パスが入っていたため、使っていません（置いていません）。\n\
         再実行用スクリプトは公開の台本ディレクトリにそのまま置かれるので、絶対パスを書かないように直したスクリプトを、もう一度同じ場所に書き直してください。手順を踏み直す必要はありません。\n\n\
         絶対パスが当たった行（絶対パスは伏せ字にしてある。`~` はホームディレクトリ、`$TMPDIR` は一時フォルダ、`.` はリポジトリのルート）:\n",
    );
    for h in hits {
        s.push_str(&format!("- {h}\n"));
    }
    s.push_str("\n決まり:\n");
    s.push_str("- ホームディレクトリ・一時フォルダ・リポジトリのルートの絶対パスを書かない（絶対パスが入ったスクリプトは置かれない）。\n");
    s.push_str("- ホームディレクトリは `$HOME` で、一時フォルダは `mktemp -d` で作ったものを変数に入れて、リポジトリの中はリポジトリのルートからの相対パスで書く（スクリプトはリポジトリのルートで走る）。\n");
    s
}

/// Run both checks on `text`. `scratch` is a directory under `.kantoku/`
/// where the text is written for `bash -n` (and removed afterwards).
pub fn lint_script(text: &str, scratch: &Path) -> Vec<LintIssue> {
    let mut issues = syntax_issues(text, scratch);
    issues.extend(non_ascii_after_var(text));
    issues.extend(agent_mark_issues(text));
    issues
}

/// `bash -n` on the text. A missing `bash` is not a finding.
fn syntax_issues(text: &str, scratch: &Path) -> Vec<LintIssue> {
    if std::fs::create_dir_all(scratch).is_err() {
        return Vec::new();
    }
    let file = scratch.join(format!("lint-{}.sh", std::process::id()));
    if std::fs::write(&file, text).is_err() {
        return Vec::new();
    }
    let out = Command::new("bash")
        .arg("-n")
        .arg(&file)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output();
    let _ = std::fs::remove_file(&file);
    let Ok(out) = out else { return Vec::new() };
    if out.status.success() {
        return Vec::new();
    }
    let path = file.to_string_lossy().into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).replace(&path, "スクリプト");
    let mut issues: Vec<LintIssue> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| LintIssue { kind: LintKind::Syntax, line: syntax_line(l), text: l.to_string(), marks: Vec::new() })
        .collect();
    if issues.is_empty() {
        issues.push(LintIssue {
            kind: LintKind::Syntax,
            line: None,
            text: format!("bash -n が終了コード {} で終わった", out.status.code().unwrap_or(-1)),
            marks: Vec::new(),
        });
    }
    issues
}

/// The `line N` of a `bash -n` message (`スクリプト: line 4: syntax error …`).
fn syntax_line(msg: &str) -> Option<usize> {
    let rest = &msg[msg.find("line ")? + 5..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// Lines where `$name` is immediately followed by a non-ASCII character.
/// Whole-line comments and `\$name` are skipped.
pub fn non_ascii_after_var(text: &str) -> Vec<LintIssue> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if line.trim_start().starts_with('#') {
            continue;
        }
        if has_non_ascii_after_var(line) {
            out.push(LintIssue { kind: LintKind::NonAsciiAfterVar, line: Some(i + 1), text: line.trim().to_string(), marks: Vec::new() });
        }
    }
    out
}

fn has_non_ascii_after_var(line: &str) -> bool {
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '$' && (i == 0 || chars[i - 1] != '\\') {
            let mut j = i + 1;
            if j < chars.len() && (chars[j].is_ascii_alphabetic() || chars[j] == '_') {
                while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                    j += 1;
                }
                if j < chars.len() && !chars[j].is_ascii() {
                    return true;
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }
    false
}

/// The section added to the prompt when a draft failed the check.
pub fn rewrite_request(issues: &[LintIssue]) -> String {
    let mut s = String::from(
        "前に書いたスクリプトは、置く前のモデルなしの検査に引っかかったため、使っていません（置いていません）。\
         下の行を直したスクリプトを、もう一度同じ場所に書き直してください。手順を踏み直す必要はありません。\n\n\
         検査に引っかかった行:\n",
    );
    for issue in issues {
        s.push_str("- ");
        s.push_str(&issue.render());
        s.push('\n');
    }
    s.push('\n');
    if issues.iter().any(|i| i.kind != LintKind::DropsAgentMark) {
        s.push_str(FIX_ADVICE);
    }
    if issues.iter().any(|i| i.kind == LintKind::DropsAgentMark) {
        s.push_str("目印を外す書き方の決まり:\n");
        s.push_str(AGENT_MARK_RULE);
    }
    s
}

/// The section added to the prompt when a script already placed drops the
/// agent mark (r5, r6): it was not run; the model is asked to write it again.
pub fn placed_mark_request(issues: &[LintIssue]) -> String {
    let mut s = format!(
        "このチェックの今の再実行用スクリプトは、走らせる前の検査で、{} を外す書き方だと分かったため、走らせていません。\
         目印を外さずに確かめる再実行用スクリプトを、上の場所に書き直してください（手順は実際に踏んで確かめる）。\n\n\
         検査に引っかかった行:\n",
        mark_label(issues)
    );
    for issue in issues {
        s.push_str("- ");
        s.push_str(&issue.render());
        s.push('\n');
    }
    s.push_str("\n目印を外す書き方の決まり:\n");
    s.push_str(AGENT_MARK_RULE);
    s
}

/// The findings in one line (for the watch output).
pub fn one_line(issues: &[LintIssue]) -> String {
    issues.iter().map(LintIssue::render).collect::<Vec<_>>().join(" / ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_variable_followed_by_japanese() {
        let d = '$';
        let bad = format!("echo \"「{d}x」\"");
        let good = format!("echo \"「{d}{{x}}」\"");
        assert!(has_non_ascii_after_var(&bad));
        assert!(!has_non_ascii_after_var(&good));
        assert!(!has_non_ascii_after_var(&format!("echo {d}1」")), "positional parameters are fine");
        assert!(!has_non_ascii_after_var(&format!("echo \\{d}x」")), "escaped");
        assert!(!has_non_ascii_after_var(&format!("echo {d}x ok")));
        let issues = non_ascii_after_var(&format!("#!/bin/bash\n# {d}x」 in a comment\nx=ok\n{bad}\n"));
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].line, Some(4));
        assert_eq!(issues[0].text, bad);
    }

    #[test]
    fn bash_n_reports_syntax_errors_without_the_scratch_path() {
        let dir = tempfile::tempdir().unwrap();
        let issues = lint_script("#!/usr/bin/env bash\nif true; then echo ok\n", dir.path());
        assert!(!issues.is_empty());
        assert!(issues.iter().all(|i| i.kind == LintKind::Syntax));
        assert!(issues.iter().all(|i| !i.text.contains(&*dir.path().to_string_lossy())), "{issues:?}");
        assert!(lint_script("#!/usr/bin/env bash\nset -euo pipefail\necho ok\n", dir.path()).is_empty());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "scratch file removed");
    }

    #[test]
    fn rewrite_request_has_the_lines_and_language_split_advice() {
        let d = '$';
        let issues = non_ascii_after_var(&format!("echo \"「{d}x」\"\n"));
        let r = rewrite_request(&issues);
        assert!(r.contains(&format!("echo \"「{d}x」\"")));
        for w in ["bash", "Perl", "${名前}", "awk", "jq", "区切"] {
            assert!(r.contains(w), "{w}: {r}");
        }
    }

    #[test]
    fn finds_scripts_that_drop_the_agent_mark() {
        let m = AGENT_MARK_VAR;
        let d = '$';
        let bad = [
            format!("unset {m}"),
            format!("unset -v FOO {m}; echo ok"),
            format!("env -u {m} true"),
            format!("env -u{m} true"),
            format!("env --unset={m} true"),
            format!("env --unset {m} true"),
            format!("/usr/bin/env -u {m} sakka write"),
            format!("{m}= true"),
            format!("{m}=\"\" true"),
            format!("{m}='' true"),
            format!("{m}="),
            format!("export {m}="),
            format!("export {m}=\"\""),
            format!("FOO=1 {m}= sakka write x"),
            format!("env -i PATH=\"{d}{{PATH}}\" true"),
            "env --ignore-environment true".to_string(),
            "env - PATH=/bin true".to_string(),
            "env -iv true".to_string(),
            format!("out=\"{d}(env -i true)\""),
            format!("bash -c \"unset {m}; echo\""),
        ];
        for b in &bad {
            assert!(drops_agent_mark(b), "should be found: {b}");
        }
        let good = [
            format!("{m}=outer-test true"),
            format!("{m}=outer-test sakka write x"),
            format!("export {m}=outer-test"),
            format!("[ -n \"{d}{{{m}:-}}\" ] || true"),
            format!("if [ -n \"{d}{{{m}:-}}\" ]; then echo \"目印がある\"; exit 77; fi"),
            format!("echo \"{d}{m}\""),
            format!("[ \"{d}{{{m}:-}}\" = \"\" ]"),
            "unset FOO".to_string(),
            "env FOO=1 true".to_string(),
            "env -u FOO true".to_string(),
            "printenv -0".to_string(),
            format!("u=\"un\"\"set {m}\""),
            format!("echo ok # unset {m}"),
        ];
        for g in &good {
            assert!(!drops_agent_mark(g), "should pass: {g}");
        }
        let text = format!("#!/usr/bin/env bash\n# unset {m} in a comment\nset -euo pipefail\nunset {m}\necho ok\n");
        let issues = agent_mark_issues(&text);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].line, Some(4));
        assert!(issues[0].render().contains("目印"), "{}", issues[0].render());
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(mark_issues(&lint_script(&text, dir.path())).len(), 1);
    }

    #[test]
    fn finds_scripts_that_drop_the_inside_run_mark() {
        let m = INSIDE_RUN_MARK_VAR;
        let d = '$';
        let bad = [
            format!("unset {m}"),
            format!("env -u {m} true"),
            format!("env -u{m} true"),
            format!("env --unset={m} true"),
            format!("env --unset {m} true"),
            format!("{m}= true"),
            format!("{m}=\"\" true"),
            format!("{m}='' true"),
            format!("{m}="),
            format!("export {m}="),
            "env -i true".to_string(),
        ];
        for b in &bad {
            assert!(drops_agent_mark(b), "should be found: {b}");
        }
        let good = [
            format!("{m}=kantoku-fix true"),
            format!("export {m}=kantoku-fix"),
            format!("[ -n \"{d}{{{m}:-}}\" ] || true"),
            format!("if [ -n \"{d}{{{m}:-}}\" ]; then echo \"印がある\"; exit 77; fi"),
            format!("u=\"un\"\"set {m}\""),
        ];
        for g in &good {
            assert!(!drops_agent_mark(g), "should pass: {g}");
        }
        let issues = agent_mark_issues(&format!("set -euo pipefail\nunset {m}\necho ok\n"));
        assert_eq!(issues.len(), 1);
        assert!(issues[0].render().contains(m), "{}", issues[0].render());
        assert!(!issues[0].render().contains(AGENT_MARK_VAR), "{}", issues[0].render());
        for r in [rewrite_request(&issues), placed_mark_request(&issues)] {
            assert!(r.contains(&format!("unset {m}")), "{r}");
            assert!(r.lines().any(|l| l.contains(m) && l.contains("77")), "{r}");
        }
        assert!(AGENT_MARK_RULE.lines().any(|l| l.contains(m) && l.contains("77")));
        assert!(STYLE_RULE.contains(m));
    }

    #[test]
    fn env_i_that_passes_both_marks_is_fine() {
        let (a, r, d) = (AGENT_MARK_VAR, INSIDE_RUN_MARK_VAR, '$');
        let ei = "env -i";
        let ka = format!("{a}=\"{d}{{{a}-}}\"");
        let ki = format!("{r}=\"{d}{{{r}-}}\"");
        let p = format!("PATH=\"{d}{{PATH}}\"");
        let good = [
            format!("{ei} {p} {ka} {ki} true"),
            format!("env --ignore-environment {p} {a}={d}{{{a}:-}} {r}=\"{d}{r}\" true"),
            format!("env - {p} {a}=outer-test {ki} true"),
            format!("/usr/bin/env -i {a}={d}{{{a}}} {r}='x' bin/greet"),
            format!("out=\"{d}({ei} {p} {ka} {ki} true)\""),
        ];
        for g in &good {
            assert!(dropped_marks(g).is_empty(), "should pass: {g}");
        }
        let cases: [(String, Vec<&str>); 6] = [
            (format!("{ei} {p} {ka} true"), vec![r]),
            (format!("{ei} {p} {ki} true"), vec![a]),
            (format!("{ei} {p} {a}= {ki} true"), vec![a]),
            (format!("{ei} {p} {a}=\"\" {ki} true"), vec![a]),
            (format!("{ei} {p} true"), vec![a, r]),
            (format!("{ei} {p} {ka} {ki} true; {ei} true"), vec![a, r]),
        ];
        for (line, want) in &cases {
            assert_eq!(&dropped_marks(line), want, "{line}");
        }
        // The mark after the command env runs is not passed to it.
        assert_eq!(dropped_marks(&format!("{ei} true {ka} {ki}")), vec![a, r]);
        // The label names only the missing mark.
        let issues = agent_mark_issues(&format!("{ei} {p} {ka} true\n"));
        assert_eq!(mark_label(&issues), format!("中から呼ばれた印 {r}"));
        let issues = agent_mark_issues(&format!("{ei} {p} {ki} true\n"));
        assert_eq!(mark_label(&issues), format!("目印 {a}"));
        assert!(issues[0].render().contains(&format!("目印 {a} を外す書き方")), "{}", issues[0].render());
        let issues = agent_mark_issues(&format!("{ei} {p} true\n"));
        assert_eq!(mark_label(&issues), format!("目印 {a}・中から呼ばれた印 {r}"));
    }

    #[test]
    fn continued_lines_are_read_as_one_command() {
        let (a, r, d) = (AGENT_MARK_VAR, INSIDE_RUN_MARK_VAR, '$');
        let ka = format!("{a}=\"{d}{{{a}-}}\"");
        let ki = format!("{r}=\"{d}{{{r}-}}\"");
        let both = format!("set -euo pipefail\nenv -i PATH=\"{d}{{PATH}}\" \\\n  {ka} \\\n  {ki} true\necho ok\n");
        assert!(agent_mark_issues(&both).is_empty(), "{both}");
        let one = format!("set -e\nenv -i PATH=\"{d}{{PATH}}\" \\\n  {ka} true\necho ok\n");
        let issues = agent_mark_issues(&one);
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].line, Some(2));
        assert_eq!(issues[0].marks, vec![r]);
        // A backslash followed by a space does not continue the line.
        let spaced = format!("env -i PATH=x \\ \n  {ka} {ki} true\n");
        assert_eq!(agent_mark_issues(&spaced).len(), 1);
        // A trailing backslash on the last line, or before a comment, joins nothing.
        assert_eq!(agent_mark_issues("env -i true \\").len(), 1);
        let comment = format!("env -i PATH=x \\\n# {ka} {ki}\ntrue\n");
        assert_eq!(agent_mark_issues(&comment).len(), 1);
        // An escaped backslash at the end does not continue either.
        assert_eq!(logical_lines("echo a \\\\\necho b\n").len(), 2);
    }

    #[test]
    fn the_rule_shows_the_env_i_form_and_forbids_hidden_ways() {
        let lines: Vec<&str> = AGENT_MARK_RULE.lines().collect();
        assert!(lines.iter().any(|l| l.contains("env -i")
            && l.contains("DAIHON_AGENT=\"${DAIHON_AGENT-}\"")
            && l.contains("GEKIDAN_INSIDE_RUN=\"${GEKIDAN_INSIDE_RUN-}\"")));
        assert!(lines.iter().any(|l| l.contains("perl") && l.contains("exec -c")));
        assert!(!AGENT_MARK_RULE.contains("空の値・`env -i` を書かない"));
        // The form shown in the rule passes the check.
        let form = "env -i PATH=\"$PATH\" DAIHON_AGENT=\"${DAIHON_AGENT-}\" GEKIDAN_INSIDE_RUN=\"${GEKIDAN_INSIDE_RUN-}\" bin/greet";
        assert!(agent_mark_issues(form).is_empty());
    }

    #[test]
    fn mark_requests_carry_the_lines_and_the_rule() {
        let m = AGENT_MARK_VAR;
        let issues = agent_mark_issues(&format!("set -euo pipefail\nunset {m}\necho ok\n"));
        for r in [rewrite_request(&issues), placed_mark_request(&issues)] {
            assert!(r.contains(&format!("unset {m}")), "{r}");
            assert!(r.lines().any(|l| l.contains(m) && l.contains("77")), "{r}");
            assert!(!r.contains("awk"), "the brace advice is only for the other findings: {r}");
        }
        assert!(AGENT_MARK_RULE.lines().next().is_some_and(|l| l.contains("unset") && l.contains("env -i") && l.contains("77")));
    }

    #[test]
    fn leftover_request_says_processes_were_left_and_has_the_rules() {
        let run = |left| DraftRun { exit_code: Some(0), last_line: "ok".into(), elapsed: Duration::from_millis(30), leftovers: left };
        let runs = [run(true), run(false)];
        let r = leftover_request(&runs, false);
        assert!(r.lines().any(|l| l.contains("裏にプロセスが残っていた") && !l.contains("スクリプトの終わりまでに全部止める")), "{r}");
        assert!(r.contains("スクリプトの終わりまでに全部止める"), "{r}");
        assert!(r.contains("見張り番"), "{r}");
        assert_eq!(leftover_one_line(&runs), "スクリプト本体が終わったあとも裏にプロセスが残っていた（1 回目。Kantoku が止めた）");
    }

    #[test]
    fn slow_request_has_the_times_the_limit_and_the_rules() {
        let run = |ms| DraftRun { exit_code: Some(0), last_line: "ok".into(), elapsed: Duration::from_millis(ms), leftovers: false };
        let runs = [run(4010), run(4020)];
        let r = slow_request(&runs, Duration::from_secs(2), false);
        for w in ["4.0 秒", "上限: 2 秒", "出力の口", "見張り番", "裏で動かし"] {
            assert!(r.contains(w), "{w}: {r}");
        }
        assert_eq!(slow_one_line(&runs, Duration::from_secs(2)), "かかった時間 1 回目 4.0 秒・2 回目 4.0 秒（置く前の時間の上限 2 秒を超えた）");
        assert!(real_model_rule().contains(REAL_MODEL_MARK));
    }
}
