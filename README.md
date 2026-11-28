<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/kantoku-logo-dark.png" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/kantoku-logo.png" />
    <img alt="Kantoku" src="docs/assets/kantoku-logo.png" width="320" />
  </picture>
</p>

# Kantoku

Kantoku is a macOS desktop app (Tauri v2 + React) where a single **overseer agent** is your only conversation partner. You say "I want something like this"; the overseer plans first, and after your approval it routes each step to a worker agent (`claude` / `codex` / `agy`), continues automatically without copy-paste relay, keeps the work on track with [Daihon](#daihon-integration), verifies the deliverable with real commands, and reports back with usage instructions.

It also remembers conversations, design decisions and glossary terms across projects in a local SQLite database, so you can ask "what did X mean in project Y?" and get an answer with its source.

## Requirements

- macOS 11+, Node.js 20+, Rust (stable), Xcode command line tools
- Optional CLIs on `PATH`: `claude` (default overseer brain and worker), `codex`, `agy`, `daihon`
- Or an Anthropic / OpenAI API key (set in **Settings** or via `ANTHROPIC_API_KEY` / `OPENAI_API_KEY`)

## Getting started

```bash
npm install
npm run tauri dev                          # desktop app with hot reload
npm run tauri build -- --bundles app       # release build
open src-tauri/target/release/bundle/macos/Kantoku.app
```

Browser-only preview (no Tauri): `npm run dev`, then open <http://localhost:1420>. The UI detects that the Tauri IPC bridge is missing and runs on built-in demo data (a banner says so). Append `#graph`, `#memory`, `#daihon` or `#settings` to the URL to open a view directly.

Data is stored in `~/Library/Application Support/com.kantoku.desktop/kantoku.db` (override with `KANTOKU_DB_PATH`).

### Launch check without a window

```bash
src-tauri/target/release/bundle/macos/Kantoku.app/Contents/MacOS/kantoku \
  --headless-chat --project demo --db /tmp/kantoku-check.db "挨拶 CLI が欲しい"
```

This sends one message through the same app state the IPC layer uses and prints the overseer's reply and plan as JSON (`--provider deterministic` by default, so no login is needed).

## Screens

| View | What it does |
| --- | --- |
| **Chat** (俯瞰チャット) | A quiet conversation with the overseer, with Markdown replies. Plans show up as an approval card listing the steps, the worker assigned to each step with the reason, and the verification commands. **承認して自律開発を開始** runs `approve_plan` → `run_plan_autonomous`. While the plan runs, a small status strip shows which worker is on which step, plus short Daihon / course-correction badges; progress messages fold into one collapsible log row. Cross-project answers have collapsible source cards. When the work is done, a final report card shows the overview, the verified commands (one-click copy) and how to use the result. `Enter` sends, `Shift+Enter` adds a newline, and nothing is sent while the Japanese IME is composing. |
| **Context Graph** (コンテキストグラフ) | An interactive SVG graph built in-house, with a hierarchical + force layout. It shows four node kinds, each with its own colour, shape and icon: Project, Decision, Term and DaihonScenario (with PASS / FAIL / 親待 / DRIFT badges). Edges are labelled `belongs_to` / `parent_of` / `references` / `informed_by` / `derived_from`. Zoom with the wheel, the `+` / `-` / Reset buttons or the keyboard; drag to pan, drag a node to move it; the arrow keys pan. Filter by kind chip and by project, or search by keyword to narrow to the matches and their neighbours and move the focus there. Selecting a node highlights its neighbours and dims the rest. A side panel shows the details (decision rationale and trade-offs, a term's meaning and source, scenario progress / stop point / drift), and you can click a related node to jump to it. |
| **Memory** (記憶＆用語) | Live cross-project search with provenance, the decision (ADR) list, the glossary, and forms to add decisions and terms by hand. |
| **Daihon & Workers** (Daihon＆作業状況) | The scenario → togaki tree with per-check `[x]` / `[!]` / `[ ]` marks, drift banners, the top stop point, a **今すぐ daihon watch** button, recent `worker_runs` (agent, exit code, changed files, duration) and the plan history. |
| **Settings** (設定) | The overseer brain: local CLI (default `claude --model opus --effort high`), Anthropic API, OpenAI API, or offline deterministic mode. Also the worker CLIs and the Daihon binary and options. API keys are shown masked. |

Light and dark mode follow the macOS appearance.

## How to use it

1. Add a project in the sidebar (**+**) with its name and local repository path.
2. In Chat, describe what you want, e.g. 「名前を渡すと挨拶を表示する CLI が欲しい」. The overseer replies with a plan only; nothing runs until you approve it.
3. Refine the plan by chatting, then press **承認して自律開発を開始**.
4. Watch the status strip. If a worker drifts (changes off-scope files, makes no progress, Daihon reports `[DRIFT]`), the overseer issues a course correction and retries.
5. Read the final report and copy the verified commands to try the result.
6. Ask cross-project questions any time, e.g. 「daihon プロジェクトのト書きってどういう意味だっけ？」. The answer cites its source project, record and background, and says so honestly when nothing is recorded.

## Daihon integration

Daihon is a scenario-driven development harness. Scenarios live in `scenarios/*.md`, and their state lives in `.daihon/`.

- The overseer reads `daihon status` (or falls back to the files) when planning, to focus on the top-priority stopped step.
- After each step it checks Daihon for drift warnings and feeds them into its course-correction decisions.
- **Settings → Daihon** sets the binary path, whether `daihon watch` runs automatically after a plan finishes, and the maximum number of course corrections.
- The Daihon & Workers screen shows the same data and lets you run `daihon watch` manually.

## Development

```bash
npm test                                    # Vitest + React Testing Library (UI / integration)
npm run build                               # tsc --noEmit + production bundle
cd src-tauri && cargo test                  # Rust unit / integration / E2E tests
cd src-tauri && cargo clippy --all-targets -- -D warnings
```

Layout:

- `src/api.ts`: typed wrappers for all 23 Tauri IPC commands, plus the `kantoku://orchestrator` event stream
- `src/mockApi.ts`: the in-memory API for browser preview and tests
- `src/views/`: Chat, Graph, Memory, Daihon, Settings; `src/components/`: cards, sidebar, composer, Markdown
- `src/graph/`: graph filtering / neighbourhoods and the layout
- `src-tauri/src/`: `memory` (SQLite), `daihon` (bridge), `graph`, `llm` (overseer brain), `workers`, `orchestrator`, `commands` (IPC)
