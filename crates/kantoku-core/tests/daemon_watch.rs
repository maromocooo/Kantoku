//! The daemon hosts periodic watches next to plan runs (one daemon for
//! both): add / list / remove over the socket, the watch's scheduler is
//! owned by the daemon, and hosted watches survive a daemon restart.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kantoku_core::daemon::{self, DaemonClient, DaemonOptions, LaunchdConfig};
use kantoku_core::settings::ExecutionMode;
use kantoku_core::watch::host::{RunnerFactory, WatchSpec};
use kantoku_core::watch::{self, RunnerOutput, ScheduleOwner, WatchRequest, WatchRunner, WatchVerdict};

struct MockRunner(AtomicUsize);

impl WatchRunner for MockRunner {
    fn name(&self) -> &str {
        "mock"
    }
    fn run_once(&self, req: &WatchRequest<'_>) -> RunnerOutput {
        self.0.fetch_add(1, Ordering::SeqCst);
        (req.progress)("mock watch ran");
        RunnerOutput::new(WatchVerdict::Passed, "mock: all good")
    }
}

struct Daemon {
    state: PathBuf,
    shutdown: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Daemon {
    fn start(db: &Path, state: &Path, factory: RunnerFactory) -> Self {
        let shutdown = Arc::new(AtomicBool::new(false));
        let opts = DaemonOptions::new(db, state).with_watch_runner(factory);
        let flag = shutdown.clone();
        let handle = std::thread::spawn(move || daemon::serve_with(opts, flag).unwrap());
        let client = DaemonClient::new(state);
        let started = Instant::now();
        while client.ping().is_err() {
            assert!(started.elapsed() < Duration::from_secs(5), "daemon did not come up");
            std::thread::sleep(Duration::from_millis(30));
        }
        Self {
            state: state.to_path_buf(),
            shutdown,
            handle: Some(handle),
        }
    }

    fn stop(mut self) {
        DaemonClient::new(&self.state).shutdown().unwrap();
        self.handle.take().unwrap().join().unwrap();
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let started = Instant::now();
    while !f() {
        assert!(started.elapsed() < Duration::from_secs(5), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(30));
    }
}

#[test]
fn daemon_hosts_periodic_watches_and_restores_them() {
    let dir = tempfile::Builder::new().prefix("kw").tempdir().unwrap();
    let db = dir.path().join("k.db");
    let state = dir.path().join("s");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let runner = Arc::new(MockRunner(AtomicUsize::new(0)));
    let factory: RunnerFactory = {
        let r = runner.clone();
        Arc::new(move |_| r.clone() as Arc<dyn WatchRunner>)
    };

    let d = Daemon::start(&db, &state, factory.clone());
    let client = DaemonClient::new(&state);
    let spec = WatchSpec {
        root: repo.clone(),
        scenario: None,
        interval_secs: 3600,
        skip_unchanged: true,
        daihon_bin: None,
        no_model: true,
        runner: None,
        rehearse: false,
    };
    let added = client.watch_add(spec.clone()).unwrap();
    assert!(added.active);

    // The first tick runs right away and lands in the repository's state.
    wait_for("first hosted tick", || runner.0.load(Ordering::SeqCst) >= 1);
    wait_for("report in state.json", || {
        watch::status(&repo).targets.first().and_then(|t| t.last_report.clone()).is_some()
    });
    let st = watch::status(&repo);
    let t = &st.targets[0];
    assert_eq!(t.last_report.as_ref().unwrap().runner, "mock");
    let sched = t.schedule.as_ref().expect("scheduled");
    assert_eq!(sched.owner, ScheduleOwner::Daemon);
    assert_eq!(sched.pid, std::process::id());

    // A second scheduler for the same target is refused.
    let w = watch::Watcher::new(spec.target(), runner.clone());
    assert!(w.acquire_schedule(ScheduleOwner::Foreground, Duration::from_secs(60)).is_err());

    let status = daemon::inspect_status_with(
        &state,
        ExecutionMode::Daemon,
        &LaunchdConfig {
            label: "com.kantoku.test".into(),
            plist_path: None,
            launchctl: None,
        },
    );
    assert!(status.running);
    assert_eq!(status.watches.len(), 1);
    assert_eq!(status.watches[0].spec.root, repo);

    // Restart: the hosted watch is restored from <state>/watches.json.
    d.stop();
    assert!(!daemon::socket_path(&state).exists());
    wait_for("scheduler released", || watch::status(&repo).targets[0].schedule.is_none());
    let d2 = Daemon::start(&db, &state, factory);
    let client = DaemonClient::new(&state);
    let listed = client.watch_list().unwrap();
    assert_eq!(listed.len(), 1);
    assert!(listed[0].active, "{listed:?}");

    assert!(client.watch_remove(&repo, None).unwrap());
    assert!(client.watch_list().unwrap().is_empty());
    wait_for("scheduler released after remove", || {
        watch::status(&repo).targets[0].schedule.is_none()
    });
    d2.stop();
}
