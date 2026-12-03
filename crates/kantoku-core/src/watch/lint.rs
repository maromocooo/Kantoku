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
//!
//! The check itself does not tell languages apart (an awk or jq program
//! inside the script is checked the same way); the advice given back to the
//! strong model ([`FIX_ADVICE`]) does.

use std::path::Path;
use std::process::{Command, Stdio};

/// What a script failed on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LintKind {
    /// `bash -n` reported a syntax error.
    Syntax,
    /// `$name` is immediately followed by a non-ASCII character.
    NonAsciiAfterVar,
}

/// One finding of the check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LintIssue {
    pub kind: LintKind,
    /// 1-based line number (`None` when `bash -n` did not say).
    pub line: Option<usize>,
    /// The offending line (or `bash -n`'s message for a syntax error).
    pub text: String,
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
        }
    }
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
- 書いたスクリプトは、置く前にモデルなしの検査（`bash -n` の文法の検査と、`$名前` のすぐ後ろに ASCII でない文字が続く書き方の検査）を通す。引っかかったスクリプトは使われず、書き直しを頼まれる。\n";

/// Run both checks on `text`. `scratch` is a directory under `.kantoku/`
/// where the text is written for `bash -n` (and removed afterwards).
pub fn lint_script(text: &str, scratch: &Path) -> Vec<LintIssue> {
    let mut issues = syntax_issues(text, scratch);
    issues.extend(non_ascii_after_var(text));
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
        .map(|l| LintIssue { kind: LintKind::Syntax, line: syntax_line(l), text: l.to_string() })
        .collect();
    if issues.is_empty() {
        issues.push(LintIssue {
            kind: LintKind::Syntax,
            line: None,
            text: format!("bash -n が終了コード {} で終わった", out.status.code().unwrap_or(-1)),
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
            out.push(LintIssue { kind: LintKind::NonAsciiAfterVar, line: Some(i + 1), text: line.trim().to_string() });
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
    s.push_str(FIX_ADVICE);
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
}
