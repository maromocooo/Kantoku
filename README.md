<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/kantoku-logo-dark.png" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/kantoku-logo.png" />
    <img alt="Kantoku" src="docs/assets/kantoku-logo.png" width="320" />
  </picture>
</p>

<p align="center">
  <strong>English</strong> | <a href="README.ja.md">日本語</a>
</p>

# Kantoku

[![CI](https://github.com/maromocooo/Kantoku/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/maromocooo/Kantoku/actions/workflows/ci.yml)

**Kantoku** (*"director"*) is a macOS desktop app (Tauri v2 + React) where a single **overseer agent** acts as your sole conversation partner for autonomous multi-agent software development.

Describe what you want in natural language. When key design forks are undecided, the overseer interviews you up front with selectable options; otherwise it drafts a structured plan with explicit assumptions. Once approved, Kantoku decomposes the scenario into isolated **parallel parts** (git worktrees), dispatches worker agents (`claude` / `codex` / `agy`), runs per-part unit verification, optionally pauses individual parts for your review, merges completed parts, verifies the whole deliverable against real commands and [Daihon](https://github.com/maromocooo/Daihon) scenarios, and delivers a final report with verified usage instructions.

It also persists conversations, design decisions, and glossary terms across projects in a local SQLite database, letting you ask cross-project questions with full source provenance.

Kantoku is one part of the [Gekidan](https://github.com/maromocooo/Gekidan) ecosystem: [Daihon](https://github.com/maromocooo/Daihon) defines the script, [Sakka](https://github.com/maromocooo/Sakka) writes it with you, Kantoku runs and watches the development, and Yakusha (a mode of Kantoku's watcher) plays a persona to try the product.

**Platforms:** the desktop app runs on macOS only; the watcher and the CLI (`kantoku`) also run on Linux.

## Key Features

- **Single Overseer, Multi-Agent Workers**: Talk to one overseer (`claude` / `codex` / `agy` CLI, Anthropic API, or OpenAI API). The overseer inspects your repository read-only when needed (without editing files) and delegates implementation, testing, and documentation to worker CLIs.
- **Pre-Plan Clarification Interview & Plan Assumptions**: Before drafting a plan, the overseer asks high-impact design questions (with selectable recommendations, custom input, or one-click skip) and persists your answers as architectural decisions. Minor assumptions are surfaced on the plan card before approval.
- **Scenario → Parallel Parts Pipeline (`git worktree`)**: Automatically splits scenarios into any number of dependency-ordered parts, develops independent parts concurrently up to a configurable max worker count (`1–16`) inside isolated `git worktree` branches, runs per-part unit tests, supports optional per-part human approval/revision checkpoints, and runs integrated scenario verification after merging.
- **Non-Blocking Blocker Questions**: If a worker gets genuinely blocked on a human decision, only that part pauses in `Needs Input` while independent peer parts keep progressing in parallel.
- **Unified Two-Way Smartphone Notifications (`ntfy`)**: Configure `ntfy` once in Settings to receive pre-plan questions, part review alerts, and "a scenario just passed" notices from the watch on your phone—and answer or approve directly by tapping action buttons or replying from the `ntfy` app.
- **Daihon Alignment & Auto-Fix Loop**: Reads the Daihon script (v1 or v2) with Daihon's shared crate `daihon-core` — no `daihon` executable needed — runs its own watch (the same one as `kantoku watch`) after a plan and in the background, automatically triggers targeted fix rounds when checks fail, and keeps the Daihon view synced. On plan approval it can register the plan in a v1 script (a v2 script is only linked to a matching scenario; write scenarios with `sakka`).
- **One Background Daemon & Live Agent Telemetry**: Optionally run plans inside a single background daemon (started by the app as `kantoku-app --daemon`, by the headless CLI as `kantoku daemon start`, or by `launchd`) so work continues even if you close the window. The same daemon also hosts periodic watches. Track every live agent/subagent instance and filter runtime logs per instance.
- **Headless CLI (`kantoku`)**: Run the daemon and the watcher without the app (also on Linux machines without a screen). See [Headless CLI](#headless-cli-kantoku).
- **Cross-Project Memory & Interactive Context Graph**: Local SQLite store with provenance-backed Q&A and an interactive SVG graph linking Projects, Decisions, Glossary Terms, and Daihon Scenarios.

## Requirements

- Desktop app: macOS 11+, Node.js 20+, Rust (stable, 1.90+), Xcode Command Line Tools
- Headless CLI only: Rust (stable, 1.89+) on macOS or Linux
- Local CLIs on your shell `PATH` (automatically discovered even when launched from Finder/Dock): `claude` (default overseer brain & worker), `codex`, `agy`. The `daihon` command is not needed to run Kantoku (use it to look at progress: `daihon status`).
- Or an Anthropic / OpenAI API key (configured in **Settings** or via `ANTHROPIC_API_KEY` / `OPENAI_API_KEY`)

## Getting Started

```bash
npm install
npm run tauri dev                          # desktop app with hot reload
npm run tauri build -- --bundles app       # release build (.app)
open target/release/bundle/macos/Kantoku.app
```

**Browser-only preview (without Tauri)**: run `npm run dev` and open <http://localhost:1420>. When the Tauri IPC bridge is absent, Kantoku runs on built-in demo data. Append `#parts`, `#graph`, `#memory`, `#daihon`, or `#settings` to open a screen directly.

Local data is stored in `~/Library/Application Support/com.kantoku.desktop/kantoku.db` (override with `KANTOKU_DB_PATH`).

### Try the app with a separate database

To try the app without touching your usual data, point `KANTOKU_DB_PATH` at a new file (use an absolute path; the folder is created if missing):

```bash
KANTOKU_DB_PATH="$HOME/kantoku-try/kantoku.db" npm run tauri dev
# or the built app (launch the binary directly; `open` does not pass the variable on):
KANTOKU_DB_PATH="$HOME/kantoku-try/kantoku.db" target/release/bundle/macos/Kantoku.app/Contents/MacOS/kantoku-app
```

With `KANTOKU_DB_PATH` set, the app does not touch your usual database (`~/Library/Application Support/com.kantoku.desktop/kantoku.db`): it is not opened, written or modified, so its modification time stays unchanged. The new database and its `state/` folder (daemon state, logs) are created next to the path you gave. Delete that folder when you are done. While trying, do not install the `launchd` daemon from **Settings**, since that is shared with your usual setup.

The Rust code is a Cargo workspace: `crates/kantoku-core` (everything that runs without a window), `crates/kantoku-cli` (the headless `kantoku` binary) and `src-tauri` (the desktop app, binary `kantoku-app`). Build output goes to `target/` at the repository root.

> **Upgrading from a build before the split:** the app binary inside `Kantoku.app` is now `kantoku-app` (was `kantoku`). If you had installed the `launchd` daemon, reinstall it once from **Settings** (or `kantoku daemon install`) so the agent points at the new binary.

### Headless Smoke Check

```bash
target/release/bundle/macos/Kantoku.app/Contents/MacOS/kantoku-app \
  --headless-chat --project demo --db /tmp/kantoku-check.db "Build a greeting CLI"
# or, without bundling: cargo run -p kantoku-app -- --headless-chat ...
```

Runs one turn through the same IPC `AppState` and outputs the overseer's reply and plan as JSON (`--provider deterministic` by default, so no login is required).

## Headless CLI (`kantoku`)

`crates/kantoku-cli` builds the `kantoku` binary. It depends only on `kantoku-core` (no Tauri), so it also builds on Linux.

```bash
cargo install --path crates/kantoku-cli        # or: cargo build -p kantoku-cli --release

# The one background daemon (plan runs + periodic watches)
kantoku daemon start | stop | status [--json]   # detached; `status` exits 3 when stopped
kantoku daemon run                              # foreground (what launchd / `start` execute)
kantoku daemon install | uninstall              # macOS launchd user agent

# The watcher, on a bare repository (no database, no app)
kantoku watch  --root ~/projects/xxx --once [--json]        # run once
kantoku watch  --root ~/projects/xxx --once --no-model      # scripts only, no model at all
kantoku watch  --root ~/projects/xxx --once --no-model --ignore-dependencies # also verify scenarios whose dependencies (after:) are not met (one-off watch only)
kantoku watch  --once --scenario <id> --no-model --no-record # re-run scripts, record nothing (for developers)
kantoku watch  --root ~/projects/xxx --interval 15m         # periodic (at least 1m)
kantoku watch  --root ~/projects/xxx --stop
kantoku status --root ~/projects/xxx [--json]

# The build this binary came from, compared with the source now
kantoku build-info [--json]
```

- The daemon uses `--db` / `--state-dir`, else `KANTOKU_DB_PATH` / `KANTOKU_STATE_DIR`, else the desktop app's database, so on macOS the CLI and the app share one daemon. On Linux the default database is `$XDG_DATA_HOME/kantoku/kantoku.db`.
- `kantoku watch` keeps its state in `<repo>/.kantoku/` (the folder ignores itself in Git). It skips a run when the code has not changed since the last completed watch (`--force` runs anyway), and never runs two watches on one repository at once. With `--interval`, a running daemon takes the periodic watch over; otherwise the loop runs in the foreground (`--foreground` forces this).
- The watch reads the repository's Daihon script (v2 `daihon/`, or v1 `scenarios/`) with Daihon's shared crate `daihon-core` and verifies the `[auto]` checks of the scenarios that can be worked on (dependencies met, not declined, detailed), in three tiers: (1) re-run `state/scripts/<scenario>/<check>.sh` without a model (exit 0 passed, 77 cannot run here, else failed); (2) the judge model (`kantoku-judge`, `<repo>/.kantoku/judge.toml`; the built-in heuristic by default); (3) the strong model (an agent CLI, `KANTOKU_STRONG_MODEL=claude|codex|agy|none|cmd:<command>`) for first-time checks, stale scripts, unsure judges and failure diagnosis — it leaves a re-run script that Kantoku runs itself before recording. Each result is written with its evidence (`by: script` / `judge` / `model`) to the script's `state/`; the watch writes nothing else but `.kantoku/`. `[manual]` checks are for people only.
- The watch, spike runs (`kantoku spike run`) and rehearsals (`kantoku rehearse`) run in a copy (snapshot) of the working folder made when they start, uncommitted changes included: the re-run scripts, the strong model and Yakusha work in the copy, so you may keep changing the working folder meanwhile (record human checks, let Sakka rewrite the script, write reports, commit) without waiting and without the result being thrown away. The result is about the contents at the start and is written to the working folder (check records — a human record made meanwhile is kept —, re-run scripts, spike results and boxes `prototypes/<id>/`, rehearsal records and transcripts). Each record the same watch writes to the working folder is also written to the same record in its copy, so the checks that run later in the copy (re-run scripts, the strong model) read what the same watch has recorded so far (the watches in the fix loop too; other changes made in the working folder after the watch started still stay out of the copy). A check whose definition changed meanwhile is recorded with the definition at the start, so it shows as waiting for verification, not passed. When the working folder changed during a watch, the watch says so in one line (the result is about the contents at the start; the next watch checks again), and the next watch does not skip it as unchanged. When the strong model or Yakusha changes files in its own copy, the result is still not used, as before (the watch: repository files; spikes and rehearsals: the script directory), and the change never reaches the working folder. Copies go to `$TMPDIR/kantoku-snapshots/<id>/` (or the folder named by `KANTOKU_SNAPSHOT_DIR`), next to `<id>.json` (whose copy) and `<id>.lock` (held while in use). With Git, a copy is a `git clone --shared` of the repository plus the working files (submodules too; ignored folders such as `node_modules/` are linked, not copied); nothing is added to the working folder's repository (`git worktree list` and `git branch` stay as they are). Builds and tests in a copy get a build folder of their own: a Cargo build folder (an ignored folder with cargo's `CACHEDIR.TAG`, such as `target/`) is cloned copy-on-write into the copy instead of linked (`cp -c` on APFS, `cp --reflink=always` on btrfs or XFS), so what you have already built in the working folder (the executables in `target/release/`, compiled dependencies, test binaries) is reused in the copy without being rebuilt. What a build or test in the copy compiles stays in the copy's own build folder and is removed with the copy, so it is never left behind in the working folder's `target/` after the copy is gone (a test binary built in a copy remembers the copy's paths, and used to make `cargo test` in the working folder fail after the copy was removed, Issue #37). Where the file system cannot clone, or with `KANTOKU_SNAPSHOT_BUILD=link`, the build folder is linked like the other ignored folders (as before: then a build in the copy writes to the working folder's `target/`). A copy is removed when its run ends; the copy of a watch that was killed or stopped is removed by the next watch (or spike run / rehearsal) at the latest. To clean up by hand, remove `$TMPDIR/kantoku-snapshots/` while nothing runs. `KANTOKU_SNAPSHOT=off` turns the copy off (runs work in the working folder, as before).
- When a current re-run script fails (a new failure), the strong model follows the steps again and answers `KANTOKU_VERIFY_CAUSE: product|script|unknown`. Only for `script` (the product meets the definition; the script is stricter than it, or relies on an old output format or the environment) does it leave a rewrite; Kantoku runs the rewrite and replaces the script only if it passes, then records `passed` (`by: script`) with `x-kantoku-script-repair` in the evidence and `repair` in `--json`. The old script is moved to `.kantoku/watch/replaced-scripts/`; a rewrite that fails replaces nothing (`failed`). `product` / `unknown` record `failed` with the diagnosis, as before; `--no-model` never rebuilds.
- To keep rebuilds from loosening checks, the prompt says to check everything in the expectation and nothing beyond it, and a check is rebuilt at most once per watch and not again within its next 2 watches for the same definition (a refused rebuild is `failed` and raises a stuck notice; counts and a log in `.kantoku/watch/repairs.json`). This also works inside `kantoku fix` (`repaired_scripts` in each attempt).
- `--no-model` calls no model; checks that need one are reported as `needs_model` and left unchanged. `--json` prints each check's result (`passed`, `failed`, `skipped`, `needs_model`, `stale_script`, `kept`), `model_calls`, and `skipped_run: true` when the code was unchanged (changes under the v2 `state/` and `.kantoku/` do not count; edits to the script's content do).
- When a one-off watch named with `--scenario <id>` verifies nothing because the scenario's dependencies are not met, its result line starts with neither pass nor fail but says the scenario was not checked (in Japanese), and the exit code stays 0. For each unmet dependency it lists what has not passed (`<scenario>/<check>` for the automatic checks of a scenario, `spike:<id>` for a spike) and prints a next step, `kantoku watch --once --scenario <id> --ignore-dependencies`, to type in the same folder. Such a run is not remembered as a completed watch, so the next one is not skipped as unchanged. A watch of every scenario adds the same ids to the line of each scenario it skipped for its dependencies; its result line and exit code do not change.
- `--no-record` re-runs only the current re-run scripts (of `--scenario`, else of every scenario) and records nothing: no model, no write to the script directory (content or `state/`) or `.kantoku/`, and no watch lock, so a developer inside `kantoku fix` can run it before saying it is done. Each check is printed as passed, failed (exit code and the last output line) or not run (manual, no script, stale script, exit 77), followed by a line saying that no records were changed (the output is in Japanese). The exit code is non-zero when a check failed. `--root` defaults to the current directory.
- Time limit before placing: a script the strong model wrote is run twice in a row before it is placed, and each run is timed (from the start until the script itself ends). When either run takes longer than the time limit before placing — set it with `KANTOKU_PRE_PLACE_TIMEOUT_SECS=60` or `{"pre_place_timeout_secs": 60}` in `.kantoku/scripts.json`; default 60 seconds — the script is not placed and the strong model is asked, within the same watch, to rewrite it, with both times, the limit and the rules on background processes. This counts toward the same 2 rewrites as the lint and the run-twice check (after that: not placed, not passed, a stuck notice).
- Time limit per script: every run of a re-run script (the checks of a new script, the re-run in a watch, `--no-record`) is stopped by Kantoku when it takes longer than the per-script time limit — set it with `KANTOKU_SCRIPT_TIMEOUT_SECS=300` or `{"script_timeout_secs": 300}` in `.kantoku/scripts.json`; default 300 seconds — and fails with a timeout reason that names the limit in seconds (recorded with exit code 124). The environment variable wins over the file. Each script runs in a process group of its own; when the script itself ends, what is left in the group (background processes still holding the output open) is killed and the run is over. The prompt tells the strong model to stop everything it started in the background and never to write a sleep-and-kill watchdog inside a script. When a run before placing leaves processes behind after the script itself ends (processes left behind), the script is not placed even within the time limit: the leftovers are killed and the strong model is asked, within the same watch, to rewrite it with that fact and the rule to stop everything started in the background (counts toward the same 2 rewrites; after that: not placed, not passed, a stuck notice).
- Failure reason line: when a re-run script fails, the watch picks a failure-like line from its output (one whose head is `NG`, `FAIL`, `ERROR` and so on) as the reason. The script rules in the prompt for the strong model (first verification, regeneration and diagnosis alike) ask a failing script to print its cause on one line starting with `NG:` (it may go on or stop right after) and a passing script to print no line starting with `NG:`, so the reason of a newly written script that fails is its cause. Existing scripts are not rewritten.
- A re-run script that calls a real model (an agent CLI or a model API) carries the mark `# kantoku: real-model` on a line of its own near the top (within the first 10 lines). A marked script is run only once — not twice in a row — before it is placed, and gets no second run after a first pass (below), so the real model is not called twice. The prompt tells the strong model to put the mark only on scripts that call a real model. The end of the watch output (and `real_model_scripts` in `--json`) shows how many re-run scripts of the watched scenarios carry the mark, so people can notice too many marks; Kantoku does not judge them.
- Second run after a first pass: when a check whose last record is not passed (none, failed or pending) passes its re-run script, Kantoku runs the script once more right away, without a model, and records passed only when the second run passes too (the watch output says it passed for the first time and is run once more). Right after a new script passed its two runs before placing, there is no third run. When the second run fails, it is taken as the script's fault (it leans on what an earlier run left behind), not the product's: the diagnosis is skipped and the strong model is asked, within the same watch, to rewrite the script with both exit codes, both last output lines and the rule that a script gives the same result however many times it is run (the rewrite goes through the lint and the run-twice check before the old script is moved away and replaced, and counts toward the same 2 rewrites). With `--no-model` it cannot be rewritten, so the check fails with that as its reason instead of passing.
- The agent mark: a re-run script must not drop the agent mark `DAIHON_AGENT` (the environment variable that marks a work agent, where people's checks and approvals are refused). The lint finds four ways of dropping it — `unset DAIHON_AGENT`; `env -u DAIHON_AGENT` (and `--unset`); an empty value (`DAIHON_AGENT=`, `DAIHON_AGENT=""`, `DAIHON_AGENT=''`, before a command, on a line of its own, or as `export DAIHON_AGENT=`); and `env -i` (and `--ignore-environment`) — and a script written that way is rebuilt: a draft is not placed and the strong model is asked, within the same watch, to rewrite it with the offending line and the rule (counts toward the same 2 rewrites). A non-empty value (`DAIHON_AGENT=outer-test sakka write …`) and only reading the mark (`[ -n "${DAIHON_AGENT:-}" ]`) are fine. A check that needs a shell without the mark ends with exit 77 and a one-line reason when `DAIHON_AGENT` is set; the prompt to the strong model says so. Unlike the other lint checks, the mark check also runs on a placed script before it runs (in a watch, in the re-watch inside `kantoku fix`, and with `--no-record`): such a script is never run. With the strong model it is rebuilt within the same watch; without one (`--no-model`, no strong model) the check counts as `needs_model`, and the watch output names the check, says it was not run because it drops the mark, and shows the offending line. A pass recorded with such a script is not trusted (it may have been made where a person's check could be recorded): when the current record is passed, it goes back to pending, never failed, with evidence saying the script drops a mark and naming the script, and the earlier pass stays in the history (the watch output, both the readable form and `--json`, names the check and says it went back to pending because the script drops a mark). Any other record (none, pending, failed) is left as it is, and running the same watch again adds no further record; a watch with the strong model rewrites and re-verifies the check instead. `--no-record` prints it as not run with the same reason. The same lint covers the inside-run mark `GEKIDAN_INSIDE_RUN` (set inside a fix loop or a Sakka run, where the entry points refuse to add work): `unset GEKIDAN_INSIDE_RUN`, `env -u GEKIDAN_INSIDE_RUN` (and `--unset`), an empty value (`GEKIDAN_INSIDE_RUN=`, `GEKIDAN_INSIDE_RUN=""`, `GEKIDAN_INSIDE_RUN=''`, before a command, on a line of its own, or as `export GEKIDAN_INSIDE_RUN=`) and `env -i` are rebuilt the same way, so a developer who runs such a script by hand cannot ask the entry points for more work from inside it. A non-empty value (`GEKIDAN_INSIDE_RUN=kantoku-fix …`) and only reading the mark (`[ -n "${GEKIDAN_INSIDE_RUN:-}" ]`) are fine; a check that needs a shell without it ends with exit 77 and a one-line reason when `GEKIDAN_INSIDE_RUN` is set (the prompt to the strong model says so too).
- `kantoku build-info` prints the commit the binary was built from (unknown without git), the source folder it was built from, the source hash then, the source hash now, and whether the source now is the same, different or cannot be compared (the text output is in Japanese). `--json` prints one object with exactly `name` (`kantoku`), `version` (the same as `kantoku --version`), `commit` (40 hex digits or `null`), `source`, `source_hash` (`sha256:` and 64 hex digits), `source_hash_now` (same form or `null`) and `source_check` (`same` / `different` / `unknown`); the exit code is 0. The source hash covers the path (relative to the source folder) and the contents of every file in the source folder except `.git`, `target/` and what git ignores (outside git: every file except `.git` and `target/`), `.rs` or not — never file times or permissions — so a merge, a branch switch or a stash that only changes times keeps it `same`. Every rebuild puts the hash of the source it was built from into the binary, also when only non-`.rs` files changed.
- `KANTOKU_BUILD_SOURCE=<folder>` makes `kantoku build-info` (and the tool check of `fix`) compare that folder as the source now; `source` shows it. When the folder does not exist, `source_check` is `unknown`, `source_hash_now` is `null` and the exit code stays 0.
- `kantoku daemon start` refuses to start a second daemon. `kantoku status --root R --json` shows the periodic watch (`periodic`: interval, next run, last run and whether the daemon ran it).
- Work agents cannot mark checks: a part whose branch changes the script (content or `state/`) is not merged.
- `launchd` paths can be redirected for sandboxes and tests: `KANTOKU_LAUNCH_AGENTS_DIR`, `KANTOKU_LAUNCHD_LABEL`, `KANTOKU_LAUNCHCTL` (`none` disables `launchctl`).

## Screens

| View | Purpose |
| --- | --- |
| **Chat** | Primary conversation with the overseer. Displays pre-plan clarification cards, interactive plan approval cards (with strategy toggle, max concurrency, per-part checkpoint switch, and assumptions), live execution status bar, per-instance runtime log drawer, cross-project citation cards, and final verified completion reports. |
| **Parts Board** | Visual dashboard for parallel part development: 3-stage pipeline progress, concurrency meter, wave-grouped and Kanban status views, per-part unit test results, diff inspector modal, inline approval/revision feedback, and inline blocker question replies. |
| **Context Graph** | Interactive SVG graph (hierarchical + force layout) visualizing Projects, Decisions, Terms, and Daihon Scenarios (`PASS` / `FAIL` / `BLOCKED` / `DRIFT`), with pan/zoom, filters, keyword search, and a detail inspector. |
| **Memory** | Cross-project search with provenance, architectural decision (ADR) list, project glossary, and manual entry forms. |
| **Daihon & Workers** | Scenario tree with per-check `[x]` / `[!]` / `[ ]` status. For a v2 script: each scenario's line, priority, personas, check progress, the grounds of each check (who recorded it and on what evidence), dependencies still waited for, and declined scenarios with their reasons. **Run the watch now** (Kantoku's own watch, results per check), `[manual]` OK / NG buttons (recorded `by: human`), drift banners, recent `worker_runs`, and plan history. |
| **Settings** | Configure the overseer brain (local CLI / Anthropic API / OpenAI API / deterministic), worker CLIs & models, in-app vs. `launchd` daemon execution, parallel-parts defaults, Daihon integration, and unified `ntfy` smartphone notifications with test push. |

Light and dark themes automatically follow macOS appearance.

## Notices, Human Checks, Spikes and the Judge (no model needed)

These read the repository's Daihon v2 script through `daihon-core` and never call a model. Notices go only to the **test sink** `<repo>/.kantoku/notifications.jsonl` (one JSON per line); nothing is sent outside. The existing `ntfy` push is not used by them.

```bash
kantoku notify --root . --test                 # one fixed-form sample "stuck" notice → test sink; prints where and the text
kantoku manual --root . [--json]               # checks that need a human, per scenario, with reason / operation / expectation / `daihon check …` command
kantoku manual --root . --notify               # notify the list once; again only when it changed
kantoku spike list --root . [--json]           # question, deadline, result, overdue, waiting scenarios; spikes to do first; next actionable scenario
kantoku spike list --root . --notify           # notify overdue open spikes once
kantoku judge --root . [--use local|off|cmd:<command>] [--json]   # show / switch the judge (saved to .kantoku/judge.toml)
kantoku judge log --root . [--json] [--compare <a> <b>]           # judge log summary, or agreement of two judges
```

- `manual` lists `[manual:…]` checks whose scenario has all auto checks passed and that are not yet confirmed, plus pending foundation checks (once the scenario's spikes have a result), plus virtual-test gaps (`daihon check … --fail --gap <auto-check>`).
- A stuck notice (design memo 6.2) has a fixed form: the blocked capability (the scenario line), what was tried and why it failed, the suspected cause with its confidence, the three choices (another approach / narrow the scope / drop it) with their impact, and the work still moving. When a part exhausts its attempts in the orchestrator, Kantoku writes one such notice and places the same content as a Sakka finding (`state/findings/`, kind `stuck`), with `sakka consult --finding <id>` in the text. The same stuck is notified only once; other parts keep running. Settings: `<repo>/.kantoku/notices.json`, e.g. `{"stuck": {"enabled": true, "unresolved_minutes": 120}}`.
- Sent notices are remembered in `<repo>/.kantoku/notices/sent.json`.


## Agent Runs: Rehearsal, Spikes and the Fix Loop

These call an agent CLI. Yakusha and spikes use the strong model chosen with `KANTOKU_STRONG_MODEL` (`claude` default, `codex`, `agy`, `none`, `cmd:<command>`); the developer of `fix` is `--worker` (or `KANTOKU_WORKER`, default `claude`; same values). Exit code `5` means a condition was not met and nothing ran (checked before any model is prepared).

```bash
kantoku rehearse --root . <scenario> [--persona <id>] [--force] [--json]   # Yakusha plays the persona; records the rehearsal and its findings
kantoku spike run --root . [<spike>] [--force] [--json]                    # default: the spike to settle first; go / conditional / no-go with evidence
kantoku fix --root . [--scenario <id>] [--dry-run] [--yes] [--max-retries 3] [--worker claude|codex|agy|cmd:<command>] [--no-model] [--json]
kantoku fix --root . --queue | --enqueue <id> | --dequeue <id> [--json]  # see the fix queue, put a scenario to build on it, take one off (refused with GEKIDAN_INSIDE_RUN; DAIHON_AGENT alone is accepted)
kantoku watch --root . --once --rehearse                                   # rehearse after the checks when a scenario's auto checks all pass
```

- `rehearse` shows Yakusha only the persona file and the scenario's line and overview (`daihon_core::yakusha_context`); never the steps, requirements, checks, state or `spec.md`. It refuses until the scenario's auto checks all pass and the persona is approved (`daihon approve persona <id>`). The result goes to the scenario state (`rehearsals`), findings to `state/findings/` (`from: yakusha`) → `sakka consult --finding <id>`. Automatic rehearsals after a watch are off by default: `.kantoku/rehearse.json` `{"auto": true}` or `kantoku watch --rehearse` (never with `--no-model`).
- `spike run` gives the question, criteria and deadline, asks to test under real conditions and to keep the prototype in `prototypes/<spike>/`, and records the verdict with `record_spike`. No-go / conditional also places a finding (`spike-result`) and one notice in the test sink → `sakka consult --spike <id>`. An overdue open spike asks you to continue, change the approach or narrow it first (`--force` continues).
- `fix` (successor of `daihon fix`) files a task in `.kantoku/tasks/` (the worker context plus each failing check's operation, expectation and reason; `--dry-run` stops here), asks, lets the developer work, then re-runs the watch on that scenario, up to `--max-retries`. If the developer changed the script location (the script directory: content, check definitions, `state/` and its re-run scripts) or the original location (see below), that attempt is disqualified whatever a watch would say: the watch is not run (nothing is recorded as passed), the changed files are printed as the reason, a `script_guard` stuck notice listing them is written to `.kantoku/notifications.jsonl`, the loop stops and the verdict is "do not merge" (exit code non-zero); Kantoku does not revert the files. Changes anywhere else (e.g. a copy of a sample the loop works on) are the product and are watched as usual. The task tells the developer these rules, and how to run `kantoku watch --once --scenario <id> --no-model --no-record` before finishing, with the checks split into those its re-run scripts can check and those they cannot (no script, stale script, manual) with reasons.
- When the scenario named with `fix --scenario <id>` has no failing automatic check but has pending ones (no record, or a record made for an older definition), `fix` checks those first with the strong model, before calling the developer and even when its dependencies are not met, and prints each as `<scenario>/<check>` marked as pending (the output is in Japanese). If one fails, the fix loop runs as usual (developer, then re-watch). If all pass, the developer is not called and the whole script is re-checked without models for the verdict, as at the end of a fix loop. With `--no-model` or `--dry-run`, or when no strong model is set (`KANTOKU_STRONG_MODEL=none`), the pending checks are left unchecked: the developer is not called, `--dry-run` files no task, and the output lists the checks left pending as `<scenario>/<check>`. With `--dry-run` no verdict is printed and the exit code stays 0. Otherwise the whole script is re-checked without models as usual (checks that were already failing before the loop are listed as such and queued for the fix loop, as before), but the verdict is "do not merge" (exit code non-zero): the verdict line comes last with the same head as before, says that pending checks were left and not verified, and names them as `<scenario>/<check>`; the line right before it is the next step, `kantoku fix --scenario <id> --yes` run again with a strong model (without `--no-model`). In `--json`, `merge` is `blocked`, `merge_reason` names the pending checks and `rechecked` is `true`. Other verdicts do not change: pending checks verified with the strong model that all pass, and pending checks outside the named scenario. A pending check of the named scenario left after the developer fixed its failing checks now makes the verdict "do not merge" too (see below). `fix` without `--scenario` still picks only scenarios with failing checks; when none has one, it prints one line listing the scenarios with pending automatic checks and how to run `kantoku fix --scenario <id>`.
- The original location is where the tool repository keeps the originals of its test beds and samples. It differs per product, so each repository decides it in one place, `.kantoku-guard.json` at the repository root (paths relative to the repository root; folders or files, also inside a git submodule). Commit this file: it is tracked by git, so a clone of the repository gets the same rule. A local-only `.kantoku/guard.json` in the same format is also read and merged (it does not reach a clone when `.kantoku/` is not tracked):

  ```json
  { "original_dirs": ["testbed"] }
  ```

  Without either file there is no original location (the script directory is always guarded). Changes are found by comparing `git status` before and after the attempt, and a dirty submodule is looked into, so editing `tool/examples/sample-cli` inside a submodule `tool` is reported as that file. The file is read before the developer starts, so changing it during an attempt does not help. Paths outside the repository (another repository's samples) cannot be listed; guard them in that repository. When every attempt fails, a stuck notice is raised. The watch also raises one when a check keeps failing for `unresolved_minutes`: one notice per stuck scenario (capability), listing its failing checks in the body; it is deduplicated per scenario.
- The developer's process carries a mark, the environment variable `DAIHON_AGENT=kantoku-developer` (a `cmd:` fake developer gets it too). From an environment with the mark (a non-empty `DAIHON_AGENT`), `daihon check` and `daihon approve` refuse with a reason saying the developer cannot record (non-zero exit) and leave the state as it is; a page served there (`DAIHON_AGENT=kantoku-developer daihon view --serve`) refuses the record buttons' `POST /record` with 403 and a JSON reason (`{"ok":false,"error":"…"}`). The watcher's re-run scripts never get the mark (it is removed even inside a `kantoku watch --once --no-record` the developer started).
- Records a human makes with `daihon check`, `daihon approve` or the page's buttons while the developer is working are not counted as changes to the script location, and the attempt is recorded by its watch results. After writing a human record, Daihon appends the hash of the written file to `daihon/human-records.log` inside the git directory; Kantoku treats a changed state file as a human record only when its current content matches a line appended during the attempt. An attempt that rewrites state files directly is disqualified as before, even if what it wrote says `by: human` (outside git there is no log, so human records count as changes too).
- When `fix` gets its scenario to pass, it re-checks the whole script without models (scenarios with unmet dependencies included; results are recorded as the watcher's) and ends with either "OK to merge" or "do not merge" (the verdict line is printed in Japanese). Failing checks are split into those that started failing during the fix loop and those already failing before it (manual ones included), each with a one-line reason; any of the former means "do not merge". Checks with no or a stale re-run script are not counted as failures but listed apart as needing a model, with their count and ids. When the scenario does not pass, nothing else is re-checked and the verdict is "do not merge" with the reason. The exit code is 0 only when it is OK to merge; `--json` adds `merge` (`ok`/`blocked`), `merge_reason`, `rechecked`, `newly_failed`, `already_failed`, `needs_model` and `failures` (reasons). Kantoku never merges by itself.
- After that whole-script recheck, if any automatic check of the fix loop's scenario (the one named with `--scenario`, or the one picked from the fix queue) has not passed — failing, pending (no record, or a record made for an older definition), or could not be verified because the watch hit an error — the verdict is "do not merge" (exit code non-zero) whatever the reason, whether or not the developer was called and whether or not a strong model was available. The verdict line names each such check as `<scenario>/<check>`, with the word for pending or could not be verified (in Japanese) on those that are not failing, and the line right before it is the next step with `kantoku fix --scenario <id>`. Manual checks are not counted (they stay in the list of human checks), and pending checks outside that scenario and checks already failing before the loop are handled as before. The output also ends with a list of unverified checks: each automatic check that the watches inside the fix loop (the check after the developer and the whole-script recheck) could not verify, including those outside the scenario, one per line as `<scenario>/<check>` with the reason when known (for example, no strong model was used, or the re-run script held an absolute path and was not placed). The list is left out when there are none, and checks outside the scenario do not change the verdict. In `--json`, `merge` is `blocked`, `merge_reason` names those checks, and `unverified` holds the list (`check` and `reason` for each; `reason` is `null` when unknown; an empty list when none).
- Before the verdict line (and the next-step line), `fix` prints two lists as hints for the reader; the verdict does not change. First, the automatic checks of its scenario that already passed before work started (a pass record with an unchanged definition, so they prove nothing about the fix) and, on a separate line, those that were unchecked before work started and passed for the first time in the watch after the work, both as `<scenario>/<check>`. Among the checks that already passed, those added or changed this time (in the records from before work started, the first record with the current definition hash is newer than the `at` of the last-merge baseline `.kantoku/merged-baseline.json`, read before this fix loop rewrites it; with no readable baseline nothing is marked) get the mark `(added or changed this time)` after the id (printed in Japanese), and if there is at least one, a sentence asks you to make sure they tell the state before the fix from the state after it, since they passed before the fix. Second, the existing docs and tests among the uncommitted changes in the working tree, one line per file with `+<added> -<removed>`. Docs are names starting with `README`, `.md` files outside the script directory and files under `docs/`; tests are files under `tests/` or `test/` and names containing `_test.`, `.test.` or `_spec.` or starting with `test_`. Files inside submodules are listed by their path from the parent. New files and files inside the script directory or `.kantoku/` are not listed. Existing files that are neither docs nor tests by name and place are also listed as tests inside source when the change removed or changed test lines in them. Test lines inside source are a heuristic: in Rust, lines inside a `mod` marked `#[cfg(test)]` or a function marked `#[test]` in the original file, and in any language, lines containing `assert`. A file is listed only when one of its removed lines is such a line; files with only added lines are not listed. An empty list says so. `--json` adds `passed_before`, `passed_before_new` (the checks added or changed this time; an empty array if none), `unchecked_before` and `changed_existing` (`path`, `kind` (`doc`/`test`/`source_test`), `added`, `removed`). `source_test` is a heuristic that looks at `#[cfg(test)]`, `#[test]` and `assert`, so some ways of writing tests are not caught. The verdict only says that the checks of the script passed; it does not look at the contents of the diff, so read the diff before you merge.
- Before the whole-script recheck for the verdict, `fix` compares each tool's binary with its source now by contents (`build-info`): this `kantoku` itself, and the `daihon` and `sakka` on `PATH`, asked with `build-info --json`. Only tools whose `source` lies inside the fix loop's repository root (real paths) are compared, that is, when the loop is building that tool; tools whose source is elsewhere, and tools not on `PATH`, print nothing and do not count. If any compared tool is `different`, the recheck is not run, one line names the tools that differ from their source, the next-step line says to rebuild and run `kantoku fix --scenario <id> --yes` again, and the verdict is "do not merge" with the tool names in it; Kantoku never rebuilds the tools itself. When all are `same`, one line before the verdict names them with the first 7 digits of their commit; a tool on `PATH` that does not answer `build-info --json` (an older version), or one inside the root whose `source_check` is `unknown`, gets a line saying it cannot be compared. Neither changes the verdict. `--json` adds `tools` (`name`, `commit`, `source`, `source_check` for each tool compared or not answering; `commit` and `source` are `null` for a tool that does not answer; an empty list when none applies), and `rechecked` stays `false` when the recheck was not run.
- Before and after each attempt of the developer, `fix` notes, for the git repository at the root and for each submodule in it, the HEAD commit, the number of stash entries and the number of HEAD reflog entries. When the HEAD commit differs, the stash count differs or the HEAD reflog grew, the closing part prints one line per repository, with the attempt number, before the verdict line and the next-step line (the root is `.`, a submodule is its path from the parent; the line has the first 7 digits of HEAD before and after when it moved, the stash count before and after when it differs, and the text of the new reflog entries, such as `reset: moving to HEAD`). The developer must not use git stash, git reset or git clean, so this tells you when that rule was broken; it does not change the verdict and does not disqualify the attempt. `--json` adds `git_moves` (per moved repository and attempt: `attempt`, `repo`, `head_before`, `head_after` (40 hex digits), `stash_before`, `stash_after`, `reflog` (array of the new reflog entry texts); an empty array when nothing moved).
- While changes of an earlier fix loop are left unmerged in the working tree, "already failing" is judged against two points: the start of this fix loop and the last merge (the start of the last fix loop that found no unmerged changes; Kantoku keeps what was failing then in `.kantoku/merged-baseline.json`). Only checks failing at both points count as already failing; any other failing check counts as started failing during the fix loop, so the verdict is "do not merge" and the check is not put into the fix queue. This keeps a check broken by an earlier, unmerged loop from passing as "already failing" in the next one. When the last merge was used as a base, one line says so with its date and time (`merged_base_at` in `--json`). Unmerged changes are what `git status` shows (uncommitted edits and untracked files) except the script's state (`state/`, or the whole scenario directory for a v1 script) and the runtime directories of Kantoku and Daihon (`.kantoku/`, `.daihon/`) and the other paths the watch ignores (`.agents/`, `.claude/`, `target/`, `node_modules/`, `.daihon.toml`, `AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, `.gitignore`). With no unmerged changes (the earlier loop's changes were merged), or outside git, only the start of this fix loop is the base, as before.
- Automatic checks the re-check finds already failing before the fix loop put their scenario into the fix queue (`state/fix-queue.json` in the script; format owned by daihon-core), whether or not merging is OK, and the fix says so. A scenario is queued once. `kantoku fix --root . --queue` lists, in queue order, each scenario's one-line summary, failing checks with reasons and when it was queued (or says the queue is empty). `fix` without `--scenario` takes the oldest queued scenario first and says so. A scenario leaves the queue once none of its queued checks is failing (passed in a watch, definition changed, declined); filing a task does not remove it. While the queue is not empty, `kantoku manual` and the progress section of `daihon view` show its size (not counted as human checks).
- `kantoku fix --root . --enqueue <id>` puts a scenario you want built on the fix queue with the reason build (`reason: build`) and the time, and says so in one line; a scenario already queued is not added twice (it says so, exit code 0). It refuses, listing every reason, with a non-zero exit code and the queue unchanged, a scenario that is not in the list, is declined, has no detail, has unmet dependencies (named), uses a persona that is not approved (named), or is already done (passed, or waiting for people's checks). `kantoku fix --root . --dequeue <id>` takes a scenario off the queue whatever its reason; a scenario not in the queue is reported with a non-zero exit code. Neither is accepted where the inside-run mark `GEKIDAN_INSIDE_RUN` is set (non-empty): both refuse with a reason naming `GEKIDAN_INSIDE_RUN`, a non-zero exit code and the queue unchanged, so an agent started inside a fix loop or a Sakka run cannot add work for itself. Kantoku puts `GEKIDAN_INSIDE_RUN` on the developer it starts (the parent's value if it has a non-empty one, otherwise `kantoku-fix`), next to the agent mark `DAIHON_AGENT`. The agent mark `DAIHON_AGENT` alone (an agent called from outside, such as a secretary) is accepted. Each line of `--queue` shows why the scenario is there (to build, or already failing; the output is in Japanese), and each `--json` item has `reason` (`build` or `failing`). A scenario queued to build stays through watches until it is done (passed, or waiting for people's checks), declined or taken off; `fix` without `--scenario` picks the oldest queued scenario, including those to build (then the task asks the developer to make its unverified automatic checks pass as well).
- The developer's report must carry a cause line, separate from `KANTOKU_SUMMARY`: `KANTOKU_CAUSE: product`, `KANTOKU_CAUSE: script` or `KANTOKU_CAUSE: unknown` (the Japanese values listed in [README.ja.md](README.ja.md), which the task asks for, are read too; the last such line counts). Product: fixing the product makes the checks pass. Script: the check definitions, the re-run scripts or the originals of the test bed disagree with the product, so fixing the product cannot make them pass (say where and how in `KANTOKU_SUMMARY`). Unknown: cannot tell. A report without the line is treated as unknown. The task filed by `fix` explains this; `cause` is in each attempt of `--json`.
- With script, the developer can name the checks that disagree on the same cause line: `KANTOKU_CAUSE: script (checks: s2-c1, s2-c2)` (the Japanese form in [README.ja.md](README.ja.md) is read too; separate several with a comma, ASCII or Japanese). The task filed by `fix` shows this form. The named checks appear in the stuck notice and the finding when `fix` stops (and in the finding's mark as `checks`).
- When the developer's cause is script, `fix` stops right after that attempt without the re-watch and without the remaining attempts, says the developer reported a mismatch on the script side, and ends with "do not merge" (exit code non-zero). It hands the stop to Sakka as stuck: one stuck notice in the test sink (`.kantoku/notifications.jsonl`, same form as other stuck notices, no notice settings needed) and the same content as a finding (`kind: stuck`, marked `kantoku_fix_stop`), both with the scenario, the developer's report of where and how it disagrees, and `sakka consult --finding <id>`. Product, unknown or no cause line keep the old behaviour: re-watch, and the next attempt while it fails, up to `--max-retries`.
- A scenario stopped this way waits for Sakka's triage: `fix` without `--scenario` does not pick it and prints why (waiting for Sakka's triage, with the finding id), and it is not in `--queue`. When Sakka triages the finding in `triage.md` as `[declined]` (not the script side; the reason is the row's note) or `[applied]` (Sakka fixed the script), the scenario goes back into the fix queue either way: `kantoku fix --queue` lists it with why it returned (Sakka declined it / Sakka fixed the script, and the finding id), and the next task tells the developer the earlier report and Sakka's triage note.
- After a `[declined]` return, if the developer reports script again before the scenario passes, `fix` stops the same way and the new notice and finding add that Sakka had declined it, the earlier finding id, Sakka's reason, and that the owner must decide. That scenario then waits for the owner: even if Sakka triages the new finding as `[declined]`, it does not return to the queue and `fix` without `--scenario` prints that it waits for the owner's decision with the finding id (`[applied]` returns it as above). The task after a `[declined]` return says this.
- Which way such a repeated script report goes depends on the checks named on the cause line. If the checks it names share none with the earlier finding's, it is a different mismatch: `fix` stops and leaves a notice and a finding as for a first script report, they say it is a different mismatch from the earlier finding (with that finding's id and both sets of checks), and the scenario waits for Sakka's triage, not for the owner. If they share at least one check, or either report names no checks, it is the same mismatch and goes to the owner as above.
- A finding that waits for the owner offers, on its decision card on the `daihon view --serve` page, a choice labelled in Japanese "return it to the fix queue" (the label is shown below as it appears on the page) with a one-line note of what it does (the finding carries it in daihon-core's `choices`).

  ```text
  修正ループの順番待ちに戻す    # the decision card's choice: puts the scenario back into the fix queue
  ```

  Pressing it places, like the other choices, one finding (`from: human`) holding the chosen text and the original finding id, leaves the script's content unchanged, and removes the card. The scenario then goes back into the fix queue: `kantoku fix --queue` lists it with why (the owner returned it from the page, and the finding ids), `fix` without `--scenario` picks it, and the task says the owner returned it from the page.
- A scenario waiting for Sakka's triage or for the owner's decision still runs when named with `--scenario <id>`: `fix` says it is waiting but runs it because it was named.
- `spike list` tells a no-go spike apart from one still open: the waiting scenario says that the spike is no-go and that an alternative approach or dropping the scenario must be decided, with `sakka consult --spike <id>`, instead of "waiting for the result"; a conditional one shows its conditions and the same pointer.
- Transcripts of agent runs are kept under `.kantoku/` (not in git).

### An external command instead of a model (`cmd:`)

`KANTOKU_STRONG_MODEL`, `KANTOKU_WORKER` and `fix --worker` also take `cmd:<command line>` (like `kantoku judge --use cmd:…`): to watch the first verification, rehearsals, spikes, the fix loop and the script guard with a fake command and no real model, or to plug in a local model. The daemon reads `KANTOKU_STRONG_MODEL` from its environment as before.

- The line is split like a shell would (quotes), but no shell runs it. It starts in the repository root.
- The prompt comes on stdin; the same text is in the file `$KANTOKU_PROMPT_FILE`, and the root in `$KANTOKU_ROOT`.
- Stdout is the answer: print the same `KANTOKU_…:` lines the prompt asks for. Files it writes count as the agent's changes (writing the script directory makes the answer unusable / the fix attempt fail).
- It is killed after the agent timeout. Its name (`cmd:<file name>`) is recorded as `actor`.

```bash
KANTOKU_STRONG_MODEL="cmd:$PWD/fake-model.sh" kantoku watch --root . --once     # first verification → re-run script → by: script
KANTOKU_WORKER="cmd:$PWD/fake-model.sh" kantoku fix --root . --yes
```

A minimal `fake-model.sh` (make it executable):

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

### The daemon runs the fix queue (`kantoku auto-fix`)

By default the daemon never runs a fix loop by itself. Enable a repository and the one daemon on the machine runs that repository's fix queue (`state/fix-queue.json`), one fix loop at a time, within the limits the owner sets:

```sh
kantoku auto-fix --enable [--root REPO] [--worker cmd:<command line>] [--max-retries N]
kantoku auto-fix --disable [--root REPO]
kantoku auto-fix --release <SCENARIO> [--root REPO]   # reset its failed runs to 0, choose it again
kantoku auto-fix --resume                             # lift a stop of the whole daemon
kantoku daemon status [--json]                        # auto_fix: limits, day, runs_today, stopped, repos
```

- Without `--root`, the current directory is the target. Without `--worker`, the fix loop uses the daemon's `KANTOKU_WORKER` (else the default developer). The registration lives in the daemon state dir: it works while the daemon is stopped and survives a restart.
- Limits go in one file per machine, `<daemon state dir>/auto-fix.json`: `runs_per_day` (fix loops started per day, all repositories together), `run_time` (time for one fix loop), `poll` (how often the queue is read; default `5m`) and `agent_limit_patterns` (lines in the developer's output that mean the agent's usage limit). Durations are written as `40s`, `20m` or `1h`. Without the file, or without `runs_per_day` or `run_time`, nothing runs (reason `no_limits`). Edits take effect at the next poll, without a restart.
- Before a run the daemon waits while the working tree has uncommitted changes (`dirty`; the script's `state/`, `.kantoku/` and `.daihon/` do not count) and never reverts them.
- When a run leaves changes behind and the working tree is on the `dev` branch of a repository without submodules, the daemon commits them to a per-scenario branch cut from the tip of `dev`, `auto-fix/<SCENARIO>` (if the name is taken, `auto-fix/<SCENARIO>-2`, `-3`, ...; it never overwrites or deletes a branch), then puts the working tree back on the tip of `dev`. Uncommitted changes to the script's `state/` that were there when the run started (a record a person made on the page, for example) stay out of that commit and stay in the working tree.
  - The verdict is "merge OK" and the closing list is empty (no check added or changed in this run that already passed before it, no existing doc or test changed by the developer, no change from before the fix loop, no git moves, and no tool that differs from its source or cannot be compared), and all automated checks of the run's scenario pass: the daemon merges the branch into `dev` with a non-fast-forward merge (`data.reason` `merged`, outcome `merged`).
  - Whether all automated checks of the run's scenario pass is a condition separate from the verdict and the closing list: the daemon counts it itself from the script's state at the end of the fix loop (it does not read the verdict text). Manual checks are not counted, and checks outside the scenario (including unverified checks outside it in the closing part) are no reason to hold back. If even one automated check of the scenario has not passed (failing or pending), nothing is merged whatever the verdict: as with a "do not merge" verdict, the changes stay on the branch and the run counts as a failed run (`data.reason` `merge_blocked`, outcome `kept`). The notice lists those checks as `<scenario>/<check>` in `data.unpassed` and in its body. `.auto_fix.repos[].last.unpassed` in `kantoku daemon status --json` is the array of the scenario's automated checks that had not passed in that run (an empty array when all pass, `null` when the run did not count them).
  - The verdict is "do not merge" (or `run_time`): the changes stay on the branch and the daemon goes on to the next scenario (outcome `kept`). Failed runs are counted as below.
  - The verdict is "merge OK" but the closing list shows something: nothing is merged; the changes stay on the branch and the run waits for the owner's decision (`data.reason` `owner_decision`, outcome `decision`; not counted as a failed run). The daemon puts a `kind: stuck` finding in the script's `state/findings/` whose summary and detail name what the closing list showed and the branch, with three choices in its `choices` key. The page (`daihon view --serve`) shows it under the decisions of "what you need to do" with three buttons: merge into dev (merge the branch into `dev`), put back in the fix queue (keep the branch and run the scenario again) and stop this scenario (keep the branch and stop the scenario, as after 3 failed runs; `--release` lifts it). The scenario is not run until one is chosen; the daemon applies the choice the next time it looks and writes a notice. The button labels appear on the page in Japanese, in this order:


```text
dev に入れる
修正ループの順番待ちに戻す
このシナリオを止める
```

- The daemon never pushes, never merges into `main`, never switches branches and never moves what a submodule points to. In a repository whose working tree is not on `dev`, or that has a submodule, it does not touch git: when a run leaves changes behind, whatever the verdict, it waits (`fix_left`) until a person commits or reverts them, then goes on by itself; the notice says why it did not merge (not on `dev`, or a submodule).
- `kantoku daemon status --json` shows `.auto_fix.repos[].last.outcome` (`merged`, `kept`, `decision` or `left` when a run left changes behind) and `.last.branch` (`null` if none), and `.auto_fix.repos[].decisions` (`scenario`, `finding`, `branch` for each pending decision). Notices for a kept branch carry it in `data.branch`.
- How it stops: at `runs_per_day` it waits until local midnight (`daily_limit`). A run longer than `run_time` is stopped with its developer (`run_time`). A "do not merge" verdict, `run_time`, or a run whose scenario still has automated checks that do not pass adds one failed run to that scenario (`merge_blocked`); after 3 the scenario is stopped (`scenario_stopped`) until its check definitions change or `--release` is given. A developer CLI exiting non-zero (`worker_failed`, or `agent_limit` when its output matches `agent_limit_patterns`) or a tool built from different source (`tool_stale`) stops the whole daemon until `--resume`. `kantoku daemon stop` stops the running fix loop and its developer too.
- Rebuilding a stale tool once: `.kantoku-guard.json` at the repository root may hold a rebuild command, `rebuild` (a string, run at the repository root with `sh -c`), next to `original_dirs`, e.g. `{ "original_dirs": [], "rebuild": "cargo build --release" }`. When a run ends "do not merge" only because a tool differs from its source (`rechecked` is `false` and `tools` has a `different` one), the daemon runs `rebuild` once and then gives the verdict for the same scenario again without calling the developer (`kantoku fix --rejudge <previous --json output>`, which compares the tools again and re-checks the whole script); from that verdict on it goes as above. If the command exits non-zero, the tool still differs after it, or there is no `rebuild`, the whole daemon stops with `tool_stale`; `stopped.detail` and the notice name the tools, say whether a rebuild was tried and end with the last lines of its output. This is not counted as a failed run. Whether the verdict was given again after a rebuild shows as `.auto_fix.repos[].last.rebuilt` (`true`/`false`) in `kantoku daemon status --json` and in that run's notices (`data.rebuilt`).
- `.kantoku-guard.json` is a guarded file: it decides the original location and the rebuild command, so the developer may not change it. An attempt that changes it is disqualified like one that changes the script or original location, the verdict is "do not merge" and the verdict line names `.kantoku-guard.json`, both when the daemon runs the fix loop and when `kantoku fix` is run by hand.
- When the daemon's own executable is replaced by a newer build while it runs (`kantoku daemon run`), it restarts from the new executable in a gap between fix loops (never during one), with a new pid. Enabled repositories, limits, failed runs and stops are kept, since they live in the daemon state dir.
- Each wait, stop and failed run is written once to `<REPO>/.kantoku/notifications.jsonl` with `kind: auto_fix` and `data.reason` (nothing is sent outside). While a fix loop runs, `<REPO>/.kantoku/auto-fix-running.json` holds its `pid`, `scenario`, `started_at` and `ends_by`.
- With `DAIHON_AGENT` set, `--enable`, `--disable`, `--release` and `--resume` are refused (an agent does not turn this on for itself).

## Typical Workflow

1. Add a project in the sidebar (**+**) with its name and local repository path.
2. Describe what you want in **Chat** (e.g., *"Build a CLI that greets a user by name"*).
3. If the overseer surfaces a **Clarification Card**, select options (or click **Apply all recommended** / **Skip**). Your answers are saved automatically as Decisions.
4. Review the **Plan Card** (steps/parts, worker routing, assumptions, parallel concurrency, optional per-part review checkpoint) and click **Approve & Start Autonomous Run**.
5. Monitor live progress on the **Parts Board** or status bar (or reply/approve from your phone via `ntfy`).
6. Review the final completion report and run the verified commands.
7. Ask cross-project questions any time (e.g., *"What did 'Togaki' mean in the daihon project?"*) to get answers backed by recorded citations.

## Daihon & `ntfy` Integration

[Daihon](https://github.com/maromocooo/Daihon) defines the script format (v2 `daihon/`, or v1 `scenarios/*.md`) and progress. The flow is:

1. **Write the script with `sakka`** (`sakka write --root .`): personas, scenarios, requirements and steps.
2. **Kantoku runs and watches the development** (app, `kantoku` CLI, daemon). It reads and records the script through the shared crate `daihon-core`; the `daihon` executable is not needed and never run.
3. **Look at progress with `daihon status`**; record checks people verified with `daihon check` or the app's OK / NG buttons.

- On plan approval, Kantoku can set up a v1 script and register the plan as a scenario or Togaki (without overwriting existing files). A v2 script belongs to Sakka: Kantoku only links the plan to a matching scenario.
- After a plan, and in the background when scenarios are new or edited, Kantoku runs its own watch and the watch → fix → re-watch loop until checks pass. Integrating a part alone never marks a capability passed; only the watch does.
- In **Settings → Notifications (`ntfy`)**, configure one topic (shared with `DAIHON_NTFY_TOPIC`) to receive Kantoku questions, part reviews and "scenario passed" notices from the watch on your phone, with two-way reply support.
- Step-by-step guide (Japanese): [docs/daihon-kantoku-workflow.md](docs/daihon-kantoku-workflow.md).

## Development

```bash
npm test                                    # Vitest + React Testing Library
npm run build                               # tsc --noEmit + Vite production bundle
cargo test --workspace                      # Rust unit / integration / E2E tests (all crates)
cargo clippy --workspace --all-targets
```

### Pinned Daihon version

`daihon-core` is pinned to one Daihon commit with `rev = "<40-hex commit>"` in `crates/kantoku-core/Cargo.toml` (no `branch` or `tag`), so every way of installing — a clone with `Cargo.lock`, or `cargo install --git` without it — builds the same combination. Kantoku, Sakka and that Daihon commit share one version number. To move to a newer Daihon, change that single `rev` line to the new commit on Daihon's `dev` and run `cargo update -p daihon-core` to update `Cargo.lock`, then commit both.

### Repository Layout

- `src/api.ts`: typed wrappers for all 41 Tauri IPC commands and the `kantoku://orchestrator` event stream
- `src/mockApi.ts`: in-memory stand-in for browser preview and UI tests
- `src/views/`: Chat, Parts Board, Context Graph, Memory, Daihon & Workers, Settings
- `src/components/`: PlanCard, ClarificationCard, ReportCard, RunStatusBar, ActiveAgentsPopover, RuntimeLogDrawer, Sidebar, Composer, Markdown
- `crates/kantoku-core/src/`: `memory` (SQLite), `daihon` (bridge & auto-sync), `graph`, `llm` (CLI / API / deterministic brain), `workers` (runners, router, `git worktree`), `orchestrator` (sequential & parallel pipelines, clarify, verify, drift), `notify` (two-way `ntfy`), `daemon` (the one daemon & `launchd`), `watch` (headless watcher framework), `process` (enriched PATH & process groups), `app_state` (behaviour behind every IPC command)
- `crates/kantoku-cli/`: the headless `kantoku` CLI
- `src-tauri/src/`: `commands` (Tauri IPC wrappers) and `run()` (window lifecycle)

## Documentation

- **Japanese README**: [README.ja.md](README.ja.md)
- **Daihon × Kantoku Workflow Playbook**: [docs/daihon-kantoku-workflow.md](docs/daihon-kantoku-workflow.md)

## License

You may use this project under either of the following licenses, at your option:

- MIT License ([LICENSE-MIT](LICENSE-MIT))
- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))

Unless you explicitly state otherwise, any contribution you intentionally submit for inclusion in this project, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
