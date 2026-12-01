//! `kantoku daemon …` end to end against the real binary, in a sandbox.

#![cfg(unix)]

mod common;

use std::process::Stdio;
use std::time::Duration;

use common::{stderr, stdout, write_script, ChildGuard, Sandbox};

/// `kantoku daemon run` (foreground) → `daemon status` → `daemon stop`.
#[test]
fn daemon_run_status_stop_round_trip() {
    let sb = Sandbox::new();
    let child = sb
        .cmd()
        .args(["daemon", "run", "--db"])
        .arg(&sb.db)
        .arg("--state-dir")
        .arg(&sb.state)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    let mut guard = ChildGuard(Some(child));

    let st = sb.wait_running(true, Duration::from_secs(10));
    assert_eq!(st["running"], true, "{st}");
    assert_eq!(st["pid"].as_u64(), Some(u64::from(pid)));
    assert!(st["socket_path"].as_str().unwrap().starts_with(sb.state.to_str().unwrap()));
    assert_eq!(st["installed"], false);

    let text = sb.run(&["daemon", "status"]);
    assert!(text.status.success());
    assert!(stdout(&text).contains("稼働中"), "{}", stdout(&text));

    let stop = sb.run(&["daemon", "stop"]);
    assert!(stop.status.success(), "{}", stderr(&stop));
    let exit = guard.wait_timeout(Duration::from_secs(10)).expect("daemon exits after stop");
    assert!(exit.success());
    assert!(!sb.state.join("kantokud.sock").exists(), "socket removed on clean shutdown");

    let after = sb.run(&["daemon", "status"]);
    assert_eq!(after.status.code(), Some(3), "status exits 3 when stopped");
    assert!(stdout(&after).contains("停止中"));
}

/// `kantoku daemon start` spawns a detached `kantoku daemon run`; a second
/// start is a no-op; `stop` shuts it down.
#[test]
fn daemon_start_is_detached_and_idempotent() {
    let sb = Sandbox::new();
    let first = sb.run(&["daemon", "start", "--json"]);
    assert!(first.status.success(), "{}", stderr(&first));
    let v: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(v["running"], true);
    let pid = v["pid"].as_u64().unwrap() as u32;
    sb.remember_pid(pid);
    assert_eq!(v["daemon_binary_path"], v["binary_path"], "started from this CLI binary");

    let second = sb.run(&["daemon", "start", "--json"]);
    let v2: serde_json::Value = serde_json::from_slice(&second.stdout).unwrap();
    assert_eq!(v2["pid"].as_u64(), Some(u64::from(pid)), "no second daemon");
    assert_eq!(v2["already_running"], true, "{v2}");
    let third = sb.run(&["daemon", "start"]);
    assert!(third.status.success());
    assert!(stdout(&third).contains("すでに動いています"), "{}", stdout(&third));
    assert_eq!(sb.status_json()["pid"].as_u64(), Some(u64::from(pid)));

    let stop = sb.run(&["daemon", "stop", "--json"]);
    assert!(stop.status.success(), "{}", stderr(&stop));
    let after = sb.wait_running(false, Duration::from_secs(10));
    assert_eq!(after["running"], false);
    assert!(sb.state.join("kantokud.log").is_file(), "detached daemon logs to the state dir");
}

/// macOS: `daemon install` writes the plist into the redirected LaunchAgents
/// dir and calls the (fake) launchctl; `uninstall` removes it. The real
/// launchctl and ~/Library/LaunchAgents are never touched.
#[cfg(target_os = "macos")]
#[test]
fn daemon_install_uninstall_with_fake_launchctl() {
    let sb = Sandbox::new();
    let log = sb.dir.path().join("launchctl.log");
    let fake = sb.dir.path().join("fake-launchctl");
    // On `bootstrap`, start the daemon the way launchd would (foreground run,
    // detached); everything else is only recorded.
    write_script(
        &fake,
        &format!(
            "#!/bin/sh\necho \"$*\" >> '{log}'\nif [ \"$1\" = bootstrap ]; then\n  '{bin}' daemon run </dev/null >/dev/null 2>&1 &\nfi\nexit 0\n",
            log = log.display(),
            bin = env!("CARGO_BIN_EXE_kantoku"),
        ),
    );
    let mut install = sb.cmd();
    install.env("KANTOKU_LAUNCHCTL", &fake).args(["daemon", "install", "--json"]);
    let out = install.output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["installed"], true);
    assert_eq!(v["running"], true);
    sb.remember_pid(v["pid"].as_u64().unwrap() as u32);

    let plist = sb.agents.join("com.kantoku.test.plist");
    let xml = std::fs::read_to_string(&plist).unwrap();
    assert!(xml.contains("<string>com.kantoku.test</string>"));
    assert!(xml.contains("<string>daemon</string>\n    <string>run</string>"), "{xml}");
    assert!(xml.contains(&format!("<string>{}</string>", sb.state.display())));
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(calls.contains("bootstrap gui/"), "{calls}");
    assert!(calls.contains(plist.to_str().unwrap()));

    let mut uninstall = sb.cmd();
    uninstall.env("KANTOKU_LAUNCHCTL", &fake).args(["daemon", "uninstall", "--json"]);
    let out = uninstall.output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!plist.exists(), "plist removed");
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(calls.contains("bootout gui/"), "{calls}");
    assert_eq!(sb.wait_running(false, Duration::from_secs(10))["running"], false);
}

/// A plist that belongs to another state dir is left alone by
/// stop/uninstall/install.
#[cfg(target_os = "macos")]
#[test]
fn foreign_plist_is_never_touched() {
    let sb = Sandbox::new();
    std::fs::create_dir_all(&sb.agents).unwrap();
    let plist = sb.agents.join("com.kantoku.test.plist");
    let foreign = "<plist><dict><key>ProgramArguments</key><array>\
        <string>/x/kantoku-app</string><string>--daemon</string>\
        <string>--state-dir</string><string>/somewhere/else/state</string>\
        </array></dict></plist>";
    std::fs::write(&plist, foreign).unwrap();

    let st = sb.status_json();
    assert_eq!(st["installed"], false, "not ours");
    let un = sb.run(&["daemon", "uninstall", "--json"]);
    assert!(un.status.success(), "{}", stderr(&un));
    assert_eq!(std::fs::read_to_string(&plist).unwrap(), foreign, "left untouched");
    let inst = sb.run(&["daemon", "install"]);
    assert!(!inst.status.success());
    assert!(stderr(&inst).contains("上書きしません"), "{}", stderr(&inst));
    assert_eq!(std::fs::read_to_string(&plist).unwrap(), foreign);
}
