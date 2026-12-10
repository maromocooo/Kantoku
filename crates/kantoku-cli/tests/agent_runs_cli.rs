//! `kantoku rehearse` / `spike run` / `fix` and the watch's post-processing
//! (rehearsal, stuck notices) on throwaway copies of the Daihon v2 sample
//! script. Every agent is a `MockWorkerRunner`: no real model is ever called,
//! and notices only go to `<repo>/.kantoku/notifications.jsonl`.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use kantoku_cli::{AgentFactory, AgentRole, CliDeps, RunnerFactory, EXIT_FAILED, EXIT_OK, EXIT_REFUSED};
use kantoku_core::notice::daihon_core::{By, CheckRecord, Evidence, Project, RecordState};
use kantoku_core::agent_runs::script_stop;
use kantoku_core::watch::verify::script_header;
use kantoku_core::watch::{CoreWatchRunner, TickOutcome, WatchRunner, WatchTarget, Watcher};
use kantoku_core::workers::{MockResponse, MockWorkerRunner, WorkerKind, WorkerRunner, WorkerTask};

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dest = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &dest);
        } else {
            std::fs::copy(e.path(), dest).unwrap();
        }
    }
}

fn git(root: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .args(args)
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .output()
        .unwrap()
        .status
        .success();
    assert!(ok, "git {args:?}");
}

fn commit_all(root: &Path) {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "setup", "--allow-empty"]);
}

/// A temp git repository holding a copy of the sample script.
fn sample_repo() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::Builder::new().prefix("ka").tempdir().unwrap();
    let root = dir.path().join("repo");
    copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/daihon-v2"), &root);
    git(&root, &["init", "-q"]);
    commit_all(&root);
    (dir, std::fs::canonicalize(root).unwrap())
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn read_json(path: &Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))).unwrap()
}

fn notices(root: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(root.join(".kantoku/notifications.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

type Handler = dyn Fn(&WorkerTask, usize) -> MockResponse + Send + Sync;

/// Agents: every role gets the same mock (the role is remembered).
struct Agents {
    mock: Arc<MockWorkerRunner>,
    roles: Arc<Mutex<Vec<AgentRole>>>,
}

impl Agents {
    fn new(handler: impl Fn(&WorkerTask, usize) -> MockResponse + Send + Sync + 'static) -> Self {
        let h: Arc<Handler> = Arc::new(handler);
        Self {
            mock: Arc::new(MockWorkerRunner::new(WorkerKind::Claude, move |t, i| h(t, i))),
            roles: Default::default(),
        }
    }

    fn factory(&self) -> AgentFactory {
        let mock = self.mock.clone();
        let roles = self.roles.clone();
        Arc::new(move |role| {
            roles.lock().unwrap().push(role);
            Ok(mock.clone() as Arc<dyn WorkerRunner>)
        })
    }

    fn prompts(&self) -> Vec<String> {
        self.mock.calls().into_iter().map(|t| t.prompt).collect()
    }
}

fn no_agents() -> AgentFactory {
    Arc::new(|role| panic!("no agent may be built here (asked for {role:?})"))
}

fn script_watch() -> RunnerFactory {
    Arc::new(|_cfg| Arc::new(CoreWatchRunner::new().no_model(true)) as Arc<dyn WatchRunner>)
}

fn run_cli(deps: &CliDeps, args: &[&str]) -> (i32, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut argv = vec!["kantoku"];
    argv.extend_from_slice(args);
    let code = kantoku_cli::run(argv, deps, &mut out, &mut err);
    (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

fn record(root: &Path, scenario: &str, check: &str, rec: CheckRecord) {
    let mut p = Project::open(root).unwrap();
    p.record_check(scenario, check, rec).unwrap();
}

fn pass_by_model(root: &Path, scenario: &str, check: &str) {
    record(root, scenario, check, CheckRecord::new(RecordState::Passed, By::Model).actor("mock").summary("手順どおりに確かめた"));
}

fn rehearsals(root: &Path, scenario: &str) -> Vec<serde_json::Value> {
    read_json(&root.join(format!("daihon/state/scenarios/{scenario}.json")))["rehearsals"].as_array().cloned().unwrap_or_default()
}

// ---------------------------------------------------------------------------
// kantoku rehearse
// ---------------------------------------------------------------------------

const YAKUSHA_ANSWER: &str = "試しました。\n\
KANTOKU_REHEARSAL_OUTCOME: not_reached\n\
KANTOKU_REHEARSAL_SUMMARY: --help からセッションは作れたが、どれが新しいか一覧で分からなかった\n\
KANTOKU_REHEARSAL_STUMBLE: 一覧に日時がなく、直前のセッションを選べない\n\
KANTOKU_REHEARSAL_FINDING: friction | 一覧でどれが新しいか分からない | 作成日時を出して新しい順に並べる\n";

#[test]
fn rehearse_refuses_until_the_auto_checks_pass_and_the_persona_is_approved() {
    let (_d, root) = sample_repo();
    let deps = CliDeps::default().with_agents(no_agents());
    // s1-c3 has no result yet.
    let (code, out, err) = run_cli(&deps, &["rehearse", "--root", s(&root), "session-start"]);
    assert_eq!(code, EXIT_REFUSED, "{out}\n{err}");
    assert!(out.contains("auto のチェックがまだ全部は通っていません"), "{out}");
    assert!(out.contains("kantoku watch --root"), "{out}");

    // An edited persona is no longer approved.
    let persona = root.join("daihon/personas/solo-dev.md");
    let text = std::fs::read_to_string(&persona).unwrap();
    std::fs::write(&persona, format!("{text}\n- 夜は通知を見ない\n")).unwrap();
    let v: serde_json::Value = {
        let (code, out, _) = run_cli(&deps, &["rehearse", "--root", s(&root), "session-start", "--json"]);
        assert_eq!(code, EXIT_REFUSED);
        serde_json::from_str(&out).unwrap()
    };
    assert_eq!(v["outcome"], "refused");
    let nexts: Vec<&str> = v["unmet"].as_array().unwrap().iter().map(|u| u["next"].as_str().unwrap()).collect();
    assert!(nexts.contains(&"daihon approve persona solo-dev"), "{nexts:?}");
    assert_eq!(rehearsals(&root, "session-start").len(), 1, "nothing recorded");
}

#[test]
fn rehearse_records_the_rehearsal_and_hands_findings_to_sakka_without_showing_steps() {
    let (_d, root) = sample_repo();
    pass_by_model(&root, "session-start", "s1-c3");
    let agents = Agents::new(|_, _| MockResponse { stdout: YAKUSHA_ANSWER.into(), ..Default::default() });
    let deps = CliDeps::default().with_agents(agents.factory());
    let (code, out, err) = run_cli(&deps, &["rehearse", "--root", s(&root), "session-start"]);
    assert_eq!(code, EXIT_OK, "{out}\n{err}");
    assert_eq!(*agents.roles.lock().unwrap(), vec![AgentRole::Strong]);

    // The prompt: persona + the scenario's line and overview only.
    let prompts = agents.prompts();
    assert_eq!(prompts.len(), 1);
    let p = &prompts[0];
    assert!(p.contains("作業セッションを作り、一覧で確かめる"), "line: {p}");
    assert!(p.contains("名前をつけてセッションを作り"), "overview: {p}");
    assert!(p.contains("ひとりで複数のプロダクト") || p.contains("solo-dev"), "persona: {p}");
    assert!(p.contains("台本ディレクトリ `daihon/` は読まない・書かない"), "{p}");
    for hidden in [
        "s1-c1",
        "s2-c1",
        "sample-cli init demo",
        "already exists",
        "## ステップ",
        "## 要件",
        "r1:",
        "名前を 1 つ渡すだけでセッションを作れる",
        "一覧でどれが新しいか分かる",
        "別のマシンへ引き継いで",
    ] {
        assert!(!p.contains(hidden), "the prompt shows `{hidden}`:\n{p}");
    }

    // Recorded in the state, the finding placed for Sakka.
    let rh = rehearsals(&root, "session-start");
    assert_eq!(rh.len(), 2);
    let last = &rh[1];
    assert_eq!(last["outcome"], "not_reached");
    assert_eq!(last["persona"], "solo-dev");
    assert_eq!(last["actor"], "claude");
    assert!(last["summary"].as_str().unwrap().contains("つまずいた箇所"), "{last}");
    let fid = last["findings"][0].as_str().unwrap().to_string();
    assert!(fid.starts_with("f-") && fid.contains("session-start"), "{fid}");
    let f = read_json(&root.join(format!("daihon/state/findings/{fid}.json")));
    assert_eq!(f["from"], "yakusha");
    assert_eq!(f["kind"], "friction");
    assert_eq!(f["rehearsal"], last["id"]);
    assert!(out.contains(&format!("sakka consult --finding {fid}")), "{out}");
    assert!(last["transcript"].as_str().unwrap().starts_with(".kantoku/rehearsals/"));
    // The repository still validates.
    assert_eq!(Project::open(&root).unwrap().report.errors(), 0);
}

#[test]
fn rehearse_does_not_use_an_answer_that_touched_the_script() {
    let (_d, root) = sample_repo();
    pass_by_model(&root, "session-start", "s1-c3");
    let agents = Agents::new(|_, _| MockResponse {
        stdout: YAKUSHA_ANSWER.into(),
        writes: vec![("daihon/scenarios/session-start.md".into(), "---\nid: session-start\n---\n".into())],
        ..Default::default()
    });
    let (code, _out, err) = run_cli(&CliDeps::default().with_agents(agents.factory()), &["rehearse", "--root", s(&root), "session-start"]);
    assert_eq!(code, EXIT_FAILED);
    assert!(err.contains("台本ディレクトリを変えた"), "{err}");
}

#[test]
fn the_watch_rehearses_after_the_checks_only_when_turned_on() {
    let (_d, root) = sample_repo();
    pass_by_model(&root, "session-start", "s1-c3");
    // Make the existing rehearsal stale (the persona changed) and approve it again.
    let persona = root.join("daihon/personas/solo-dev.md");
    let text = std::fs::read_to_string(&persona).unwrap();
    std::fs::write(&persona, format!("{text}\n- 夜は通知を見ない\n")).unwrap();
    Project::open(&root).unwrap().approve_persona("solo-dev", "owner", None).unwrap();
    commit_all(&root);

    let agents = Agents::new(|_, _| MockResponse {
        stdout: "KANTOKU_REHEARSAL_OUTCOME: reached\nKANTOKU_REHEARSAL_SUMMARY: 作って一覧で確かめられた\n".into(),
        ..Default::default()
    });
    let tick = |runner: CoreWatchRunner| {
        let w = Watcher::new(WatchTarget::new(&root, Some("session-start".into())), Arc::new(runner)).skip_unchanged(false);
        match w.tick(&|_| {}).unwrap() {
            TickOutcome::Ran { report } => report.verify.unwrap(),
            other => panic!("{other:?}"),
        }
    };
    let rehearser = || agents.mock.clone() as Arc<dyn WorkerRunner>;
    let secs = std::time::Duration::from_secs(30);

    // Default: off.
    let v = tick(CoreWatchRunner::new().with_rehearser(rehearser(), secs));
    assert!(v.rehearsals.is_empty(), "{v:?}");
    // --no-model: never.
    let v = tick(CoreWatchRunner::new().no_model(true).with_rehearser(rehearser(), secs).auto_rehearse(Some(true)));
    assert!(v.rehearsals.is_empty());
    assert_eq!(agents.mock.calls().len(), 0);
    // Turned on in .kantoku/rehearse.json.
    std::fs::create_dir_all(root.join(".kantoku")).unwrap();
    std::fs::write(root.join(".kantoku/rehearse.json"), "{\"auto\": true}\n").unwrap();
    let v = tick(CoreWatchRunner::new().with_rehearser(rehearser(), secs));
    assert_eq!(v.rehearsals.len(), 1, "{v:?}");
    assert_eq!(v.rehearsals[0].scenario, "session-start");
    assert_eq!(v.rehearsals[0].outcome, "reached");
    assert_eq!(agents.mock.calls().len(), 1);
    assert_eq!(rehearsals(&root, "session-start").last().unwrap()["outcome"], "reached");
    // Not due any more: no second rehearsal.
    let v = tick(CoreWatchRunner::new().with_rehearser(rehearser(), secs));
    assert!(v.rehearsals.is_empty());
    assert_eq!(agents.mock.calls().len(), 1);
}

// ---------------------------------------------------------------------------
// kantoku spike run
// ---------------------------------------------------------------------------

#[test]
fn spike_run_records_no_go_with_evidence_a_finding_and_a_notice() {
    let (_d, root) = sample_repo();
    let agents = Agents::new(|_, _| MockResponse {
        stdout: "KANTOKU_SPIKE_RESULT: no_go\nKANTOKU_SPIKE_CRITERION: p1 unmet\nKANTOKU_SPIKE_CRITERION: p2 met\n\
                 KANTOKU_SPIKE_CRITERION: p3 untested\n\
                 KANTOKU_SPIKE_EVIDENCE: 実キーボードの入力は前に出ているアプリが先に取り、常駐プロセスに届かなかった\n"
            .into(),
        writes: vec![("prototypes/global-hotkey/README.md".into(), "# 再現\n./run.sh\n".into())],
        ..Default::default()
    });
    let deps = CliDeps::default().with_agents(agents.factory());
    // No id: the spike to settle first (global-hotkey: open, hotkey-resume waits on it).
    let (code, out, err) = run_cli(&deps, &["spike", "run", "--root", s(&root)]);
    assert_eq!(code, EXIT_OK, "{out}\n{err}");
    let p = &agents.prompts()[0];
    assert!(p.contains("グローバルなキーボードショートカットを受け取れるか"), "{p}");
    assert!(p.contains("p1: "), "{p}");
    assert!(p.contains("2099-12-31"), "{p}");
    assert!(p.contains("prototypes/global-hotkey/"), "{p}");

    let st = read_json(&root.join("daihon/state/spikes/global-hotkey.json"));
    assert_eq!(st["result"], "no_go");
    assert_eq!(st["by"], "model");
    assert_eq!(st["actor"], "claude");
    assert!(st["evidence"]["summary"].as_str().unwrap().contains("届かなかった"));
    assert_eq!(st["criteria"]["p1"], "unmet");
    assert_eq!(st["box"], "prototypes/global-hotkey/");

    let fid = out
        .lines()
        .find_map(|l| l.trim().strip_prefix("発見: "))
        .unwrap_or_else(|| panic!("no finding line:\n{out}"))
        .to_string();
    let f = read_json(&root.join(format!("daihon/state/findings/{fid}.json")));
    assert_eq!(f["kind"], "spike-result");
    assert_eq!(f["from"], "spike");
    assert_eq!(f["spike"], "global-hotkey");
    let n = notices(&root);
    assert_eq!(n.len(), 1);
    assert_eq!(n[0]["kind"], "spike_result");
    assert!(n[0]["body"].as_str().unwrap().contains("sakka consult --spike global-hotkey"));
    assert!(out.contains("sakka consult --spike global-hotkey"), "{out}");
    assert_eq!(Project::open(&root).unwrap().report.errors(), 0);

    // Decided now: a second run asks for --force first.
    let (code, out, _) = run_cli(&deps, &["spike", "run", "--root", s(&root), "global-hotkey"]);
    assert_eq!(code, EXIT_REFUSED, "{out}");
    assert_eq!(agents.mock.calls().len(), 1);
}

fn git_out(root: &Path, args: &[&str]) -> String {
    let o = Command::new("git").args(args).current_dir(root).output().unwrap();
    assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn spike_agents(result: &str) -> Agents {
    let criterion = if result == "no_go" { "unmet" } else { "met" };
    let stdout = format!(
        "KANTOKU_SPIKE_RESULT: {result}\nKANTOKU_SPIKE_CRITERION: p1 {criterion}\nKANTOKU_SPIKE_EVIDENCE: 偽の強いモデルで試した\n"
    );
    Agents::new(move |_, _| MockResponse {
        stdout: stdout.clone(),
        writes: vec![
            ("prototypes/global-hotkey/README.md".into(), "# 再現\n".into()),
            ("prototypes/global-hotkey/.gitignore".into(), "out/\n".into()),
            ("prototypes/global-hotkey/out/big.bin".into(), "big\n".into()),
        ],
        ..Default::default()
    })
}

#[test]
fn spike_run_commits_only_what_it_wrote_when_the_setting_is_on() {
    let (_d, root) = sample_repo();
    let cfg = std::fs::read_to_string(root.join(".daihon.toml")).unwrap_or_default();
    std::fs::write(root.join(".daihon.toml"), format!("{cfg}\n[commit]\nspikes = true\n")).unwrap();
    std::fs::write(root.join("memo.txt"), "base\n").unwrap();
    commit_all(&root);
    git(&root, &["config", "user.name", "runner"]);
    git(&root, &["config", "user.email", "runner@example.invalid"]);
    // 使う人が index に積んだファイルと、commit していない変更。
    std::fs::write(root.join("notes.txt"), "x\n").unwrap();
    git(&root, &["add", "notes.txt"]);
    std::fs::write(root.join("memo.txt"), "base\nedit\n").unwrap();
    let before = git_out(&root, &["rev-list", "--count", "HEAD"]).trim().parse::<u32>().unwrap();

    let agents = spike_agents("no_go");
    let deps = CliDeps::default().with_agents(agents.factory());
    let (code, out, err) = run_cli(&deps, &["spike", "run", "--root", s(&root), "global-hotkey", "--force", "--json"]);
    assert_eq!(code, EXIT_OK, "{out}\n{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["commit"]["made"], true, "{out}");
    let head = git_out(&root, &["rev-parse", "HEAD"]);
    assert!(head.starts_with(v["commit"]["id"].as_str().unwrap()), "{out}");
    let after = git_out(&root, &["rev-list", "--count", "HEAD"]).trim().parse::<u32>().unwrap();
    assert_eq!(after, before + 1);
    let subject = git_out(&root, &["log", "-1", "--format=%an|%s"]);
    assert!(subject.starts_with("runner|"), "{subject}");
    assert!(subject.contains("kantoku spike run global-hotkey") && subject.contains("no_go"), "{subject}");
    let mut files: Vec<String> = git_out(&root, &["show", "--name-only", "--format=", "HEAD"])
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    files.sort();
    assert_eq!(files.len(), 4, "{files:?}");
    assert!(files.contains(&"daihon/state/spikes/global-hotkey.json".to_string()), "{files:?}");
    assert!(files.contains(&"prototypes/global-hotkey/.gitignore".to_string()), "{files:?}");
    assert!(files.contains(&"prototypes/global-hotkey/README.md".to_string()), "{files:?}");
    assert!(files.iter().any(|f| f.starts_with("daihon/state/findings/f-") && f.ends_with("-global-hotkey-1.json")), "{files:?}");
    let st = git_out(&root, &["status", "--porcelain"]);
    assert!(st.lines().any(|l| l == "A  notes.txt"), "{st}");
    assert!(st.lines().any(|l| l == " M memo.txt"), "{st}");
    assert!(!st.lines().any(|l| l[3..].starts_with("daihon/") || l[3..].starts_with("prototypes/")), "{st}");
}

#[test]
fn spike_run_without_the_setting_records_and_prints_the_command() {
    let (_d, root) = sample_repo();
    let head = git_out(&root, &["rev-parse", "HEAD"]);
    let agents = spike_agents("go");
    let deps = CliDeps::default().with_agents(agents.factory());
    let (code, out, err) = run_cli(&deps, &["spike", "run", "--root", s(&root), "global-hotkey", "--force"]);
    assert_eq!(code, EXIT_OK, "{out}\n{err}");
    assert_eq!(git_out(&root, &["rev-parse", "HEAD"]), head);
    assert_eq!(git_out(&root, &["diff", "--cached", "--name-only"]), "");
    assert_eq!(read_json(&root.join("daihon/state/spikes/global-hotkey.json"))["result"], "go");
    for want in ["git commit", "daihon/state/spikes/global-hotkey.json", "prototypes/global-hotkey/", "spikes = true"] {
        assert!(out.contains(want), "{want}:\n{out}");
    }
}

#[test]
fn an_undecided_spike_run_keeps_the_box_and_commits_only_the_box_when_the_setting_is_on() {
    let (_d, root) = sample_repo();
    let cfg = std::fs::read_to_string(root.join(".daihon.toml")).unwrap_or_default();
    std::fs::write(root.join(".daihon.toml"), format!("{cfg}\n[commit]\nspikes = true\n")).unwrap();
    std::fs::write(root.join("memo.txt"), "base\n").unwrap();
    commit_all(&root);
    git(&root, &["config", "user.name", "runner"]);
    git(&root, &["config", "user.email", "runner@example.invalid"]);
    std::fs::write(root.join("notes.txt"), "x\n").unwrap();
    git(&root, &["add", "notes.txt"]);
    std::fs::write(root.join("memo.txt"), "base\nedit\n").unwrap();
    let findings_before = std::fs::read_dir(root.join("daihon/state/findings")).map(|d| d.count()).unwrap_or(0);

    let agents = spike_agents("undecided");
    let deps = CliDeps::default().with_agents(agents.factory());
    let (code, out, err) = run_cli(&deps, &["spike", "run", "--root", s(&root), "global-hotkey", "--force"]);
    assert_eq!(code, EXIT_OK, "{out}\n{err}");
    let subject = git_out(&root, &["log", "-1", "--format=%s"]);
    assert!(subject.contains("kantoku spike run global-hotkey") && subject.contains("undecided"), "{subject}");
    let mut files: Vec<String> =
        git_out(&root, &["show", "--name-only", "--format=", "HEAD"]).lines().filter(|l| !l.is_empty()).map(str::to_string).collect();
    files.sort();
    assert_eq!(files, vec!["prototypes/global-hotkey/.gitignore".to_string(), "prototypes/global-hotkey/README.md".to_string()]);
    let st = git_out(&root, &["status", "--porcelain"]);
    assert!(st.lines().any(|l| l == "A  notes.txt"), "{st}");
    assert!(st.lines().any(|l| l == " M memo.txt"), "{st}");
    assert!(!st.lines().any(|l| l[3..].starts_with("daihon/") || l[3..].starts_with("prototypes/")), "{st}");
    assert!(!root.join("daihon/state/spikes/global-hotkey.json").exists());
    assert_eq!(std::fs::read_dir(root.join("daihon/state/findings")).map(|d| d.count()).unwrap_or(0), findings_before);
    let short = git_out(&root, &["rev-parse", "--short=7", "HEAD"]);
    for want in ["記録していません", "prototypes/global-hotkey/", "daihon check spike global-hotkey", "--box", short.trim()] {
        assert!(out.contains(want), "{want}:\n{out}");
    }
}

#[test]
fn an_undecided_spike_run_without_the_setting_leaves_the_box_and_prints_the_commands() {
    let (_d, root) = sample_repo();
    let head = git_out(&root, &["rev-parse", "HEAD"]);
    let agents = spike_agents("undecided");
    let deps = CliDeps::default().with_agents(agents.factory());
    let (code, out, err) = run_cli(&deps, &["spike", "run", "--root", s(&root), "global-hotkey", "--force", "--json"]);
    assert_eq!(code, EXIT_OK, "{out}\n{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["outcome"], "undecided", "{out}");
    assert_eq!(v["box"], "prototypes/global-hotkey/", "{out}");
    let next = v["next"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect::<Vec<_>>().join(" ");
    assert!(next.contains("daihon check spike global-hotkey") && next.contains("--box"), "{out}");
    assert_eq!(v["commit"]["made"], false, "{out}");
    let cmd = v["commit"]["command"].as_str().unwrap();
    assert!(cmd.contains("git commit") && cmd.contains("prototypes/global-hotkey/") && !cmd.contains("daihon/"), "{cmd}");
    assert_eq!(git_out(&root, &["rev-parse", "HEAD"]), head);
    assert!(root.join("prototypes/global-hotkey/README.md").is_file());
    assert!(!root.join("daihon/state/spikes/global-hotkey.json").exists());
}

#[test]
fn an_undecided_spike_run_without_a_box_still_fails_and_says_so() {
    let (_d, root) = sample_repo();
    let head = git_out(&root, &["rev-parse", "HEAD"]);
    let agents = Agents::new(|_, _| MockResponse {
        stdout: "KANTOKU_SPIKE_RESULT: undecided\nKANTOKU_SPIKE_EVIDENCE: 見られないので決められない\n".into(),
        writes: vec![("outside.txt".into(), "outside\n".into())],
        ..Default::default()
    });
    let deps = CliDeps::default().with_agents(agents.factory());
    let (code, out, err) = run_cli(&deps, &["spike", "run", "--root", s(&root), "global-hotkey", "--force"]);
    assert_eq!(code, EXIT_FAILED, "{out}\n{err}");
    for want in ["記録していません", "試作の箱はありません", "試作の箱の外のファイルが変わりました（戻していません）", "outside.txt"] {
        assert!(out.contains(want), "{want}:\n{out}");
    }
    assert!(!root.join("outside.txt").exists());
    let (code, out, _) = run_cli(&deps, &["spike", "run", "--root", s(&root), "global-hotkey", "--force", "--json"]);
    assert_eq!(code, EXIT_FAILED, "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["box"], serde_json::Value::Null, "{out}");
    assert_eq!(v["next"], serde_json::json!([]), "{out}");
    assert!(v.get("commit").is_none(), "{out}");
    assert_eq!(git_out(&root, &["rev-parse", "HEAD"]), head);
}

#[test]
fn spike_run_asks_what_to_do_with_an_overdue_spike_before_running() {
    let (_d, root) = sample_repo();
    let path = root.join("daihon/spikes/global-hotkey.md");
    assert!(std::fs::read_to_string(&path).unwrap().contains("deadline: 2099-12-31\n"), "写しに置き換える元の期限の行がある");
    let text = std::fs::read_to_string(&path).unwrap().replace("deadline: 2099-12-31", "deadline: 2020-01-01");
    std::fs::write(&path, text).unwrap();
    let agents = Agents::new(|_, _| MockResponse {
        stdout: "KANTOKU_SPIKE_RESULT: go\nKANTOKU_SPIKE_CRITERION: p1 met\nKANTOKU_SPIKE_CRITERION: p2 met\n\
                 KANTOKU_SPIKE_CRITERION: p3 met\nKANTOKU_SPIKE_EVIDENCE: 3 台の実機で 10 回とも届いた\n"
            .into(),
        ..Default::default()
    });
    // Checked before the strong model is even built: no strong model is needed to be told.
    let (code, out, err) = run_cli(&CliDeps::default().with_agents(no_agents()), &["spike", "run", "--root", s(&root), "global-hotkey"]);
    assert_eq!(code, EXIT_REFUSED, "{out}\n{err}");
    assert!(out.contains("続ける・方式を変える・範囲を縮める"), "{out}");
    let (code, out, _) = run_cli(&CliDeps::default().with_agents(no_agents()), &["spike", "run", "--root", s(&root)]);
    assert_eq!(code, EXIT_REFUSED, "the first one to settle is overdue too: {out}");

    let deps = CliDeps::default().with_agents(agents.factory());
    let (code, out, _) = run_cli(&deps, &["spike", "run", "--root", s(&root), "global-hotkey"]);
    assert_eq!(code, EXIT_REFUSED, "{out}");
    assert!(out.contains("続ける・方式を変える・範囲を縮める"), "{out}");
    assert_eq!(agents.mock.calls().len(), 0);

    let (code, out, err) = run_cli(&deps, &["spike", "run", "--root", s(&root), "global-hotkey", "--force"]);
    assert_eq!(code, EXIT_OK, "{out}\n{err}");
    assert_eq!(read_json(&root.join("daihon/state/spikes/global-hotkey.json"))["result"], "go");
    assert!(notices(&root).is_empty(), "go sends no notice");
}

// ---------------------------------------------------------------------------
// kantoku fix
// ---------------------------------------------------------------------------

/// session-start/s1-c3 fails: its re-run script wants `feature/newest-first`.
fn failing_repo() -> (tempfile::TempDir, PathBuf) {
    let (d, root) = sample_repo();
    let project = Project::open(&root).unwrap();
    let def_hash = project.script.scenario("session-start").unwrap().detail.as_ref().unwrap().steps[0].checks[2].def_hash.clone();
    let rel = project.script_path("session-start", "s1-c3");
    let script = root.join(&rel);
    std::fs::write(
        &script,
        format!(
            "#!/usr/bin/env bash\n{}\nset -euo pipefail\ntest -f feature/newest-first || {{ echo '一覧に作成日時が出ない'; exit 1; }}\necho ok\n",
            script_header("session-start", "s1-c3", &def_hash)
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    record(
        &root,
        "session-start",
        "s1-c3",
        CheckRecord::new(RecordState::Failed, By::Script).evidence(Evidence {
            summary: Some("一覧に作成日時が出ない".into()),
            script: Some(rel),
            exit_code: Some(1),
            log: Some("一覧に作成日時が出ない".into()),
            ..Default::default()
        }),
    );
    commit_all(&root);
    (d, root)
}

fn s1c3(root: &Path) -> serde_json::Value {
    read_json(&root.join("daihon/state/scenarios/session-start.json"))["checks"]["s1-c3"]["result"].clone()
}

fn fix_deps(agents: &Agents) -> CliDeps {
    CliDeps::with_runner(script_watch()).with_agents(agents.factory())
}

#[test]
fn fix_dry_run_files_the_task_only() {
    let (_d, root) = failing_repo();
    let deps = CliDeps::with_runner(script_watch()).with_agents(no_agents());
    let (code, out, err) = run_cli(&deps, &["fix", "--root", s(&root), "--dry-run"]);
    assert_eq!(code, EXIT_OK, "{out}\n{err}");
    let tasks: Vec<PathBuf> = std::fs::read_dir(root.join(".kantoku/tasks")).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(tasks.len(), 1);
    let body = std::fs::read_to_string(&tasks[0]).unwrap();
    for want in ["session-start", "### s1-c3", "- 操作: ", "- 期待: ", "落ちた理由: 一覧に作成日時が出ない", "## 要件", "## ステップ"] {
        assert!(body.contains(want), "missing {want}:\n{body}");
    }
    assert!(out.contains("--dry-run"), "{out}");
    assert_eq!(s1c3(&root)["state"], "failed");
}

#[test]
fn fix_lets_the_developer_add_the_feature_and_the_watch_passes_it() {
    let (_d, root) = failing_repo();
    let agents = Agents::new(|_, _| MockResponse {
        stdout: "KANTOKU_SUMMARY: 一覧に作成日時を足した\n".into(),
        writes: vec![("feature/newest-first".into(), "yes\n".into())],
        ..Default::default()
    });
    let (code, out, err) = run_cli(&fix_deps(&agents), &["fix", "--root", s(&root), "--worker", "claude", "--yes", "--json"]);
    assert_eq!(code, EXIT_OK, "{out}\n{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["outcome"], "resolved", "{v}");
    assert_eq!(v["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(*agents.roles.lock().unwrap(), vec![AgentRole::Developer(WorkerKind::Claude)]);
    let r = s1c3(&root);
    assert_eq!(r["state"], "passed");
    assert_eq!(r["by"], "script");
    let p = &agents.prompts()[0];
    assert!(p.contains("開発役エージェント") && p.contains("s1-c3") && p.contains("を変えない"), "{p}");
}

#[test]
fn fix_lists_only_errors_outside_the_target_as_unverified() {
    // 名指ししない session-handoff のチェックは、モデルなしの見張り直しでモデル待ちになるだけ。
    // 締めの「確かめられなかったチェック」の一覧と `unverified` には出ず、`needs_model` に残る。
    let (_d, root) = failing_repo();
    let agents = Agents::new(|_, _| MockResponse {
        stdout: "KANTOKU_SUMMARY: 一覧に作成日時を足した\n".into(),
        writes: vec![("feature/newest-first".into(), "yes\n".into())],
        ..Default::default()
    });
    let (code, out, err) =
        run_cli(&fix_deps(&agents), &["fix", "--root", s(&root), "--scenario", "session-start", "--worker", "claude", "--yes", "--json"]);
    assert_eq!(code, EXIT_OK, "{out}\n{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["unverified"], serde_json::json!([]), "{v}");
    let needs: Vec<&str> = v["needs_model"].as_array().unwrap().iter().filter_map(|x| x.as_str()).collect();
    assert!(needs.iter().any(|c| c.starts_with("session-handoff/")), "{v}");
}

#[test]
fn fix_asks_before_starting_without_yes() {
    let (_d, root) = failing_repo();
    let agents = Agents::new(|_, _| MockResponse::default());
    let deps = fix_deps(&agents).with_confirm(Arc::new(|q| {
        assert!(q.contains("着手"), "{q}");
        false
    }));
    let (code, out, _) = run_cli(&deps, &["fix", "--root", s(&root), "--worker", "claude"]);
    assert_eq!(code, EXIT_REFUSED, "{out}");
    assert!(out.contains("着手させませんでした"), "{out}");
    assert_eq!(agents.mock.calls().len(), 0);
}

#[test]
fn fix_fails_the_attempt_when_the_developer_edits_the_script() {
    let (_d, root) = failing_repo();
    let agents = Agents::new(|_, _| MockResponse {
        // Grading its own work: the re-run script just exits 0.
        writes: vec![("daihon/state/scripts/session-start/s1-c3.sh".into(), "#!/usr/bin/env bash\nexit 0\n".into())],
        ..Default::default()
    });
    let (code, out, err) = run_cli(&fix_deps(&agents), &["fix", "--root", s(&root), "--worker", "claude", "--yes", "--json"]);
    assert_eq!(code, EXIT_FAILED, "{out}\n{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["outcome"], "script_touched", "{v}");
    assert_eq!(v["files"][0], "daihon/state/scripts/session-start/s1-c3.sh");
    assert_eq!(agents.mock.calls().len(), 1, "the loop stops");
    // The watch did not run: the check is still failed. Kantoku did not revert the file.
    assert_eq!(s1c3(&root)["state"], "failed");
    assert!(std::fs::read_to_string(root.join("daihon/state/scripts/session-start/s1-c3.sh")).unwrap().contains("exit 0"));
    let n = notices(&root);
    assert_eq!(n.len(), 1);
    assert_eq!(n[0]["kind"], "script_guard");
}

#[test]
fn fix_raises_a_stuck_notice_when_every_attempt_fails() {
    let (_d, root) = failing_repo();
    let agents = Agents::new(|_, i| MockResponse {
        stdout: format!("KANTOKU_SUMMARY: 試した {i}\n"),
        writes: vec![(format!("src/try{i}.txt"), "x\n".into())],
        ..Default::default()
    });
    let (code, out, err) = run_cli(&fix_deps(&agents), &["fix", "--root", s(&root), "--worker", "claude", "--yes", "--max-retries", "2"]);
    assert_eq!(code, EXIT_FAILED, "{out}\n{err}");
    assert_eq!(agents.mock.calls().len(), 2);
    assert!(out.contains("2 回試しても通りませんでした"), "{out}");
    let n = notices(&root);
    assert_eq!(n.len(), 1, "{n:?}");
    assert_eq!(n[0]["kind"], "stuck");
    let data = &n[0]["data"];
    assert_eq!(data["trigger"]["type"], "all_attempts_failed");
    assert_eq!(data["attempts"].as_array().unwrap().len(), 2);
    assert_eq!(data["choices"].as_array().unwrap().len(), 3);
    assert!(data["capability"].as_str().unwrap().contains("作業セッションを作り"));
    let fid = data["finding"].as_str().unwrap();
    assert_eq!(read_json(&root.join(format!("daihon/state/findings/{fid}.json")))["kind"], "stuck");
    assert!(out.contains(&format!("sakka consult --finding {fid}")), "{out}");
    // A retry task was filed for the second attempt.
    assert_eq!(std::fs::read_dir(root.join(".kantoku/tasks")).unwrap().filter(|e| e.as_ref().unwrap().path().extension().is_some_and(|x| x == "md")).count(), 2);
}

#[test]
fn fix_with_nothing_failing_does_nothing() {
    let (_d, root) = sample_repo();
    let (code, out, _) = run_cli(&CliDeps::with_runner(script_watch()).with_agents(no_agents()), &["fix", "--root", s(&root), "--scenario", "session-start", "--dry-run"]);
    assert_eq!(code, EXIT_OK);
    assert!(out.contains("落ちている auto のチェックはありません"), "{out}");
}

/// A watch whose strong model writes `body` as the re-run script and answers `verdict`
/// (the merge re-check gets no model, as in the CLI).
fn strong_watch(body: &'static str, verdict: kantoku_core::watch::strong::StrongVerdict) -> (RunnerFactory, Arc<kantoku_core::watch::MockStrongModel>) {
    let model = Arc::new(kantoku_core::watch::MockStrongModel::scripting(body, verdict));
    let m = model.clone();
    let f: RunnerFactory = Arc::new(move |cfg| {
        let r = CoreWatchRunner::new().no_model(cfg.no_model);
        Arc::new(if cfg.no_model { r } else { r.with_strong(m.clone()) }) as Arc<dyn WatchRunner>
    });
    (f, model)
}

fn has_pending_line(out: &str, id: &str) -> bool {
    out.lines().any(|l| l.contains("検証待ち") && l.contains(id))
}

#[test]
fn fix_checks_the_pending_checks_of_the_named_scenario_first_and_judges_without_the_developer() {
    let (_d, root) = sample_repo();
    let agents = Agents::new(|_, _| MockResponse { stdout: "KANTOKU_SUMMARY: x\n".into(), ..Default::default() });
    let (watch, model) = strong_watch("echo ok", kantoku_core::watch::strong::StrongVerdict::Passed);
    let deps = CliDeps::with_runner(watch).with_agents(agents.factory());
    let (code, out, err) = run_cli(&deps, &["fix", "--root", s(&root), "--scenario", "session-start", "--yes", "--max-retries", "1"]);
    assert_eq!(code, EXIT_OK, "{out}\n{err}");
    assert!(has_pending_line(&out, "session-start/s1-c3"), "{out}");
    assert!(!out.contains("落ちている auto のチェックはありません"), "{out}");
    assert!(out.trim_end().lines().last().unwrap().starts_with("判定: merge してよい"), "{out}");
    assert!(model.seen().iter().any(|r| r.check == "s1-c3"), "the strong model checked s1-c3");
    assert!(agents.mock.calls().is_empty(), "the developer is not called");
    assert_eq!(s1c3(&root)["state"], "passed");
}

#[test]
fn fix_goes_into_the_loop_when_a_pending_check_of_the_named_scenario_fails() {
    let (_d, root) = sample_repo();
    let agents = Agents::new(|_, _| MockResponse { stdout: "KANTOKU_SUMMARY: 何も変えていない\n".into(), ..Default::default() });
    let (watch, _model) = strong_watch("echo 'NG: まだ'; exit 1", kantoku_core::watch::strong::StrongVerdict::Failed);
    let deps = CliDeps::with_runner(watch).with_agents(agents.factory());
    let (code, out, err) = run_cli(&deps, &["fix", "--root", s(&root), "--scenario", "session-start", "--yes", "--max-retries", "1"]);
    assert_eq!(code, EXIT_FAILED, "{out}\n{err}");
    assert!(has_pending_line(&out, "session-start/s1-c3"), "{out}");
    assert!(out.lines().any(|l| l.contains("session-start/s1-c3") && l.contains("落ちた")), "{out}");
    assert!(out.trim_end().lines().last().unwrap().starts_with("判定: merge しない"), "{out}");
    assert_eq!(agents.mock.calls().len(), 1);
}

#[test]
fn fix_without_a_model_leaves_the_pending_checks_unverified() {
    for extra in [&["--dry-run"][..], &["--no-model", "--yes"][..]] {
        let (_d, root) = sample_repo();
        let agents = Agents::new(|_, _| MockResponse::default());
        let (watch, model) = strong_watch("echo ok", kantoku_core::watch::strong::StrongVerdict::Passed);
        let deps = CliDeps::with_runner(watch).with_agents(agents.factory());
        let mut args = vec!["fix", "--root", s(&root), "--scenario", "session-start"];
        args.extend_from_slice(extra);
        let (code, out, err) = run_cli(&deps, &args);
        assert!(has_pending_line(&out, "session-start/s1-c3"), "{extra:?}: {out}");
        let lines: Vec<&str> = out.lines().filter(|l| !l.trim().is_empty()).collect();
        let last = lines.last().copied().unwrap_or_default();
        if extra.contains(&"--dry-run") {
            // --dry-run は判定を出さない。終了コードは 0 のまま。
            assert_eq!(code, EXIT_OK, "{extra:?}: {out}\n{err}");
            assert!(!out.lines().any(|l| l.starts_with("判定: ")), "{extra:?}: {out}");
        } else {
            // --no-model は判定を「merge しない」にし、その行で検証待ちを確かめていないと言う。
            assert_eq!(code, EXIT_FAILED, "{extra:?}: {out}\n{err}");
            assert!(last.starts_with("判定: merge しない"), "{extra:?}: {out}");
            assert!(
                last.contains("検証待ち") && last.contains("確かめていない") && last.contains("session-start/s1-c3"),
                "{extra:?}: {out}"
            );
            // 開発役を呼んでいないので、いま落ちるチェックは「落ちるようになった」に数えない。
            assert!(!last.contains("落ちるようになった"), "{extra:?}: {out}");
            assert!(out.contains("修正ループのあいだに落ちるようになったチェック: 無し"), "{extra:?}: {out}");
            // 直前の行は、強いモデルを使える打ち方で打ち直す次の一手。
            let prev = lines[lines.len() - 2];
            assert!(prev.contains("kantoku fix --scenario session-start --yes") && !prev.contains("--no-model"), "{extra:?}: {out}");
        }
        assert_eq!(model.calls(), 0, "{extra:?}");
        assert!(agents.mock.calls().is_empty(), "{extra:?}");
        assert!(!root.join(".kantoku/tasks").exists() || std::fs::read_dir(root.join(".kantoku/tasks")).unwrap().next().is_none(), "{extra:?}: no task");
    }
}

#[test]
fn fix_without_scenario_lists_the_scenarios_with_only_pending_checks() {
    let (_d, root) = sample_repo();
    let path = root.join("daihon/state/scenarios/session-handoff.json");
    let mut v = read_json(&path);
    v["checks"].as_object_mut().unwrap().remove("s2-c1");
    std::fs::write(&path, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    commit_all(&root);
    let (code, out, err) = run_cli(&CliDeps::with_runner(script_watch()).with_agents(no_agents()), &["fix", "--root", s(&root), "--dry-run"]);
    assert_eq!(code, EXIT_OK, "{out}\n{err}");
    assert!(out.contains("落ちている auto のチェックはありません"), "{out}");
    assert_eq!(
        out.lines()
            .filter(|l| l.contains("検証待ち") && l.contains("session-start") && l.contains("session-handoff") && l.contains("kantoku fix --scenario"))
            .count(),
        1,
        "{out}"
    );
    assert!(!root.join(".kantoku/tasks").exists() || std::fs::read_dir(root.join(".kantoku/tasks")).unwrap().next().is_none());
}

#[test]
fn a_named_watch_skipped_for_its_dependencies_says_it_did_not_check_and_what_to_do() {
    let (_d, root) = sample_repo();
    let deps = CliDeps::with_runner(script_watch()).with_agents(no_agents());
    let (code, out, err) = run_cli(&deps, &["watch", "--root", s(&root), "--once", "--no-model", "--force", "--scenario", "session-handoff"]);
    assert_eq!(code, EXIT_OK, "{out}\n{err}");
    let first = out.lines().find(|l| l.starts_with('[')).unwrap();
    let after = first.split_once("] ").unwrap().1;
    assert!(!after.starts_with("合格") && !after.starts_with("不合格") && first.contains("確かめていない"), "{out}");
    assert!(out.contains("session-start/s1-c3"), "{out}");
    let next = out.lines().find(|l| l.contains("--ignore-dependencies")).unwrap();
    assert!(next.contains("kantoku watch") && next.contains("--scenario session-handoff"), "{out}");
    // The skipped run is not remembered as done: the next watch (ignoring dependencies) runs.
    let (_, out2, _) = run_cli(&deps, &["watch", "--root", s(&root), "--once", "--no-model", "--scenario", "session-handoff", "--ignore-dependencies"]);
    assert!(out2.contains("session-handoff/s1-c2"), "{out2}");
}

// ---------------------------------------------------------------------------
// the watch: a check that keeps failing
// ---------------------------------------------------------------------------

#[test]
fn the_watch_raises_one_stuck_notice_per_scenario_for_checks_that_keep_failing() {
    let (_d, root) = failing_repo();
    // s1-c2 fails too (its own re-run script), so two checks of one scenario keep failing.
    let project = Project::open(&root).unwrap();
    let def_hash = project.script.scenario("session-start").unwrap().detail.as_ref().unwrap().steps[0].checks[1].def_hash.clone();
    let rel = project.script_path("session-start", "s1-c2");
    let script = root.join(&rel);
    std::fs::write(
        &script,
        format!("#!/usr/bin/env bash\n{}\necho 'セッションが作れない'; exit 1\n", script_header("session-start", "s1-c2", &def_hash)),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    record(
        &root,
        "session-start",
        "s1-c2",
        CheckRecord::new(RecordState::Failed, By::Script)
            .evidence(Evidence { summary: Some("セッションが作れない".into()), script: Some(rel), exit_code: Some(1), ..Default::default() }),
    );
    // Make the first failures old (failing for hours), as a previous watch left them.
    let st_path = root.join("daihon/state/scenarios/session-start.json");
    let mut st = read_json(&st_path);
    st["checks"]["s1-c3"]["result"]["at"] = serde_json::json!("2026-01-01T00:00:00+09:00");
    st["checks"]["s1-c2"]["result"]["at"] = serde_json::json!("2026-01-01T00:00:05+09:00");
    std::fs::write(&st_path, serde_json::to_string_pretty(&st).unwrap()).unwrap();
    commit_all(&root);
    let w = Watcher::new(
        WatchTarget::new(&root, Some("session-start".into())),
        Arc::new(CoreWatchRunner::new().no_model(true)),
    )
    .skip_unchanged(false);
    let v = match w.tick(&|_| {}).unwrap() {
        TickOutcome::Ran { report } => report.verify.unwrap(),
        other => panic!("{other:?}"),
    };
    assert_eq!(v.stuck_notices.len(), 1, "{v:?}");
    assert!(v.stuck_notices[0].starts_with("session-start（s1-c2・s1-c3）: 落ち続けているため詰まりの知らせを出した"), "{v:?}");
    let n = notices(&root);
    assert_eq!(n.len(), 1, "one notice for the scenario, not one per check: {n:?}");
    assert_eq!(n[0]["kind"], "stuck");
    assert_eq!(n[0]["key"].as_str().unwrap(), "stuck:watch/session-start/20260101T000000");
    assert_eq!(n[0]["data"]["trigger"]["type"], "unresolved");
    // Two watches, each one line listing both checks.
    let attempts = n[0]["data"]["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2, "{attempts:?}");
    assert!(attempts[1]["what"].as_str().unwrap().contains("s1-c2・s1-c3"), "{attempts:?}");
    let failing = n[0]["data"]["failing_checks"].as_array().unwrap();
    assert_eq!(failing.len(), 2, "{failing:?}");
    assert!(failing[0].as_str().unwrap().starts_with("s1-c2: ") && failing[0].as_str().unwrap().contains("セッションが作れない"), "{failing:?}");
    let body = n[0]["body"].as_str().unwrap();
    assert!(body.contains("  落ちているチェック:\n    - s1-c2: ") && body.contains("    - s1-c3: "), "{body}");
    // Once per incident.
    let _ = w.tick(&|_| {}).unwrap();
    assert_eq!(notices(&root).len(), 1);
}

// ---------------------------------------------------------------------------
// fix: the developer reports the cause is on the script side (fix-stop-on-script)
// ---------------------------------------------------------------------------

fn script_cause_agents() -> Agents {
    Agents::new(|_, _| MockResponse {
        stdout: "KANTOKU_SUMMARY: s1-c3 の期待が試験台と食い違う\nKANTOKU_CAUSE: 台本\n".into(),
        ..Default::default()
    })
}

fn stuck_findings(root: &Path) -> Vec<serde_json::Value> {
    let mut v: Vec<serde_json::Value> = std::fs::read_dir(root.join("daihon/state/findings"))
        .map(|d| d.map(|e| read_json(&e.unwrap().path())).filter(|f| f["kind"] == "stuck").collect())
        .unwrap_or_default();
    v.sort_by(|a, b| a["at"].as_str().cmp(&b["at"].as_str()));
    v
}

fn triage(root: &Path, line: &str) {
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(root.join("daihon/triage.md")).unwrap();
    writeln!(f, "{line}").unwrap();
}

#[test]
fn fix_task_asks_for_the_cause_line() {
    let (_d, root) = failing_repo();
    let deps = CliDeps::with_runner(script_watch()).with_agents(no_agents());
    let (code, out, err) = run_cli(&deps, &["fix", "--root", s(&root), "--dry-run"]);
    assert_eq!(code, EXIT_OK, "{out}\n{err}");
    let task = std::fs::read_dir(root.join(".kantoku/tasks")).unwrap().next().unwrap().unwrap().path();
    let body = std::fs::read_to_string(task).unwrap();
    for want in ["原因の欄（必ず書く）", "`KANTOKU_CAUSE: 台本`", "`製品`", "`分からない`", "製品を直しても通らない"] {
        assert!(body.contains(want), "missing {want}:\n{body}");
    }
}

#[test]
fn fix_stops_when_the_developer_reports_the_script_side_and_waits_for_sakka() {
    let (_d, root) = failing_repo();
    let before = s1c3(&root);
    let agents = script_cause_agents();
    let (code, out, err) =
        run_cli(&fix_deps(&agents), &["fix", "--root", s(&root), "--worker", "claude", "--yes", "--max-retries", "3"]);
    assert_eq!(code, EXIT_FAILED, "{out}\n{err}");
    assert_eq!(agents.mock.calls().len(), 1, "the remaining attempts are not run");
    assert!(out.contains("台本の側の食い違い") && out.contains("残りの試行を回さずに"), "{out}");
    assert!(out.trim_end().lines().last().unwrap().contains("merge しない"), "{out}");
    assert_eq!(s1c3(&root), before, "no re-watch");
    let n = notices(&root);
    assert_eq!(n.len(), 1, "{n:?}");
    assert_eq!(n[0]["kind"], "stuck");
    assert_eq!(n[0]["data"]["trigger"]["type"], "developer_reported_script");
    let f = stuck_findings(&root);
    assert_eq!(f.len(), 1);
    let fid = f[0]["id"].as_str().unwrap().to_string();
    assert_eq!(f[0]["kantoku_fix_stop"]["cause"], "script");
    assert!(f[0]["summary"].as_str().unwrap().contains("s1-c3 の期待が試験台と食い違う"));
    let body = n[0]["body"].as_str().unwrap();
    assert!(body.contains("session-start") && body.contains(&format!("sakka consult --finding {fid}")), "{body}");

    // Not picked without --scenario, with the reason; not in the queue.
    let none = CliDeps::with_runner(script_watch()).with_agents(no_agents());
    let (code, out, err) = run_cli(&none, &["fix", "--root", s(&root), "--dry-run"]);
    assert_eq!(code, EXIT_OK, "{out}\n{err}");
    // (The sample also has session-handoff failing; that one is picked instead.)
    assert!(!out.contains("シナリオ: session-start"), "{out}");
    let hold = script_stop::hold(&Project::open(&root).unwrap(), "session-start").unwrap();
    assert!(hold.reason_ja().contains("Sakka の仕分け待ち") && hold.finding() == fid, "{hold:?}");
    let (_, q, _) = run_cli(&none, &["fix", "--root", s(&root), "--queue"]);
    assert!(!q.contains("session-start"), "{q}");
    // Named with --scenario, it runs.
    let (code, out, err) = run_cli(&none, &["fix", "--root", s(&root), "--scenario", "session-start", "--dry-run"]);
    assert_eq!(code, EXIT_OK, "{out}\n{err}");
    assert!(out.contains("タスクを起票しました") && out.contains("シナリオ: session-start"), "{out}");
}

#[test]
fn a_declined_stop_returns_to_the_queue_and_a_second_script_report_waits_for_the_owner() {
    let (_d, root) = failing_repo();
    let agents = script_cause_agents();
    run_cli(&fix_deps(&agents), &["fix", "--root", s(&root), "--worker", "claude", "--yes"]);
    let first = stuck_findings(&root)[0]["id"].as_str().unwrap().to_string();
    triage(&root, &format!("- `{first}` [declined]: 台本の側ではない。期待どおりに作れば通る"));
    let none = CliDeps::with_runner(script_watch()).with_agents(no_agents());
    let (_, q, _) = run_cli(&none, &["fix", "--root", s(&root), "--queue"]);
    assert!(q.contains("session-start") && q.contains("台本の側ではないと仕分けた") && q.contains(&first), "{q}");
    let (code, out, err) = run_cli(&none, &["fix", "--root", s(&root), "--dry-run"]);
    assert_eq!(code, EXIT_OK, "{out}\n{err}");
    assert!(out.contains("順番待ちから session-start を選びました"), "{out}");
    let mut tasks: Vec<PathBuf> = std::fs::read_dir(root.join(".kantoku/tasks")).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|x| x == "md")).collect();
    tasks.sort();
    let body = std::fs::read_to_string(tasks.last().unwrap()).unwrap();
    for want in ["台本の側と報告した", "s1-c3 の期待が試験台と食い違う", "期待どおりに作れば通る", "オーナーの判断待ち"] {
        assert!(body.contains(want), "missing {want}:\n{body}");
    }

    // The developer reports the script side again → stop, owner's decision.
    let again = script_cause_agents();
    let (code, out, err) = run_cli(&fix_deps(&again), &["fix", "--root", s(&root), "--worker", "claude", "--yes"]);
    assert_eq!(code, EXIT_FAILED, "{out}\n{err}");
    assert_eq!(again.mock.calls().len(), 1);
    assert!(out.contains("オーナーの判断待ち"), "{out}");
    let n = notices(&root);
    assert_eq!(n.len(), 2, "{n:?}");
    let body = n[1]["body"].as_str().unwrap();
    assert!(body.contains(&first) && body.contains("期待どおりに作れば通る") && body.contains("オーナーの判断"), "{body}");
    let f = stuck_findings(&root);
    assert_eq!(f.len(), 2);
    let second = f[1]["id"].as_str().unwrap().to_string();
    assert_ne!(first, second);
    assert_eq!(f[1]["kantoku_fix_stop"]["repeat_of"], first.as_str());

    // Declining the new finding does not return it.
    triage(&root, &format!("- `{second}` [declined]: 台本の側ではない"));
    let (_, q, _) = run_cli(&none, &["fix", "--root", s(&root), "--queue"]);
    assert!(!q.contains("session-start"), "{q}");
    let (_, out, _) = run_cli(&none, &["fix", "--root", s(&root), "--dry-run"]);
    assert!(!out.contains("シナリオ: session-start"), "{out}");
    let hold = script_stop::hold(&Project::open(&root).unwrap(), "session-start").unwrap();
    assert!(hold.reason_ja().contains("オーナーの判断待ち") && hold.finding() == second, "{hold:?}");
}

fn script_cause_agents_with(checks: &str) -> Agents {
    let line = format!("KANTOKU_SUMMARY: {checks} の期待が試験台と食い違う\nKANTOKU_CAUSE: 台本（食い違うチェック: {checks}）\n");
    Agents::new(move |_, _| MockResponse { stdout: line.clone(), ..Default::default() })
}

#[test]
fn a_different_mismatch_after_declined_goes_to_sakka_and_an_overlapping_one_to_the_owner() {
    let (_d, root) = failing_repo();
    run_cli(&fix_deps(&script_cause_agents_with("s1-c3")), &["fix", "--root", s(&root), "--worker", "claude", "--yes"]);
    let f = stuck_findings(&root);
    let first = f[0]["id"].as_str().unwrap().to_string();
    assert_eq!(f[0]["kantoku_fix_stop"]["checks"], serde_json::json!(["s1-c3"]));
    assert!(f[0]["summary"].as_str().unwrap().contains("食い違うチェック: s1-c3"), "{}", f[0]);
    triage(&root, &format!("- `{first}` [declined]: 台本の側ではない"));

    // No overlap → a different mismatch: Sakka, not the owner.
    let (code, out, err) =
        run_cli(&fix_deps(&script_cause_agents_with("s1-c2")), &["fix", "--root", s(&root), "--worker", "claude", "--yes"]);
    assert_eq!(code, EXIT_FAILED, "{out}\n{err}");
    assert!(out.contains("違う食い違い") && out.contains("Sakka に渡します") && out.contains(&first), "{out}");
    assert!(!out.contains("オーナーの判断"), "{out}");
    let f = stuck_findings(&root);
    assert_eq!(f.len(), 2);
    let second = f[1]["id"].as_str().unwrap().to_string();
    assert_eq!(f[1]["kantoku_fix_stop"]["different_from"], first.as_str());
    assert!(f[1]["kantoku_fix_stop"].get("repeat_of").is_none());
    let text = format!("{} {}", f[1]["summary"].as_str().unwrap(), f[1]["detail"].as_str().unwrap_or(""));
    assert!(text.contains("s1-c2") && text.contains("違う食い違い") && text.contains(&first) && !text.contains("オーナーの判断"), "{text}");
    assert!(f[1].get("choices").is_none(), "Sakka の仕分け待ちには順番待ちに戻す選択肢を出さない");
    let hold = script_stop::hold(&Project::open(&root).unwrap(), "session-start").unwrap();
    assert!(hold.reason_ja().contains("Sakka の仕分け待ち") && hold.finding() == second, "{hold:?}");

    // Declined again, then an overlapping report → the owner.
    triage(&root, &format!("- `{second}` [declined]: 台本の側ではない"));
    let (code, out, err) =
        run_cli(&fix_deps(&script_cause_agents_with("s1-c2, s1-c3")), &["fix", "--root", s(&root), "--worker", "claude", "--yes"]);
    assert_eq!(code, EXIT_FAILED, "{out}\n{err}");
    assert!(out.contains("オーナーの判断待ち"), "{out}");
    let f = stuck_findings(&root);
    assert_eq!(f[2]["kantoku_fix_stop"]["repeat_of"], second.as_str());
    let hold = script_stop::hold(&Project::open(&root).unwrap(), "session-start").unwrap();
    assert!(hold.reason_ja().contains("オーナーの判断待ち"), "{hold:?}");
}

#[test]
fn the_owner_can_return_an_owner_wait_to_the_queue_from_the_page() {
    let (_d, root) = failing_repo();
    run_cli(&fix_deps(&script_cause_agents()), &["fix", "--root", s(&root), "--worker", "claude", "--yes"]);
    let first = stuck_findings(&root)[0]["id"].as_str().unwrap().to_string();
    triage(&root, &format!("- `{first}` [declined]: 台本の側ではない"));
    // The first report wrote no checks → the same mismatch: the owner.
    run_cli(&fix_deps(&script_cause_agents_with("s1-c3")), &["fix", "--root", s(&root), "--worker", "claude", "--yes"]);
    let f = stuck_findings(&root);
    let owner = f[1]["id"].as_str().unwrap().to_string();
    assert_eq!(f[1]["kantoku_fix_stop"]["repeat_of"], first.as_str());
    // The card offers the choice (daihon-core's `choices`).
    assert_eq!(f[1]["choices"][0]["label"], script_stop::REQUEUE_LABEL);
    assert!(!f[1]["choices"][0]["hint"].as_str().unwrap().is_empty());
    let none = CliDeps::with_runner(script_watch()).with_agents(no_agents());
    let (_, q, _) = run_cli(&none, &["fix", "--root", s(&root), "--queue"]);
    assert!(!q.contains("session-start"), "{q}");

    // What the page's button places (a test fixture standing in for the owner's press).
    let human = serde_json::json!({
        "daihon": 2, "id": "f-20990101-session-start-9", "at": "2099-01-01T00:00:00+09:00", "from": "human",
        "kind": "other", "summary": format!("詰まりの知らせ {owner} の判断: {}", script_stop::REQUEUE_LABEL),
        "scenario": "session-start", "choice": script_stop::REQUEUE_LABEL, "answers": owner
    });
    std::fs::write(root.join("daihon/state/findings/f-20990101-session-start-9.json"), human.to_string()).unwrap();
    assert!(script_stop::hold(&Project::open(&root).unwrap(), "session-start").is_none());
    let (_, q, _) = run_cli(&none, &["fix", "--root", s(&root), "--queue"]);
    assert!(q.contains("session-start") && q.contains("オーナーがページで順番待ちに戻した") && q.contains("f-20990101-session-start-9"), "{q}");
    let (code, out, err) = run_cli(&none, &["fix", "--root", s(&root), "--dry-run"]);
    assert_eq!(code, EXIT_OK, "{out}\n{err}");
    assert!(out.contains("順番待ちから session-start を選びました"), "{out}");
    let mut tasks: Vec<PathBuf> = std::fs::read_dir(root.join(".kantoku/tasks")).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|x| x == "md")).collect();
    tasks.sort();
    let body = std::fs::read_to_string(tasks.last().unwrap()).unwrap();
    assert!(body.contains("オーナーがページで順番待ちに戻し") && body.contains("f-20990101-session-start-9"), "{body}");
}

#[test]
fn an_applied_stop_returns_to_the_queue() {
    let (_d, root) = failing_repo();
    run_cli(&fix_deps(&script_cause_agents()), &["fix", "--root", s(&root), "--worker", "claude", "--yes"]);
    let fid = stuck_findings(&root)[0]["id"].as_str().unwrap().to_string();
    triage(&root, &format!("- `{fid}` [applied] session-start: s1-c3 の期待を直した"));
    let none = CliDeps::with_runner(script_watch()).with_agents(no_agents());
    let (_, q, _) = run_cli(&none, &["fix", "--root", s(&root), "--queue"]);
    assert!(q.contains("session-start") && q.contains("Sakka が台本を直した") && q.contains(&fid), "{q}");
}

#[test]
fn product_or_missing_causes_keep_retrying() {
    for stdout in ["KANTOKU_SUMMARY: x\nKANTOKU_CAUSE: 製品\n", "KANTOKU_SUMMARY: x\n"] {
        let (_d, root) = failing_repo();
        let agents = Agents::new(move |_, _| MockResponse { stdout: stdout.into(), ..Default::default() });
        let (code, out, _) =
            run_cli(&fix_deps(&agents), &["fix", "--root", s(&root), "--worker", "claude", "--yes", "--max-retries", "2"]);
        assert_eq!(code, EXIT_FAILED);
        assert_eq!(agents.mock.calls().len(), 2, "{out}");
        assert!(!out.contains("台本の側の食い違い"), "{out}");
    }
}
