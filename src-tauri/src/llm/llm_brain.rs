//! Prompt construction and structured-response parsing shared by every
//! LLM-backed brain. Transports implement [`TextCompleter`].

use std::collections::BTreeMap;
use std::path::Path;

use serde::de::DeserializeOwned;
use serde::Deserialize;

use super::types::*;
use super::{BrainError, BrainResult, OverseerBrain};
use crate::workers::{TaskKind, WorkerKind};

/// One-shot text completion: `system` instructions + `user` content → text.
pub trait TextCompleter: Send + Sync {
    fn label(&self) -> String;
    fn complete(&self, system: &str, user: &str) -> BrainResult<String>;
    /// Whether this transport can read files directly from a local repository
    /// in read-only mode when `complete_with_repo` receives an existing dir.
    fn supports_repo_read(&self) -> bool {
        false
    }
    /// Completion that may grant read-only access to `repo_root`.
    fn complete_with_repo(&self, system: &str, user: &str, _repo_root: Option<&Path>) -> BrainResult<String> {
        self.complete(system, user)
    }
    /// Streaming completion variant that invokes `on_delta` with incremental text
    /// chunks as they arrive.
    fn complete_with_repo_stream(
        &self,
        system: &str,
        user: &str,
        repo_root: Option<&Path>,
        on_delta: &mut dyn FnMut(&str),
    ) -> BrainResult<String> {
        let out = self.complete_with_repo(system, user, repo_root)?;
        if !out.is_empty() {
            on_delta(&out);
        }
        Ok(out)
    }
}

pub struct LlmBrain<C: TextCompleter> {
    completer: C,
}

impl<C: TextCompleter> LlmBrain<C> {
    pub fn new(completer: C) -> Self {
        Self { completer }
    }

    pub fn completer(&self) -> &C {
        &self.completer
    }

    fn preamble(&self, repo_root: Option<&Path>, user: &str) -> &'static str {
        let has_att = crate::attachments::has_attachments_block(user);
        if self.completer.supports_repo_read() && (repo_root.is_some_and(Path::is_dir) || has_att) {
            SYSTEM_PREAMBLE_WITH_REPO_READ
        } else {
            SYSTEM_PREAMBLE
        }
    }

    fn structured<T: DeserializeOwned>(&self, task: &str, schema: &str, user: &str) -> BrainResult<T> {
        self.structured_with_repo(task, schema, user, None)
    }

    fn structured_with_repo<T: DeserializeOwned>(
        &self,
        task: &str,
        schema: &str,
        user: &str,
        repo_root: Option<&Path>,
    ) -> BrainResult<T> {
        let preamble = self.preamble(repo_root, user);
        let system = format!("{preamble}\n\n## タスク\n{task}\n\n## 出力形式（この JSON オブジェクトだけを出力）\n{schema}");
        let text = self.completer.complete_with_repo(&system, user, repo_root)?;
        let json = extract_json_object(&text)
            .ok_or_else(|| BrainError::BadResponse(format!("JSON が見つかりません: {}", preview(&text))))?;
        serde_json::from_str(json)
            .map_err(|e| BrainError::BadResponse(format!("JSON を解釈できません ({e}): {}", preview(json))))
    }
}

const SYSTEM_PREAMBLE: &str = "あなたは開発支援デスクトップアプリ Kantoku の「俯瞰エージェント」です。\
ユーザーとの唯一の対話窓口として、高レベルの文脈（要望・承認済みプラン・成果要約・記憶・Daihon の状態）だけを持ち、\
実装の細部は作業エージェント（claude / codex / agy）に任せます。\
リポジトリを読んだりコマンドを実行したりせず、与えられた情報だけで判断してください。\
記憶の出典（どのプロジェクト・どの記録か）を混同しないこと。与えられていない事実を作らないこと。日本語で書くこと。";

const SYSTEM_PREAMBLE_WITH_REPO_READ: &str = "あなたは開発支援デスクトップアプリ Kantoku の「俯瞰エージェント」です。\
ユーザーとの唯一の対話窓口として全体方針・設計判断・プラン立案・進行管理を担い、\
ファイルの編集・コード変更・コマンド実行は一切行わず作業エージェント（claude / codex / agy）に任せます。\
ただし、正確な手順案内・設計確認・プラン作成のために必要なときは、与えられたプロジェクトのルートディレクトリ配下のファイル（README・docs・設定ファイル・CLI エントリポイント等）を読み取り専用（Read / Glob / Grep）で直接参照して構いません。\
また、ユーザーメッセージに `[添付ファイル]` としてスクリーンショット画像やファイルのパスが含まれている場合は、必ず `Read` ツールでその画像・ファイルを直接確認したうえで回答・設計してください。\
リポジトリ全体を網羅的に読むのではなく、必要最小限（目安 3〜5 ファイル以内）だけ素早く確認して長時間の探索をせず要点を答えてください。\
記憶の出典（どのプロジェクト・どの記録か）を混同しないこと。読んでいない内容や与えられていない事実を推測で作らないこと。日本語で書くこと。";

fn preview(s: &str) -> String {
    let p: String = s.chars().take(300).collect();
    if s.chars().count() > 300 {
        format!("{p}…")
    } else {
        p
    }
}

/// Find the first balanced top-level JSON object in `text` (handles code
/// fences and prose around it; braces inside strings are ignored).
pub fn extract_json_object(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    let mut start = None;
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate() {
        if start.is_none() {
            if b == b'{' {
                start = Some(i);
                depth = 1;
            }
            continue;
        }
        if in_str {
            match (escaped, b) {
                (true, _) => escaped = false,
                (false, b'\\') => escaped = true,
                (false, b'"') => in_str = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    let s = start.unwrap();
                    let candidate = &text[s..=i];
                    if serde_json::from_str::<serde_json::Value>(candidate).is_ok() {
                        return Some(candidate);
                    }
                    // Not valid JSON (e.g. `{...}` in prose): keep scanning.
                    start = None;
                }
            }
            _ => {}
        }
    }
    None
}

fn memories_section(memories: &[MemorySnippet]) -> String {
    if memories.is_empty() {
        return "（関連する記憶なし）".into();
    }
    memories.iter().map(MemorySnippet::prompt_line).collect::<Vec<_>>().join("\n")
}

fn daihon_section(d: &Option<DaihonBrief>) -> String {
    match d {
        None => "（Daihon 情報なし）".into(),
        Some(d) => {
            let mut s = format!("最優先の未達シナリオ: {}", d.headline());
            for w in &d.drift_warnings {
                s.push_str(&format!("\n{w}"));
            }
            s
        }
    }
}

fn conversation_section(c: &[(String, String)]) -> String {
    if c.is_empty() {
        return "（なし）".into();
    }
    c.iter()
        .map(|(r, t)| format!("{r}: {}", preview(t)))
        .collect::<Vec<_>>()
        .join("\n")
}

// --- lenient wire formats --------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct CapabilityWire {
    daihon_check_id: String,
    #[serde(alias = "id")]
    alt_id: String,
    title: String,
    mode: String,
    manual_steps: Vec<String>,
    manual_commands: Vec<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct StepWire {
    title: String,
    kind: String,
    instructions: String,
    expected_paths: Vec<String>,
    recommended_worker: String,
    part_key: Option<String>,
    depends_on: Vec<String>,
    capability_ids: Vec<String>,
    acceptance_criteria: Vec<String>,
    verification_commands: Vec<CommandWire>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct PlanWire {
    goal: String,
    summary: String,
    approach: String,
    capabilities: Vec<CapabilityWire>,
    steps: Vec<StepWire>,
    verification_commands: Vec<CommandWire>,
    usage_commands: Vec<CommandWire>,
    command_purposes: BTreeMap<String, String>,
    deliverable: Option<String>,
    memory_references: Vec<String>,
    assumptions: Vec<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ClarifyOptionWire {
    label: String,
    recommended: bool,
    detail: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ClarifyQuestionWire {
    id: String,
    question: String,
    why: Option<String>,
    options: Vec<ClarifyOptionWire>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ClarifyWire {
    needs_clarification: bool,
    intro: Option<String>,
    questions: Vec<ClarifyQuestionWire>,
}

/// A command given either as a plain string (the original format) or as
/// `{"command": "...", "purpose": "..."}`.
#[derive(Deserialize)]
#[serde(untagged)]
enum CommandWire {
    Plain(String),
    Described {
        command: String,
        #[serde(default)]
        purpose: Option<String>,
    },
}

/// Flatten [`CommandWire`]s into commands, collecting inline purposes into
/// `purposes` (an explicit `command_purposes` entry wins).
fn split_commands(list: Vec<CommandWire>, purposes: &mut BTreeMap<String, String>) -> Vec<String> {
    list.into_iter()
        .filter_map(|c| {
            let (cmd, purpose) = match c {
                CommandWire::Plain(c) => (c, None),
                CommandWire::Described { command, purpose } => (command, purpose),
            };
            let cmd = cmd.trim().to_string();
            if cmd.is_empty() {
                return None;
            }
            if let Some(p) = purpose.map(|p| p.trim().to_string()).filter(|p| !p.is_empty()) {
                purposes.entry(cmd.clone()).or_insert(p);
            }
            Some(cmd)
        })
        .collect()
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ReviewWire {
    verdict: String,
    step_summary: String,
    correction_instruction: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct QaWire {
    answer: String,
    cited_record_ids: Vec<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ReportWire {
    overview: String,
    usage_steps: Vec<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ManualGuideWire {
    steps: Vec<String>,
    commands: Vec<String>,
}

pub(crate) const MANUAL_GUIDE_SCHEMA: &str = r#"{"commands": ["人間がターミナルでそのままコピペ実行できるコマンド（不要なら空配列 []）"],
 "steps": ["1. 準備・起動（例: ビルド・インストールや対象画面を開く手順）",
           "2. 確認する操作（何を入力・クリック・選択するか）",
           "3. OK と判断する基準（画面やログに何が出ていれば合格か・NG の見分け方）"]}"#;

pub(crate) const CLARIFY_SCHEMA: &str = r#"{"needs_clarification": true,
 "intro": "プランを作る前に確認したい点があります（1文の短い導入）",
 "questions": [{"id": "q1", "question": "確認したい質問（日本語）",
                "why": "ここを決めないとどんな手戻り・ズレが起きるか（短い1文）",
                "options": [{"label": "選択肢の短いラベル", "recommended": true, "detail": "おすすめ理由や特徴（1文）"}]}]}"#;

pub(crate) const PLAN_SCHEMA: &str = r#"{"goal": "短い目標", "summary": "プランの要約",
 "approach": "実装方針（Markdown）。必ず Markdown の見出し（例: `### 構成` `### 進め方` `### 守ること`）・段落の間の空行・箇条書き（`- `）や番号リスト（`1. `）を使い、人間がパッと読める構造にすること。改行なしの一続きの文章や【】見出しの羅列は禁止。参照した記憶があれば出典付きで言及",
 "steps": [{"title": "...", "kind": "design|implement|refactor|test|verify|fix|review|docs|research|boilerplate|other",
            "instructions": "作業エージェントへの具体的な指示", "expected_paths": ["変更してよいパスの glob"],
            "recommended_worker": "claude|codex|agy"}],
 "verification_commands": ["完成後に上から順に実行する検証コマンド（1 要素 1 コマンド）"], "usage_commands": ["成果物の起動・利用コマンド"],
 "command_purposes": {"<verification_commands / usage_commands のコマンド文字列そのもの>": "そのコマンドで何を確かめる・何をするのか（日本語 1 文）"},
 "deliverable": "成果物の説明", "memory_references": ["プランに反映した記憶（出典付き）"],
 "assumptions": ["今回のプランで俯瞰エージェントが仮決めした前提（違っていたら承認前に指摘してほしい点・2〜4個）"]}"#;

pub(crate) const PARALLEL_PARTS_PLAN_SCHEMA: &str = r#"{"goal": "短い目標", "summary": "プランの要約",
 "approach": "実装方針（Markdown）。必ず Markdown の見出し（例: `### パーツ分割の方針` `### 構成` `### 統合とシナリオ検証`）・段落の間の空行・箇条書き（`- `）や番号リスト（`1. `）を使い、人間がパッと読める構造にすること。参照した記憶があれば出典付きで言及",
 "capabilities": [{"daihon_check_id": "s1-c1（既存の Daihon チェック項目がある場合はその ID をそのまま使う）",
                   "title": "ユーザーが実際に触って確かめられる『できること』（例: キーボード入力を受け付ける）",
                   "mode": "auto|manual",
                   "manual_steps": ["mode が manual のとき必須: 人間が実機で確認する具体手順（1. 準備/起動 → 2. 操作 → 3. 何が見えれば OK か）。auto のときは空配列 []"],
                   "manual_commands": ["mode が manual のときに人間がコピペ実行するコマンド（不要または auto のときは空配列 []）"]}],
 "steps": [{"part_key": "短い英小文字kebab-caseのパーツID（例: audio-capture）",
            "title": "何を作るパーツか一目でわかる具体的な日本語タイトル（『コア実装』のような抽象名ではなく具体的な機能・画面・モジュール名）",
            "kind": "design|implement|refactor|test|verify|fix|review|docs|research|boilerplate|other",
            "depends_on": ["このパーツ開始前に完了・統合が必要な前提パーツの part_key（独立していれば空配列 []）"],
            "capability_ids": ["このパーツが貢献する capabilities の daihon_check_id（必ず1つ以上）"],
            "instructions": "冒頭1文で『このパーツで何を作り・何ができるようになるか』を人間向けに明記し、続けて作業エージェントへの具体的な実装・単体テスト手順を書く",
            "expected_paths": ["他パーツと極力重複しない変更ファイル範囲の glob"],
            "acceptance_criteria": ["ユーザーがパーツ承認時に『これが満たされていればOK』と判断できる具体的な確認観点（箇条書き）"],
            "verification_commands": ["このパーツ単体を検証する自動テストコマンド（1 要素 1 コマンド）"],
            "recommended_worker": "claude|codex|agy"}],
 "verification_commands": ["全パーツ統合後に実行する全体結合・自動検証コマンド（1 要素 1 コマンド）"],
 "usage_commands": ["成果物の起動・利用コマンド"],
 "command_purposes": {"<verification_commands / usage_commands のコマンド文字列そのもの>": "そのコマンドで何を確かめる・何をするのか（日本語 1 文）"},
 "deliverable": "成果物の説明", "memory_references": ["プランに反映した記憶（出典付き）"],
 "assumptions": ["今回のプランで俯瞰エージェントが仮決めした前提（違っていたら承認前に指摘してほしい点・2〜4個）"]}"#;

impl<C: TextCompleter> OverseerBrain for LlmBrain<C> {
    fn name(&self) -> String {
        self.completer.label()
    }

    fn clarify(&self, req: &PlanRequest) -> BrainResult<ClarifyDraft> {
        let user = format!(
            "## プロジェクト\n{} (root: {})\n\n## ユーザーの要望（原文）\n{}\n\n## 直近の会話\n{}\n\n## 関連する記憶（出典付き）\n{}\n\n## Daihon の状態\n{}",
            req.project_name,
            req.project_root.as_deref().unwrap_or("未設定"),
            req.request,
            conversation_section(&req.conversation),
            memories_section(&req.memories),
            daihon_section(&req.daihon),
        );
        let repo_root = req.project_root.as_deref().map(Path::new);
        let w: ClarifyWire = self.structured_with_repo(
            "ユーザーの要望に対して実装プランを作る前に、勝手に決めると大きな手戻りや認識ズレにつながる未決事項・重要な設計分岐（例: 対象OS/環境、UI形式、保存先、外部サービス・モデル、スコープ外にすること、優先度など）があるか確認してください。\
             確認が必要な場合は needs_clarification: true とし、必要なだけ質問を questions に並べてください（質問数の上限は設けません。ただし細かい実装の些事は聞かず、本当に判断が分かれる重要な点だけを聞くこと）。\
             各質問には 2〜4 個の具体的な選択肢（最もおすすめの 1 つに recommended: true と短い理由 detail）を付けてください。\
             対象リポジトリが参照できる場合は、すでにコードや設定・README で決まっている事項を重複して聞かないよう必要最小限だけ確認してください。\
             要望や過去の記憶・Daihon シナリオから仕様がすでに十分明確な場合や、単純な続きの作業指示の場合は needs_clarification: false, questions: [] にしてください。",
            CLARIFY_SCHEMA,
            &user,
            repo_root,
        )?;
        let questions: Vec<ClarificationQuestion> = w
            .questions
            .into_iter()
            .enumerate()
            .filter(|(_, q)| !q.question.trim().is_empty())
            .map(|(idx, q)| ClarificationQuestion {
                id: if q.id.trim().is_empty() {
                    format!("q{}", idx + 1)
                } else {
                    q.id.trim().to_string()
                },
                question: q.question.trim().to_string(),
                why: q.why.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
                options: q
                    .options
                    .into_iter()
                    .filter(|o| !o.label.trim().is_empty())
                    .map(|o| ClarificationOption {
                        label: o.label.trim().to_string(),
                        recommended: o.recommended,
                        detail: o.detail.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
                    })
                    .collect(),
            })
            .collect();
        Ok(ClarifyDraft {
            needs_clarification: w.needs_clarification && !questions.is_empty(),
            intro: w.intro.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            questions,
        })
    }

    fn plan(&self, req: &PlanRequest) -> BrainResult<PlanDraft> {
        let cap_section = if req.existing_capabilities.is_empty() {
            "（Daihon にまだチェック項目がありません。ユーザーが実際に触って確かめられる『できること』チェックリスト候補を capabilities に `s1-c1`, `s1-c2` ... で提案してください）".to_string()
        } else {
            let lines: Vec<String> = req
                .existing_capabilities
                .iter()
                .map(|c| format!("- `{}` [{}]: {}", c.daihon_check_id, c.mode, c.title))
                .collect();
            format!(
                "以下は Daihon 正本のチェック項目です（変更・削除禁止）。すべてのステップの `capability_ids` は必ずこの ID のいずれかへ紐づけ、抜けが出ないようにしてください:\n{}",
                lines.join("\n")
            )
        };
        let user = format!(
            "## プロジェクト\n{} (root: {})\n\n## ユーザーの要望（原文）\n{}\n\n## 直近の会話\n{}\n\n## 関連する記憶（出典付き）\n{}\n\n## Daihon の状態\n{}\n\n## できることチェックリスト（Daihon 正本）\n{}",
            req.project_name,
            req.project_root.as_deref().unwrap_or("未設定"),
            req.request,
            conversation_section(&req.conversation),
            memories_section(&req.memories),
            daihon_section(&req.daihon),
            cap_section,
        );
        let (task, schema) = if req.parallel_parts_mode {
            (
                "要望・シナリオをすぐ実装せず、責務が明確で単体テスト可能な「パーツ（部品）」へ自動で細かく分割した並列開発プランを作成してください。\
                 パーツの数に上限は設けません（シナリオの規模に応じて必要なだけ細かく分割してよい）。\
                 独立して開発できるパーツ同士は depends_on を空（または共通基盤のみ）にして並列開発しやすくし、ファイル範囲（expected_paths）が他パーツと衝突しないよう配慮してください。\
                 各パーツは必ず1つ以上の「できること」項目（capability_ids = daihon_check_id）へ紐づけ、抜けがないようにしてください。\
                 mode が manual の「できること」項目には、人間が迷わず実機で確認できるよう manual_steps（準備→操作→OK 判定基準の順）と manual_commands（必要なコピペ用コマンド）を必ず書いてください（既存の Daihon 正本に manual 項目がある場合も、同じ daihon_check_id に対して manual_steps / manual_commands を添えてください）。\
                 各パーツに part_key・depends_on・capability_ids・acceptance_criteria（意図どおりか判断する基準）・verification_commands（そのパーツ単体のテストコマンド）・推奨作業エージェント（設計→claude、実装既定→agy、テスト/検証/修正→codex、ドキュメント/調査→agy）を必ず付けてください。\
                 全パーツ統合後の検証コマンドはトップレベルの verification_commands に書き、Daihon に未達シナリオがあればその開通を本筋にしてください。",
                PARALLEL_PARTS_PLAN_SCHEMA,
            )
        } else {
            (
                "要望をすぐ実装せず、実装方針と 2〜6 個のステップから成るプランを作成してください。\
                 各ステップには推奨作業エージェント（設計→claude、実装既定→agy、テスト・検証・修正→codex、定型・ドキュメント・調査→agy）を付けます。\
                 過去の決定や他プロジェクトの判断を使う場合は、どのプロジェクトのどの記録かを明記してください。\
                 Daihon に未達シナリオがあれば、その停止ステップの開通を本筋にしてください。",
                PLAN_SCHEMA,
            )
        };
        let repo_root = req.project_root.as_deref().map(Path::new);
        let w: PlanWire = self.structured_with_repo(task, schema, &user, repo_root)?;
        let mut command_purposes: BTreeMap<String, String> = w
            .command_purposes
            .into_iter()
            .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
            .filter(|(k, v)| !k.is_empty() && !v.is_empty())
            .collect();
        let capabilities: Vec<CapabilityDraft> = w
            .capabilities
            .into_iter()
            .enumerate()
            .filter(|(_, c)| !c.title.trim().is_empty())
            .map(|(idx, c)| {
                let raw_id = if !c.daihon_check_id.trim().is_empty() {
                    c.daihon_check_id.trim().to_string()
                } else if !c.alt_id.trim().is_empty() {
                    c.alt_id.trim().to_string()
                } else {
                    format!("s1-c{}", idx + 1)
                };
                let mode = if c.mode.trim().eq_ignore_ascii_case("manual") {
                    "manual".into()
                } else {
                    "auto".into()
                };
                CapabilityDraft {
                    daihon_check_id: raw_id,
                    title: c.title.trim().to_string(),
                    mode,
                    manual_steps: c
                        .manual_steps
                        .into_iter()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect(),
                    manual_commands: c
                        .manual_commands
                        .into_iter()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect(),
                }
            })
            .collect();
        let steps: Vec<StepDraft> = w
            .steps
            .into_iter()
            .filter(|s| !s.title.trim().is_empty())
            .map(|s| {
                let part_verify = split_commands(s.verification_commands, &mut command_purposes);
                StepDraft {
                    kind: TaskKind::parse(&s.kind),
                    instructions: if s.instructions.trim().is_empty() {
                        s.title.clone()
                    } else {
                        s.instructions
                    },
                    title: s.title,
                    expected_paths: s.expected_paths,
                    recommended_worker: WorkerKind::parse(&s.recommended_worker),
                    part_key: s.part_key.map(|k| k.trim().to_string()).filter(|k| !k.is_empty()),
                    depends_on: s.depends_on,
                    capability_ids: s
                        .capability_ids
                        .into_iter()
                        .map(|id| id.trim().to_string())
                        .filter(|id| !id.is_empty())
                        .collect(),
                    acceptance_criteria: s.acceptance_criteria,
                    verification_commands: part_verify,
                }
            })
            .collect();
        if steps.is_empty() {
            return Err(BrainError::BadResponse("プランにステップがありません".into()));
        }
        let verification_commands = split_commands(w.verification_commands, &mut command_purposes);
        let usage_commands = split_commands(w.usage_commands, &mut command_purposes);
        Ok(PlanDraft {
            goal: if w.goal.trim().is_empty() {
                super::deterministic::goal_from_request(&req.request)
            } else {
                w.goal
            },
            summary: w.summary,
            approach: w.approach,
            steps,
            verification_commands,
            usage_commands,
            command_purposes,
            deliverable: w.deliverable,
            memory_references: w.memory_references,
            assumptions: w
                .assumptions
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            capabilities,
        })
    }

    fn review_and_decide_next(&self, req: &ReviewRequest) -> BrainResult<ReviewDecision> {
        let deviations = if req.deviations.is_empty() {
            "（検知なし）".to_string()
        } else {
            req.deviations
                .iter()
                .map(|d| format!("- {}: {}", d.kind.label_ja(), d.detail))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let user = format!(
            "{}\n\n## 今回のステップ\nStep {}/{}: {}\n指示: {}\n変更してよい範囲: {}\n\n## 作業エージェントの結果\nworker: {} / exit: {:?} / timeout: {}\n変更ファイル: {}\n報告: {}\nstdout(末尾):\n{}\nstderr(末尾):\n{}\n\n## 検知された逸脱\n{}\n\n## Daihon\n{}\n\n再実行回数: {}/{}",
            req.context_prompt,
            req.step.position,
            req.step.total,
            req.step.title,
            req.step.instructions,
            if req.step.expected_paths.is_empty() { "制限なし".into() } else { req.step.expected_paths.join(", ") },
            req.result.worker,
            req.result.exit_code,
            req.result.timed_out,
            req.result.changed_files.join(", "),
            req.result.marker_summary.as_deref().unwrap_or("-"),
            req.result.stdout_tail,
            req.result.stderr_tail,
            deviations,
            daihon_section(&req.daihon),
            req.attempt,
            req.max_attempts,
        );
        let w: ReviewWire = self.structured(
            "作業エージェントの結果を解釈し、次の行動を決めてください。逸脱があれば retry とし、本筋へ引き戻す明確な軌道修正指示を書きます。\
             回復不能なら abort、問題がなければ continue です。step_summary は後続ステップへ引き継ぐ簡潔な成果要約にしてください。",
            r#"{"verdict": "continue|retry|abort", "step_summary": "成果の要約", "correction_instruction": "retry 時の軌道修正指示（不要なら null）"}"#,
            &user,
        )?;
        let verdict = match w.verdict.trim().to_ascii_lowercase().as_str() {
            "retry" => ReviewVerdict::Retry,
            "abort" => ReviewVerdict::Abort,
            "continue" => ReviewVerdict::Continue,
            other => return Err(BrainError::BadResponse(format!("unknown verdict {other:?}"))),
        };
        Ok(ReviewDecision {
            verdict,
            step_summary: w.step_summary,
            correction_instruction: w.correction_instruction.filter(|s| !s.trim().is_empty()),
        })
    }

    fn answer_cross_project_qa(&self, req: &QaRequest) -> BrainResult<QaDraft> {
        let records = req
            .groups
            .iter()
            .flat_map(|g| g.hits.iter())
            .map(MemorySnippet::prompt_line)
            .collect::<Vec<_>>()
            .join("\n");
        let user = format!(
            "## 質問\n{}\n\n## 現在作業中のプロジェクト\n{}\n\n## 検索で見つかった記録（これ以外の事実は使わない）\n{}",
            req.question, req.current_project_name, records
        );
        let w: QaWire = self.structured(
            "記録だけを根拠に質問へ答えてください。「意味・内容」「出典プロジェクト名と記録の参照」「決まった背景・文脈」を必ず含めます。\
             複数プロジェクトに同名の記録があればプロジェクト別に分けて示します。記録にないことは書かないこと。\
             cited_record_ids には根拠にした記録の id を列挙します。",
            r#"{"answer": "回答本文（Markdown）", "cited_record_ids": ["記録の id"]}"#,
            &user,
        )?;
        if w.answer.trim().is_empty() {
            return Err(BrainError::BadResponse("empty answer".into()));
        }
        Ok(QaDraft {
            answer: w.answer,
            cited_record_ids: w.cited_record_ids,
        })
    }

    fn compose_final_report(&self, req: &ReportRequest) -> BrainResult<ReportDraft> {
        let steps = req
            .steps
            .iter()
            .map(|s| {
                format!(
                    "- Step {} {} [{}] 試行 {} 回: {}",
                    s.position,
                    s.title,
                    s.worker.as_deref().unwrap_or("-"),
                    s.attempts,
                    s.summary
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let verifs = req
            .verifications
            .iter()
            .map(|v| format!("- `{}` ({}) → exit {:?}", v.command, v.purpose, v.exit_code))
            .collect::<Vec<_>>()
            .join("\n");
        let user = format!(
            "## 要望\n{}\n## プラン\n{}\n{}\n## 成果物\n{}\n## 実行したステップ\n{}\n## 検証結果\n{}\n## 動作確認済みの利用コマンド\n{}\n## 作業ディレクトリ\n{}",
            req.request,
            req.plan_summary,
            req.approach,
            req.deliverable.as_deref().unwrap_or("-"),
            steps,
            verifs,
            req.usage_commands.join("\n"),
            req.project_root.as_deref().unwrap_or("-"),
        );
        let w: ReportWire = self.structured(
            "完成した成果物についてユーザー向けの完了報告を書いてください。overview は成果物の概要、usage_steps は具体的な使い方手順です。\
             コマンドは「動作確認済みの利用コマンド」と検証結果で成功したものだけを使い、新しいコマンドを作らないこと。",
            r#"{"overview": "成果物の概要", "usage_steps": ["手順1", "手順2"]}"#,
            &user,
        )?;
        Ok(ReportDraft {
            overview: w.overview,
            usage_steps: w.usage_steps,
        })
    }

    fn chat(&self, req: &ChatRequest) -> BrainResult<String> {
        self.chat_streaming(req, &mut |_| {})
    }

    fn chat_streaming(
        &self,
        req: &ChatRequest,
        on_delta: &mut dyn FnMut(&str),
    ) -> BrainResult<String> {
        let repo_root = req.project_root.as_deref().map(Path::new);
        let running_section = if req.active_agents.is_empty() {
            "現在稼働中の作業エージェント・サブエージェントは 0 台です。".to_string()
        } else {
            req.active_agents.join("\n")
        };
        let user = format!(
            "## プロジェクト\n{} (root: {})\n## 現在のプラン\n{}\n## 現在稼働中のエージェント（実プロセス基準）\n{}\n## Daihon\n{}\n## 関連する記憶\n{}\n## 直近の会話\n{}\n## ユーザーのメッセージ\n{}",
            req.project_name,
            req.project_root.as_deref().unwrap_or("未設定"),
            req.active_plan.as_deref().unwrap_or("なし"),
            running_section,
            daihon_section(&req.daihon),
            memories_section(&req.memories),
            conversation_section(&req.conversation),
            req.message
        );
        let preamble = self.preamble(repo_root, &user);
        let can_read_repo = self.completer.supports_repo_read() && repo_root.is_some_and(Path::is_dir);
        let has_att = crate::attachments::has_attachments_block(&user);
        let repo_hint = if can_read_repo {
            "使い方・動作確認手順・コマンド・現在の実装内容について質問された場合は、推測せず対象リポジトリの README・docs・設定ファイル・CLI エントリポイントなどを読み取り専用で素早く確認し、そのままコピペして実行できる具体的な手順や正確な答えをその場で返してください（手順を案内するためだけに不要な「手順書作成プラン」を提案しないこと）。"
        } else {
            ""
        };
        let att_hint = if has_att {
            "添付されたスクリーンショットやファイルがある場合は、必ず中身を読み取って具体的な状況・要点を踏まえて回答してください。"
        } else {
            ""
        };
        let system = format!(
            "{preamble}\n\n## タスク\nユーザーと自然に会話してください。\
             {repo_hint}{att_hint}\
             重要: 通常チャット（この応答）からはコード変更や作業エージェントの起動ができません。\
             そのため、口頭だけで「修正プラン」を書いて『進めてと言ってください』『作業エージェントを起動すれば実装に入れます』などと返してはいけません。\
             - ユーザーがバグ修正・機能追加・コード変更・設定変更などを依頼している場合は、説明の末尾に必ず独立行で `KANTOKU_CREATE_PLAN: <具体的な修正・実装依頼の1行要約>` を出力してください（Kantoku 本体が自動で実行可能なプランカードを生成します）。\
             - すでに直前の会話で方針や修正案を合意しており、ユーザーが『進めて』『お願いします』『やって』等と実行を求めている場合は、独立行で `KANTOKU_START_PLAN: <具体的な修正・実装依頼の1行要約>` を出力してください（Kantoku 本体が自動でプランを作成・承認し作業エージェントを起動します）。\
             - 単なる質問・調査・使い方案内・雑談のときはこれらのマーカーを出さないこと。\
             「## 現在稼働中のエージェント」に記載された実プロセスだけを事実として扱い、稼働中が 0 台なら「今動いているエージェントはいない」と正直に答えること。\
             起動していないエージェントの結果を待っているような発言は絶対にしないこと。プレーンテキスト（必要なら Markdown の箇条書きやコードブロック）で答えます。"
        );
        let text = self
            .completer
            .complete_with_repo_stream(&system, &user, repo_root, on_delta)?;
        let text = text.trim();
        if text.is_empty() {
            return Err(BrainError::BadResponse("empty chat reply".into()));
        }
        Ok(text.to_string())
    }

    fn generate_manual_guide(&self, req: &ManualGuideRequest) -> BrainResult<ManualGuideDraft> {
        let parts_str = if req.linked_parts.is_empty() {
            "（なし）".to_string()
        } else {
            req.linked_parts.join("\n")
        };
        let cmds_str = if req.usage_commands.is_empty() {
            "（なし）".to_string()
        } else {
            req.usage_commands
                .iter()
                .map(|c| format!("- `{c}`"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let files_str = if req.changed_files.is_empty() {
            "（なし）".to_string()
        } else {
            req.changed_files
                .iter()
                .take(20)
                .map(|f| format!("- `{f}`"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let user = format!(
            "## プロジェクト\n{} (root: {})\n\n## プランの目標\n{}\n\n## 確認したい手動チェック項目\n- ID: `{}`\n- 内容: {}\n\n## 関連パーツの完了報告・受け入れ基準\n{}\n\n## 変更・作成されたファイル\n{}\n\n## 既知の利用コマンド\n{}\n\n## 実装方針（抜粋）\n{}",
            req.project_name,
            req.project_root.as_deref().unwrap_or("未設定"),
            req.plan_goal,
            req.check_id,
            req.check_title,
            parts_str,
            files_str,
            cmds_str,
            preview(&req.plan_approach),
        );
        let repo_root = req.project_root.as_deref().map(Path::new);
        let w: ManualGuideWire = self.structured_with_repo(
            "ユーザーが迷わずにこの `[manual]` チェック項目を自分の手元（実機）で検証し、OK / NG を判断できる具体的な手順書を作ってください。\
             必要なら対象リポジトリの関連ドキュメント（docs/ や README、CLI 引数定義など最大 3 ファイル程度）を読み取り専用で確認し、推測ではなく実際に動くコマンド・パス・操作手順だけを書いてください。\
             steps は 3〜6 ステップの簡潔な日本語（準備・起動 → 操作 → 画面/ログ/ファイルで何を確認すれば OK か）にし、commands にはそのままコピペ実行できるコマンドだけを入れてください。",
            MANUAL_GUIDE_SCHEMA,
            &user,
            repo_root,
        )?;
        let steps: Vec<String> = w
            .steps
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let commands: Vec<String> = w
            .commands
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if steps.is_empty() {
            return Err(BrainError::BadResponse("empty manual verification steps".into()));
        }
        Ok(ManualGuideDraft { steps, commands })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn extracts_json_from_fences_and_prose() {
        let t = "考えた結果です。\n```json\n{\"a\": \"}{\", \"b\": {\"c\": 1}}\n```\n以上";
        assert_eq!(extract_json_object(t), Some("{\"a\": \"}{\", \"b\": {\"c\": 1}}"));
        assert_eq!(extract_json_object("no json {here} {\"x\":1}"), Some("{\"x\":1}"));
        assert_eq!(extract_json_object("nothing"), None);
    }

    struct Canned(Mutex<Vec<String>>);
    impl TextCompleter for Canned {
        fn label(&self) -> String {
            "canned".into()
        }
        fn complete(&self, _s: &str, _u: &str) -> BrainResult<String> {
            Ok(self.0.lock().unwrap().remove(0))
        }
    }

    #[test]
    fn parses_plan_and_rejects_empty_plan() {
        let brain = LlmBrain::new(Canned(Mutex::new(vec![
            r#"{"goal":"g","summary":"s","approach":"a","steps":[{"title":"実装","kind":"implement","instructions":"do","recommended_worker":"claude"}]}"#.into(),
            r#"{"goal":"g","steps":[]}"#.into(),
        ])));
        let req = PlanRequest {
            project_name: "p".into(),
            project_root: None,
            request: "r".into(),
            conversation: vec![],
            memories: vec![],
            daihon: None,
            existing_capabilities: vec![],
            parallel_parts_mode: false,
        };
        let p = brain.plan(&req).unwrap();
        assert_eq!(p.steps[0].kind, Some(TaskKind::Implement));
        assert_eq!(p.steps[0].recommended_worker, Some(WorkerKind::Claude));
        assert!(brain.plan(&req).is_err());
    }

    fn plan_req() -> PlanRequest {
        PlanRequest {
            project_name: "p".into(),
            project_root: None,
            request: "r".into(),
            conversation: vec![],
            memories: vec![],
            daihon: None,
            existing_capabilities: vec![],
            parallel_parts_mode: false,
        }
    }

    #[test]
    fn plan_schema_demands_structured_markdown_approach_and_command_purposes() {
        assert!(PLAN_SCHEMA.contains("Markdown の見出し"));
        assert!(PLAN_SCHEMA.contains("箇条書き（`- `）"));
        assert!(PLAN_SCHEMA.contains("番号リスト（`1. `）"));
        assert!(PLAN_SCHEMA.contains("\"command_purposes\""));
        // The schema examples themselves must stay valid JSON for the model.
        let v: serde_json::Value = serde_json::from_str(PLAN_SCHEMA).unwrap();
        assert!(v["command_purposes"].is_object());
        let vp: serde_json::Value = serde_json::from_str(PARALLEL_PARTS_PLAN_SCHEMA).unwrap();
        assert!(vp["steps"][0]["part_key"].is_string());
        assert!(vp["steps"][0]["depends_on"].is_array());
        assert!(vp["steps"][0]["acceptance_criteria"].is_array());
    }

    #[test]
    fn plan_parses_command_purposes_in_both_formats_and_stays_backward_compatible() {
        let brain = LlmBrain::new(Canned(Mutex::new(vec![
            // Original format: plain strings, no purposes.
            r#"{"goal":"g","steps":[{"title":"t"}],"verification_commands":["cargo test"],"usage_commands":["./run.sh"]}"#.into(),
            // Map + inline objects (map wins on conflict).
            r#"{"goal":"g","steps":[{"title":"t"}],
                "verification_commands":["uv sync", {"command":"pytest -q","purpose":"単体テストが全て通ることを確かめる"}, {"command":"uv sync","purpose":"inline"}],
                "usage_commands":[{"command":"uv run app live --engine dsp"}],
                "command_purposes":{"uv sync":"依存関係をインストールする", " ":"x"}}"#.into(),
        ])));
        let p = brain.plan(&plan_req()).unwrap();
        assert_eq!(p.verification_commands, ["cargo test"]);
        assert_eq!(p.usage_commands, ["./run.sh"]);
        assert!(p.command_purposes.is_empty());

        let p = brain.plan(&plan_req()).unwrap();
        assert_eq!(p.verification_commands, ["uv sync", "pytest -q", "uv sync"]);
        assert_eq!(p.usage_commands, ["uv run app live --engine dsp"]);
        assert_eq!(p.command_purposes.get("uv sync").unwrap(), "依存関係をインストールする");
        assert_eq!(p.command_purposes.get("pytest -q").unwrap(), "単体テストが全て通ることを確かめる");
        assert_eq!(p.command_purposes.len(), 2);
    }
}
