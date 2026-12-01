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

/// `kantoku-app --daemon` (what the app spawns and the launchd agent runs)
/// still starts the one core daemon: it answers on its socket, reports this
/// binary, hosts no watches yet, and shuts down cleanly.
#[cfg(unix)]
#[test]
fn app_binary_daemon_flag_runs_the_core_daemon() {
    use kantoku_core::daemon::DaemonClient;
    use std::time::{Duration, Instant};

    let dir = tempfile::Builder::new().prefix("ka").tempdir().unwrap();
    let state = dir.path().join("s");
    let mut child = Command::new(env!("CARGO_BIN_EXE_kantoku-app"))
        .args(["--daemon", "--db"])
        .arg(dir.path().join("k.db"))
        .arg("--state-dir")
        .arg(&state)
        .env_remove("DAIHON_NTFY_TOPIC")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let client = DaemonClient::new(&state);
    let started = Instant::now();
    let info = loop {
        if let Ok(info) = client.ping_info() {
            break info;
        }
        if started.elapsed() > Duration::from_secs(10) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("kantoku-app --daemon did not answer");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(info.pid, child.id());
    assert!(info.binary_path.as_deref().unwrap_or_default().ends_with("kantoku-app"), "{info:?}");
    assert!(client.watch_list().unwrap().is_empty());
    client.shutdown().unwrap();
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        if started.elapsed() > Duration::from_secs(10) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("kantoku-app --daemon did not stop");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
