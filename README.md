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

**Kantoku** (*"director"*) is a macOS desktop app (Tauri v2 + React) where a single **overseer agent** acts as your sole conversation partner for autonomous multi-agent software development.

Describe what you want in natural language. When key design forks are undecided, the overseer interviews you up front with selectable options; otherwise it drafts a structured plan with explicit assumptions. Once approved, Kantoku decomposes the scenario into isolated **parallel parts** (git worktrees), dispatches worker agents (`claude` / `codex` / `agy`), runs per-part unit verification, optionally pauses individual parts for your review, merges completed parts, verifies the whole deliverable against real commands and [Daihon](https://github.com/maromocooo/Daihon) scenarios, and delivers a final report with verified usage instructions.

It also persists conversations, design decisions, and glossary terms across projects in a local SQLite database, letting you ask cross-project questions with full source provenance.

## Key Features

- **Single Overseer, Multi-Agent Workers**: Talk to one overseer (`claude` / `codex` / `agy` CLI, Anthropic API, or OpenAI API). The overseer inspects your repository read-only when needed (without editing files) and delegates implementation, testing, and documentation to worker CLIs.
- **Pre-Plan Clarification Interview & Plan Assumptions**: Before drafting a plan, the overseer asks high-impact design questions (with selectable recommendations, custom input, or one-click skip) and persists your answers as architectural decisions. Minor assumptions are surfaced on the plan card before approval.
- **Scenario → Parallel Parts Pipeline (`git worktree`)**: Automatically splits scenarios into any number of dependency-ordered parts, develops independent parts concurrently up to a configurable max worker count (`1–16`) inside isolated `git worktree` branches, runs per-part unit tests, supports optional per-part human approval/revision checkpoints, and runs integrated scenario verification after merging.
- **Non-Blocking Blocker Questions**: If a worker gets genuinely blocked on a human decision, only that part pauses in `Needs Input` while independent peer parts keep progressing in parallel.
- **Unified Two-Way Smartphone Notifications (`ntfy`)**: Configure `ntfy` once in Settings to receive pre-plan questions, part review alerts, and Daihon scenario pass notifications on your phone—and answer or approve directly by tapping action buttons or replying from the `ntfy` app.
- **Daihon Alignment & Auto-Fix Loop**: Auto-initializes Daihon scenarios/togaki on plan approval, watches for `[DRIFT]` warnings, automatically triggers targeted fix rounds when checks fail, and keeps the Daihon view synced in the background.
- **Background Daemon & Live Agent Telemetry**: Optionally run plans inside a `launchd` background daemon (`kantoku --daemon`) so work continues even if you close the window. Track every live agent/subagent instance and filter runtime logs per instance.
- **Cross-Project Memory & Interactive Context Graph**: Local SQLite store with provenance-backed Q&A and an interactive SVG graph linking Projects, Decisions, Glossary Terms, and Daihon Scenarios.

## Requirements

- macOS 11+, Node.js 20+, Rust (stable), Xcode Command Line Tools
- Local CLIs on your shell `PATH` (automatically discovered even when launched from Finder/Dock): `claude` (default overseer brain & worker), `codex`, `agy`, `daihon`
- Or an Anthropic / OpenAI API key (configured in **Settings** or via `ANTHROPIC_API_KEY` / `OPENAI_API_KEY`)

## Getting Started

```bash
npm install
npm run tauri dev                          # desktop app with hot reload
npm run tauri build -- --bundles app       # release build (.app)
open src-tauri/target/release/bundle/macos/Kantoku.app
```

**Browser-only preview (without Tauri)**: run `npm run dev` and open <http://localhost:1420>. When the Tauri IPC bridge is absent, Kantoku runs on built-in demo data. Append `#parts`, `#graph`, `#memory`, `#daihon`, or `#settings` to open a screen directly.

Local data is stored in `~/Library/Application Support/com.kantoku.desktop/kantoku.db` (override with `KANTOKU_DB_PATH`).

### Headless Smoke Check

```bash
src-tauri/target/release/bundle/macos/Kantoku.app/Contents/MacOS/kantoku \
  --headless-chat --project demo --db /tmp/kantoku-check.db "Build a greeting CLI"
```

Runs one turn through the same IPC `AppState` and outputs the overseer's reply and plan as JSON (`--provider deterministic` by default, so no login is required).

## Screens

| View | Purpose |
| --- | --- |
| **Chat** | Primary conversation with the overseer. Displays pre-plan clarification cards, interactive plan approval cards (with strategy toggle, max concurrency, per-part checkpoint switch, and assumptions), live execution status bar, per-instance runtime log drawer, cross-project citation cards, and final verified completion reports. |
| **Parts Board** | Visual dashboard for parallel part development: 3-stage pipeline progress, concurrency meter, wave-grouped and Kanban status views, per-part unit test results, diff inspector modal, inline approval/revision feedback, and inline blocker question replies. |
| **Context Graph** | Interactive SVG graph (hierarchical + force layout) visualizing Projects, Decisions, Terms, and Daihon Scenarios (`PASS` / `FAIL` / `BLOCKED` / `DRIFT`), with pan/zoom, filters, keyword search, and a detail inspector. |
| **Memory** | Cross-project search with provenance, architectural decision (ADR) list, project glossary, and manual entry forms. |
| **Daihon & Workers** | Scenario → Togaki tree with per-check `[x]` / `[!]` / `[ ]` status, drift banners, top stopped check, manual `daihon watch` trigger, recent `worker_runs`, and plan history. |
| **Settings** | Configure the overseer brain (local CLI / Anthropic API / OpenAI API / deterministic), worker CLIs & models, in-app vs. `launchd` daemon execution, parallel-parts defaults, Daihon integration, and unified `ntfy` smartphone notifications with test push. |

Light and dark themes automatically follow macOS appearance.

## Typical Workflow

1. Add a project in the sidebar (**+**) with its name and local repository path.
2. Describe what you want in **Chat** (e.g., *"Build a CLI that greets a user by name"*).
3. If the overseer surfaces a **Clarification Card**, select options (or click **Apply all recommended** / **Skip**). Your answers are saved automatically as Decisions.
4. Review the **Plan Card** (steps/parts, worker routing, assumptions, parallel concurrency, optional per-part review checkpoint) and click **Approve & Start Autonomous Run**.
5. Monitor live progress on the **Parts Board** or status bar (or reply/approve from your phone via `ntfy`).
6. Review the final completion report and run the verified commands.
7. Ask cross-project questions any time (e.g., *"What did 'Togaki' mean in the daihon project?"*) to get answers backed by recorded citations.

## Daihon & `ntfy` Integration

[Daihon](https://github.com/maromocooo/Daihon) is a scenario-driven development harness whose scenarios live in `scenarios/*.md` and state in `.daihon/`.

- On plan approval, Kantoku can auto-initialize Daihon and register the plan as a scenario or Togaki (without overwriting existing configs).
- During execution and completion, Kantoku checks Daihon status/drift warnings and automatically runs watch → fix → re-watch loops until checks pass.
- In **Settings → Notifications (`ntfy`)**, configure one topic (shared with `DAIHON_NTFY_TOPIC`) to receive both Kantoku questions/part reviews and Daihon scenario pass notifications on your phone, with two-way reply support.

## Development

```bash
npm test                                    # Vitest + React Testing Library
npm run build                               # tsc --noEmit + Vite production bundle
cd src-tauri && cargo test                  # Rust unit / integration / E2E tests
cd src-tauri && cargo clippy --all-targets -- -D warnings
```

### Repository Layout

- `src/api.ts`: typed wrappers for all 41 Tauri IPC commands and the `kantoku://orchestrator` event stream
- `src/mockApi.ts`: in-memory stand-in for browser preview and UI tests
- `src/views/`: Chat, Parts Board, Context Graph, Memory, Daihon & Workers, Settings
- `src/components/`: PlanCard, ClarificationCard, ReportCard, RunStatusBar, ActiveAgentsPopover, RuntimeLogDrawer, Sidebar, Composer, Markdown
- `src-tauri/src/`: `memory` (SQLite), `daihon` (bridge & auto-sync), `graph`, `llm` (CLI / API / deterministic brain), `workers` (runners, router, `git worktree`), `orchestrator` (sequential & parallel pipelines, clarify, verify, drift), `notify` (two-way `ntfy`), `daemon` (`launchd`), `process` (enriched PATH & process groups), `commands` (IPC)

## Documentation

- **Japanese README**: [README.ja.md](README.ja.md)
- **Daihon × Kantoku Workflow Playbook**: [docs/daihon-kantoku-workflow.md](docs/daihon-kantoku-workflow.md)
