//! 組み込みのエージェント（Claude Code・Codex・agy）への頼みを、引数でなく標準入力で渡す口。
//!
//! Linux は大きすぎる引数 1 つを断る（1 つ 128KiB ほどまで）。頼みの全文を 1 つの引数に
//! 載せると、頼みが大きくなったときにエージェントを起こせなくなるので、どの OS でも
//! 全文は標準入力で渡す（Gekidan の Issue #92。オーナーが 2026-12-11 に標準入力に決めた）。
//!
//! 組み立ての関数（`ClaudeWorkerRunner::command` など）は、今までどおり頼みを最後の引数に
//! 置いた形を返す。本番で起こすときは、どれも [`move_prompt_to_stdin`] を通して、起こす直前に
//! 頼みを引数から外して標準入力に移す。
//!
//! * claude: `-p` の頼みの引数を外し、標準入力の全文を頼みとして読ませる。
//! * codex: `exec` の頼みの位置に `-` を置き、標準入力から読ませる。
//! * agy: `--print=<頼み>` を値の無い `--print` にし、`--input-format stream-json`（と、無ければ
//!   `--output-format stream-json`）を付けて、頼みの全文を中身に持つ 1 つのメッセージを
//!   1 行の JSON（NDJSON）にして標準入力に書く。答えは今までどおり stream-json で読む。
//!
//! 標準入力は書き終えたら閉じる（[`crate::process`] が別のスレッドで書くので、書くあいだも
//! 出力を読む側は止まらない。エージェントが読み切らずに終わっても、書く側は失敗して終わるだけ）。
//! 作業フォルダにはファイルを置かない。
//!
//! codex と agy の受け取り方は、それぞれのヘルプに書いてある形で、本物の CLI では確かめていない
//! （先行調査 kantoku-agent-prompt-input）。

use crate::process::CommandSpec;

/// どのエージェントの形で頼みを標準入力に移すか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptInput {
    /// Claude Code（`claude -p`）。
    Claude,
    /// Codex（`codex exec ... -`）。
    Codex,
    /// agy（`agy --print --input-format stream-json --output-format stream-json`）。
    Agy,
}

/// agy の `--print` に頼みを付けた形の頭。
const AGY_PRINT_PREFIX: &str = "--print=";

/// 組み立てた形（頼みが最後の引数）から、頼みを引数から外して標準入力に移す。
///
/// 頼みの引数が見つからなくても、頼みの全文を標準入力に置く（引数には足さない）。
pub fn move_prompt_to_stdin(mut spec: CommandSpec, prompt: &str, via: PromptInput) -> CommandSpec {
    match via {
        PromptInput::Claude => {
            if let Some(i) = spec.args.iter().rposition(|a| a == prompt) {
                spec.args.remove(i);
            }
            spec.stdin = Some(prompt.to_string());
        }
        PromptInput::Codex => {
            match spec.args.iter().rposition(|a| a == prompt) {
                Some(i) => spec.args[i] = "-".to_string(),
                None => spec.args.push("-".to_string()),
            }
            spec.stdin = Some(prompt.to_string());
        }
        PromptInput::Agy => {
            let with_prompt = format!("{AGY_PRINT_PREFIX}{prompt}");
            let at = spec.args.iter().rposition(|a| *a == with_prompt);
            if let Some(i) = at {
                spec.args.remove(i);
            }
            if !has_flag(&spec.args, "--input-format") {
                spec.args.extend(["--input-format".to_string(), "stream-json".to_string()]);
            }
            if !has_flag(&spec.args, "--output-format") {
                spec.args.extend(["--output-format".to_string(), "stream-json".to_string()]);
            }
            if !spec.args.iter().any(|a| a == "--print" || a.starts_with(AGY_PRINT_PREFIX)) {
                spec.args.push("--print".to_string());
            }
            spec.stdin = Some(agy_stream_json_line(prompt));
        }
    }
    spec
}

fn has_flag(args: &[String], flag: &str) -> bool {
    let with_eq = format!("{flag}=");
    args.iter().any(|a| a == flag || a.starts_with(&with_eq))
}

/// agy に標準入力で渡す 1 行の JSON（NDJSON の 1 行。最後に改行が 1 つ）。
/// 中身は、頼みの全文を持つ利用者のメッセージ 1 つ（キーの形は本物の agy で確かめていない）。
pub fn agy_stream_json_line(prompt: &str) -> String {
    let msg = serde_json::json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [{ "type": "text", "text": prompt }],
        },
    });
    // serde_json は文字列の中の改行を `\n` に書くので、1 行に収まる。
    format!("{msg}\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_prompt_moves_from_last_arg_to_stdin() {
        let spec = CommandSpec::new("claude").args(["-p", "--model", "m", "do it"]);
        let s = move_prompt_to_stdin(spec, "do it", PromptInput::Claude);
        assert_eq!(s.args, ["-p", "--model", "m"]);
        assert_eq!(s.stdin.as_deref(), Some("do it"));
    }

    #[test]
    fn codex_prompt_position_becomes_dash() {
        let spec = CommandSpec::new("codex").args(["exec", "-C", "/w", "--json", "do it"]);
        let s = move_prompt_to_stdin(spec, "do it", PromptInput::Codex);
        assert_eq!(s.args, ["exec", "-C", "/w", "--json", "-"]);
        assert_eq!(s.stdin.as_deref(), Some("do it"));
    }

    #[test]
    fn agy_prompt_is_one_ndjson_line_on_stdin() {
        let spec = CommandSpec::new("agy").args(["--sandbox", "--output-format", "stream-json", "--print=a\nb"]);
        let s = move_prompt_to_stdin(spec, "a\nb", PromptInput::Agy);
        assert_eq!(
            s.args,
            ["--sandbox", "--output-format", "stream-json", "--input-format", "stream-json", "--print"]
        );
        let line = s.stdin.unwrap();
        assert_eq!(line.matches('\n').count(), 1);
        assert!(line.ends_with('\n'));
        let v: serde_json::Value = serde_json::from_str(line.trim_end()).unwrap();
        assert_eq!(v["message"]["content"][0]["text"], "a\nb");
    }

    // ---- 大きさを見るテスト（名前に arg_size）----
    // 本番で起こす直前の形（`launch_command`）を見る。OS で分けない。

    /// 引数 1 つの大きさの線（Linux の 1 つの引数の上限よりずっと小さい）。
    const ARG_SIZE_LIMIT: usize = 16384;
    const HEAD_MARK: &str = "KPA-HEAD-0001";
    const TAIL_MARK: &str = "KPA-TAIL-9999";

    fn big_prompt() -> String {
        let mut p = format!("{HEAD_MARK}\n");
        let mut i = 0;
        while p.len() <= 200_000 {
            i += 1;
            p.push_str(&format!("- pad-{i:05}: ふくらませるための要件 {i:05}\n"));
        }
        p.push_str(TAIL_MARK);
        assert!(p.len() > 200_000);
        p
    }

    fn assert_args_small(who: &str, spec: &CommandSpec, prompt: &str) {
        for (i, a) in spec.args.iter().enumerate() {
            assert!(
                a.len() <= ARG_SIZE_LIMIT,
                "{who}: 引数 {i} が {} バイトで {ARG_SIZE_LIMIT} バイトを超える",
                a.len()
            );
            assert!(
                !a.contains(HEAD_MARK) && !a.contains(TAIL_MARK) && !a.contains("pad-00001"),
                "{who}: 引数 {i} に頼みの中身が入っている"
            );
        }
        let total: usize = spec.args.iter().map(String::len).sum();
        assert!(total < prompt.len() / 4, "{who}: 引数の合計 {total} バイトが頼みに比べて大きい");
        let stdin = spec.stdin.as_deref().unwrap_or_default();
        assert!(
            stdin.contains(HEAD_MARK) && stdin.contains(TAIL_MARK),
            "{who}: 頼みの全文が標準入力に無い"
        );
    }

    #[test]
    fn arg_size_builtin_workers_keep_the_prompt_out_of_args() {
        use crate::workers::{AgyWorkerRunner, ClaudeWorkerRunner, CodexWorkerRunner, WorkerKind, WorkerTask};
        let prompt = big_prompt();
        let dir = std::env::temp_dir();
        let task = WorkerTask {
            worker: WorkerKind::Claude,
            prompt: prompt.clone(),
            workdir: dir,
            timeout: std::time::Duration::from_secs(5),
            env: Vec::new(),
        };
        let claude = ClaudeWorkerRunner::new("claude").launch_command(&task);
        assert_args_small("claude", &claude, &prompt);
        assert_eq!(claude.stdin.as_deref(), Some(prompt.as_str()));
        assert_eq!(claude.args.first().map(String::as_str), Some("-p"));

        let codex = CodexWorkerRunner::new("codex").launch_command(&task);
        assert_args_small("codex", &codex, &prompt);
        assert_eq!(codex.stdin.as_deref(), Some(prompt.as_str()));
        assert_eq!(codex.args.last().map(String::as_str), Some("-"));

        let agy = AgyWorkerRunner::new("agy").launch_command(&task);
        assert_args_small("agy", &agy, &prompt);
        assert!(agy.args.windows(2).any(|w| w == ["--input-format", "stream-json"]));
        assert!(agy.args.windows(2).any(|w| w == ["--output-format", "stream-json"]));
        let line = agy.stdin.as_deref().unwrap();
        assert_eq!(line.matches('\n').count(), 1, "agy の標準入力は 1 行");
        let v: serde_json::Value = serde_json::from_str(line.trim_end()).unwrap();
        assert_eq!(v["message"]["content"][0]["text"].as_str(), Some(prompt.as_str()));
    }

    #[test]
    fn arg_size_app_model_codex_and_agy_keep_the_prompt_out_of_args() {
        use crate::llm::CliCompleter;
        use crate::settings::{BrainSettings, CliKind};
        let prompt = big_prompt();
        let completer = |kind: CliKind, bin: &str| {
            CliCompleter::from_settings(&BrainSettings {
                cli_kind: kind,
                cli_binary: bin.into(),
                ..Default::default()
            })
        };
        let codex = completer(CliKind::Codex, "codex").launch_command(&prompt, None);
        assert_args_small("app codex", &codex, &prompt);
        assert_eq!(codex.stdin.as_deref(), Some(prompt.as_str()));
        assert!(codex.args.iter().any(|a| a == "-"));

        let agy = completer(CliKind::Agy, "agy").launch_command(&prompt, None);
        assert_args_small("app agy", &agy, &prompt);
        assert!(agy.args.windows(2).any(|w| w == ["--input-format", "stream-json"]));
        assert!(agy.args.windows(2).any(|w| w == ["--output-format", "stream-json"]));
        assert_eq!(agy.stdin.as_deref().unwrap().matches('\n').count(), 1);

        // claude は今までどおり標準入力（変えない）。
        let claude = completer(CliKind::Claude, "claude").launch_command(&prompt, None);
        assert_args_small("app claude", &claude, &prompt);
        assert_eq!(claude.stdin.as_deref(), Some(prompt.as_str()));
    }
}
