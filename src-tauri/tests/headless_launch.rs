//! s1-c1 (launch verification): the built desktop app binary starts in
//! headless mode and completes a send / receive with the overseer.
//! (Moved from `crates/kantoku-core/tests/overseer_e2e.rs` because it
//! launches this package's binary.)

use std::process::Command;

const REQUEST: &str = "名前を渡すと挨拶を返す greet CLI が欲しい";

#[test]
fn s1_c1_app_binary_headless_chat_launch_check() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("greet-project");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("README.md"), "# demo\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_kantoku-app"))
        .args(["--headless-chat", "--project", "launch-check", "--db"])
        .arg(dir.path().join("headless.db"))
        .arg("--root")
        .arg(&root)
        .arg(REQUEST)
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["sent"], REQUEST);
    assert_eq!(v["intent"], "dev_request");
    assert_eq!(v["plan_status"], "planning");
    assert!(v["reply"].as_str().unwrap().contains("承認"));
}
