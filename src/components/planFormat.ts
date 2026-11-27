/**
 * Readability helpers for the plan approval card.
 *
 * - {@link formatApproachMarkdown} turns a plan approach the overseer wrote as
 *   one long line (`【構成】… - 段階A：… (1) … (2) …`) into Markdown with
 *   headings and real lists, without touching text that is already Markdown.
 * - {@link describeCommand} explains what a verification / usage command is
 *   meant to do: the overseer's own `command_purposes` entry when present,
 *   otherwise a Japanese description inferred from the command line (so plans
 *   saved before `command_purposes` existed get a tooltip too).
 */

// ---------------------------------------------------------------------------
// Approach → Markdown
// ---------------------------------------------------------------------------

const MD_BLOCK_LINE = /^\s*(#{1,6}\s|[-*+]\s|\d+[.)]\s|>|```|\|)/;
const BRACKET_HEADING = /【([^【】\n]{1,40})】/g;
const PAREN_NUMBER = /[(（]\s*(\d{1,2})\s*[)）]\s*/g;
const CIRCLED = "①②③④⑤⑥⑦⑧⑨⑩⑪⑫⑬⑭⑮⑯⑰⑱⑲⑳";
const CIRCLED_NUMBER = new RegExp(`[${CIRCLED}]\\s*`, "g");
/** ` - item`, ` ・ item`, ` • item` embedded in a sentence. */
const INLINE_BULLET = /[ \t　]+[-–•・][ \t　]+(?=\S)/g;

/** Reformat one line of prose (not already a Markdown block line). */
function formatProseLine(line: string): string {
  let s = line;
  // 【見出し】 → its own heading block.
  s = s.replace(BRACKET_HEADING, (_m, title: string) => `\n\n#### ${title.trim()}\n\n`);
  // A line that starts with "- " / "・" after a heading is a bullet already.
  s = s.replace(/(^|\n)[ \t　]*[・•][ \t　]*(?=\S)/g, "$1- ");
  // Embedded hyphen bullets → real list items.
  s = s.replace(INLINE_BULLET, "\n- ");
  // (1) … (2) … / （1）… → ordered list (only when it really is a sequence).
  if ((s.match(PAREN_NUMBER) ?? []).length >= 2) {
    s = s.replace(PAREN_NUMBER, (_m, n: string) => `\n${Number(n)}. `);
  }
  if ((s.match(CIRCLED_NUMBER) ?? []).length >= 2) {
    s = s.replace(CIRCLED_NUMBER, (m) => `\n${CIRCLED.indexOf(m.trim()) + 1}. `);
  }
  return s;
}

/**
 * Make a plan approach readable as Markdown.
 *
 * - `【構成】` style headings become `#### 構成` blocks,
 * - ` - 段階A…` bullets embedded in a sentence become list items,
 * - `(1) … (2) …` / `（1）…` / `①…②…` sequences become a numbered list,
 * - lines that are already Markdown (headings, lists, quotes, code fences)
 *   are kept exactly as written.
 */
export function formatApproachMarkdown(raw: string | null | undefined): string {
  if (!raw) return "";
  const lines = raw.replace(/\r\n?/g, "\n").split("\n");
  const out: string[] = [];
  let inFence = false;
  for (const line of lines) {
    if (/^\s*```/.test(line)) {
      inFence = !inFence;
      out.push(line);
      continue;
    }
    if (inFence || !line.trim() || MD_BLOCK_LINE.test(line)) {
      out.push(line);
      continue;
    }
    out.push(formatProseLine(line));
  }
  return out
    .join("\n")
    .split("\n")
    .map((l) => (/^\s*```/.test(l) ? l : l.replace(/[ \t　]+$/, "")))
    .join("\n")
    .replace(/\n{3,}/g, "\n\n")
    .trim();
}

// ---------------------------------------------------------------------------
// Command → purpose
// ---------------------------------------------------------------------------

export type CommandKind = "verify" | "usage";

/** Runner prefixes that do not change what the command is about. */
const RUNNER_PREFIXES: string[][] = [
  ["uv", "run"],
  ["poetry", "run"],
  ["pipenv", "run"],
  ["pdm", "run"],
  ["rye", "run"],
  ["bundle", "exec"],
  ["python", "-m"],
  ["python3", "-m"],
  ["npx"],
  ["pnpx"],
  ["bunx"],
  ["uvx"],
];

function tokenize(cmd: string): string[] {
  const out: string[] = [];
  const re = /"([^"]*)"|'([^']*)'|(\S+)/g;
  for (const m of cmd.matchAll(re)) out.push(m[1] ?? m[2] ?? m[3]);
  return out;
}

function stripEnvAndRunner(tokens: string[]): string[] {
  let t = tokens.slice();
  while (t.length && /^[A-Z_][A-Z0-9_]*=/.test(t[0])) t = t.slice(1);
  for (let changed = true; changed; ) {
    changed = false;
    for (const p of RUNNER_PREFIXES) {
      if (t.length > p.length && p.every((w, i) => t[i] === w)) {
        t = t.slice(p.length);
        changed = true;
      }
    }
  }
  return t;
}

const SUBCOMMAND_PHRASE: Record<string, string> = {
  devices: "利用できるオーディオ入出力デバイスの一覧を表示",
  record: "マイクから音声を録音",
  "build-persona": "録音した音声からペルソナ（声のモデル）を作成",
  "convert-video": "動画の音声トラックを変換して書き出",
  convert: "入力ファイルを変換",
  live: "リアルタイム変換（ライブモード）を起動",
  evaluate: "変換結果の品質を評価し、数値で確かめ",
  eval: "結果の品質を評価し、数値で確かめ",
  benchmark: "性能を計測",
  bench: "性能を計測",
  train: "モデルを学習",
  serve: "サーバーを起動",
  server: "サーバーを起動",
  start: "アプリを起動",
  dev: "開発サーバーを起動",
  init: "初期設定を作成",
  list: "一覧を表示",
  ls: "一覧を表示",
  add: "項目を追加",
  status: "現在の状態を表示",
  export: "データを書き出",
  import: "データを取り込",
  check: "設定や入力に問題がないかを確認",
  doctor: "環境に問題がないかを診断",
  version: "バージョンを表示",
  help: "ヘルプを表示",
};

/**
 * Conjugate a phrase stem: `final` → polite present (`起動` → `起動します`),
 * otherwise the connective form used before `、` (`起動` → `起動し`).
 */
function conj(stem: string, final: boolean): string {
  if (stem.endsWith("取り込")) return final ? `${stem}みます` : `${stem}み`;
  if (stem.endsWith("確かめ")) return final ? `${stem}ます` : stem;
  return final ? `${stem}します` : `${stem}し`;
}

function flagValue(tokens: string[], ...names: string[]): string | null {
  for (let i = 0; i < tokens.length; i += 1) {
    const t = tokens[i];
    for (const n of names) {
      if (t === n && i + 1 < tokens.length && !tokens[i + 1].startsWith("-")) return tokens[i + 1];
      if (t.startsWith(`${n}=`)) return t.slice(n.length + 1);
    }
  }
  return null;
}

function engineLabel(engine: string): string {
  const e = engine.toLowerCase();
  if (e === "dsp") return "DSP（信号処理）エンジン";
  if (e === "ai" || e === "ml" || e === "neural") return "AI（ニューラル）エンジン";
  return `${engine} エンジン`;
}

/** Extra clauses from well-known flags (`--report-latency` → 遅延も計測…). */
function flagClauses(tokens: string[]): string[] {
  const out: string[] = [];
  const has = (f: string) => tokens.some((t) => t === f || t.startsWith(`${f}=`));
  if (has("--report-latency") || has("--latency")) out.push("処理の遅延（レイテンシ）も計測して報告");
  const dur = flagValue(tokens, "--duration", "--seconds", "--secs", "-d");
  if (dur && /^\d+(\.\d+)?s?$/.test(dur)) out.push(`${dur.replace(/s$/, "")} 秒間だけ実行`);
  const output = flagValue(tokens, "--output", "--out", "-o");
  if (output) out.push(`結果を ${output} に保存`);
  if (has("--dry-run")) out.push("実際の変更はせずに試行");
  if (has("--json")) out.push("結果を JSON で出力");
  if (has("--verbose") || has("-v")) out.push("詳しいログを表示");
  return out;
}

function prefixClauses(tokens: string[]): string {
  const parts: string[] = [];
  const engine = flagValue(tokens, "--engine", "-e");
  if (engine) parts.push(`${engineLabel(engine)}で`);
  const persona = flagValue(tokens, "--persona", "-p");
  if (persona) parts.push(`ペルソナ「${persona}」を使って`);
  const input = flagValue(tokens, "--input", "--in", "-i");
  if (input) parts.push(`${input} を入力に`);
  return parts.join("、");
}

function joinClauses(prefix: string, main: string, extras: string[]): string {
  const body = [main, ...extras];
  const sentence = body.map((p, i) => conj(p, i === body.length - 1)).join("、");
  return `${prefix ? `${prefix}、` : ""}${sentence}。`;
}

function scriptName(t: string): string {
  return t.split("/").pop() ?? t;
}

/** Inferred description for well-known tools (null when unknown). */
function inferKnownTool(t: string[], raw: string): string | null {
  const [p, a1 = "", a2 = ""] = t;
  const base = scriptName(p);
  // Dependency setup
  if (base === "uv" && a1 === "sync") return "uv で依存パッケージを lock ファイル通りにインストールし、実行環境を整えます。";
  if ((base === "pip" || base === "pip3") && a1 === "install") return "必要な Python パッケージをインストールします。";
  if (["npm", "pnpm", "yarn", "bun"].includes(base) && (a1 === "install" || a1 === "ci" || (base === "yarn" && !a1)))
    return "Node.js の依存パッケージをインストールします。";
  if (base === "cargo" && a1 === "fetch") return "Rust の依存クレートを取得します。";
  // Tests
  if (base === "pytest" || (base === "py.test")) {
    const target = t.slice(1).find((x) => !x.startsWith("-"));
    return `pytest で自動テスト${target ? `（${target}）` : ""}を実行し、すべて通ることを確かめます。`;
  }
  if (base === "cargo" && a1 === "test") return "Rust のユニットテスト・結合テストをすべて実行し、通ることを確かめます。";
  if (base === "cargo" && a1 === "clippy") return "Clippy で Rust コードの警告や問題点がないかを検査します。";
  if (base === "cargo" && a1 === "fmt") return "Rust コードの書式が整っているかを確認します。";
  if (base === "cargo" && (a1 === "build" || a1 === "check"))
    return `Rust のコードが${a1 === "build" ? "ビルド" : "コンパイル検査"}を通ることを確かめます。`;
  if (base === "go" && a1 === "test") return "Go のテストをすべて実行し、通ることを確かめます。";
  if (base === "go" && a1 === "build") return "Go のビルドが通ることを確かめます。";
  if (["npm", "pnpm", "yarn", "bun"].includes(base)) {
    const script = a1 === "run" ? a2 : a1;
    if (script === "test" || script === "t") return "テストスイートを実行し、すべて通ることを確かめます。";
    if (script === "build") return "本番用ビルドを行い、型エラーやビルドエラーなく完了することを確かめます。";
    if (script === "lint") return "Lint を実行し、コードの問題点がないかを検査します。";
    if (script === "typecheck" || script === "type-check") return "型チェックを行い、型エラーがないことを確かめます。";
    if (script === "start" || script === "dev" || script === "preview" || script === "serve")
      return "アプリを起動して、実際に動かせることを確かめます。";
    if (script) return `package.json のスクリプト「${script}」を実行します。`;
  }
  if (base === "vitest" || base === "jest" || base === "mocha") return "JavaScript / TypeScript のテストを実行し、通ることを確かめます。";
  if (base === "tsc") return "TypeScript の型チェックを行い、型エラーがないことを確かめます。";
  if (["ruff", "flake8", "pylint", "eslint", "biome"].includes(base)) return `${base} でコードの問題点や書式の乱れがないかを検査します。`;
  if (base === "mypy" || base === "pyright") return `${base} で型チェックを行い、型エラーがないことを確かめます。`;
  if (base === "black" || base === "prettier") return `${base} で書式が整っているかを確認します。`;
  if (base === "make") return a1 ? `Makefile のターゲット「${a1}」を実行します。` : "Makefile の既定ターゲットを実行します。";
  if (base === "docker" && a1 === "build") return "Docker イメージがビルドできることを確かめます。";
  if (base === "unittest" || raw.includes("-m unittest")) return "unittest で自動テストを実行し、通ることを確かめます。";
  if (base === "daihon" && a1 === "watch") return "Daihon の見張り役でシナリオを検証し、停止箇所がないか確かめます。";
  // Shell scripts
  if ((base === "sh" || base === "bash" || base === "zsh") && a1 && !a1.startsWith("-")) {
    return /test|spec|check/i.test(a1)
      ? `テストスクリプト ${scriptName(a1)} を実行し、期待どおりに動くことを確かめます。`
      : `スクリプト ${scriptName(a1)} を実行します。`;
  }
  if (/\.(sh|bash)$/.test(p) && /test|spec|check/i.test(p))
    return `テストスクリプト ${base} を実行し、期待どおりに動くことを確かめます。`;
  return null;
}

/**
 * What `cmd` is meant to do, as one Japanese sentence: the overseer's
 * `commandPurposes[cmd]` when given, else inferred from the command line.
 */
export function describeCommand(
  cmd: string,
  commandPurposes?: Record<string, string> | null,
  kind: CommandKind = "verify",
): string {
  const given = commandPurposes?.[cmd] ?? commandPurposes?.[cmd.trim()];
  if (given && given.trim()) return given.trim();

  const raw = cmd.trim();
  const tokens = stripEnvAndRunner(tokenize(raw));
  if (tokens.length === 0) return "コマンドを実行します。";

  const known = inferKnownTool(tokens, raw);
  if (known) return known;

  const args = tokens.slice(1);
  if (args.some((a) => a === "--help" || a === "-h")) return `${scriptName(tokens[0])} のヘルプを表示し、CLI が起動できることを確かめます。`;
  if (args.some((a) => a === "--version" || a === "-V")) return `${scriptName(tokens[0])} のバージョンを表示し、正しくインストールされたことを確かめます。`;

  // `<app> <subcommand> [flags]` — CLI apps produced by the plan.
  const sub = args.find((a) => !a.startsWith("-") && SUBCOMMAND_PHRASE[a] !== undefined);
  if (sub) return joinClauses(prefixClauses(args), SUBCOMMAND_PHRASE[sub], flagClauses(args));

  const extras = flagClauses(args);
  const prefix = prefixClauses(args);
  const name = scriptName(tokens[0]);
  if (/\.(sh|bash|py|js|ts)$/.test(tokens[0]) || tokens[0].startsWith("./")) {
    const main = `${name} を実行`;
    return kind === "usage"
      ? joinClauses(prefix, `使い方の例として ${main}`, extras)
      : joinClauses(prefix, `${main}して、期待どおりに動くことを確かめ`, extras);
  }
  if (extras.length || prefix) return joinClauses(prefix, `${name} を実行`, extras);
  return kind === "usage"
    ? `成果物の使い方の例として \`${raw}\` を実行します。`
    : `\`${name}\` を実行し、エラーなく（終了コード 0 で）完了することを確かめます。`;
}
