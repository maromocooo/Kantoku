//! Japanese-aware cross-project search over the context store.
//!
//! There is no morphological analyser here on purpose: questions sent to the
//! overseer are short (「seguito プロジェクトのト書きってどういう意味だっけ？」), so
//! the query is reduced to keywords by
//!   1. extracting a project hint (`X プロジェクト`, or a known project name),
//!   2. removing question phrases (`ってどういう意味`, `とは`, `だっけ`, ...),
//!   3. splitting on punctuation and particles, and
//!   4. adding every stored glossary term that literally occurs in the query
//!      (dictionary matching, which handles terms containing kana).
//!
//! Records are then scored in Rust. When nothing scores, the result is empty —
//! callers must treat that as "no record", never as licence to guess.

use std::collections::{BTreeMap, HashSet};

use rusqlite::params_from_iter;
use serde::{Deserialize, Serialize};

use super::{MemoryStore, Project, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HitKind {
    Term,
    Decision,
    Project,
    Message,
}

impl HitKind {
    pub fn label_ja(self) -> &'static str {
        match self {
            HitKind::Term => "用語",
            HitKind::Decision => "設計判断",
            HitKind::Project => "プロジェクト",
            HitKind::Message => "会話",
        }
    }
}

/// One search result with its provenance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    pub kind: HitKind,
    pub id: String,
    pub project_id: String,
    pub project_name: String,
    pub session_id: Option<String>,
    /// Term name, decision title, project name, or message role.
    pub title: String,
    /// Term meaning, decision conclusion, project description, or message text.
    pub body: String,
    /// Term context or decision rationale (the "why").
    pub context: Option<String>,
    pub tradeoffs: Option<String>,
    /// Where the record came from (`message:<id>`, a file path, ...). For
    /// records without an explicit reference this is `<table>:<id>`.
    pub source_ref: String,
    pub score: f64,
    pub matched_keywords: Vec<String>,
    pub recorded_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectHits {
    pub project_id: String,
    pub project_name: String,
    pub hits: Vec<SearchHit>,
}

/// Group hits per source project, keeping each group's internal order and
/// ordering groups by their best hit.
pub fn group_by_project(hits: &[SearchHit]) -> Vec<ProjectHits> {
    let mut groups: Vec<ProjectHits> = Vec::new();
    for hit in hits {
        match groups.iter_mut().find(|g| g.project_id == hit.project_id) {
            Some(g) => g.hits.push(hit.clone()),
            None => groups.push(ProjectHits {
                project_id: hit.project_id.clone(),
                project_name: hit.project_name.clone(),
                hits: vec![hit.clone()],
            }),
        }
    }
    groups
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedQuery {
    pub raw: String,
    pub normalized: String,
    /// Project name taken from `X プロジェクト` / `project X`.
    pub project_hint: Option<String>,
    pub keywords: Vec<String>,
}

// ---------------------------------------------------------------------------
// Text normalisation and query parsing
// ---------------------------------------------------------------------------

/// Full-width ASCII → half-width, ideographic space → space, ASCII lowercase.
pub fn normalize_text(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{3000}' => ' ',
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            _ => c,
        })
        .flat_map(|c| c.to_lowercase())
        .collect()
}

const PROJECT_WORDS: &[&str] = &["プロジェクト", "project", "リポジトリ", "repo"];

/// Question phrasing that carries no search meaning. Longest first so that
/// `ってどういう意味だっけ` is removed before `って`.
const STOP_PHRASES: &[&str] = &[
    "ってどういう意味だっけ",
    "ってどういう意味でしたっけ",
    "ってどういう意味ですか",
    "ってどういう意味",
    "ってなんだっけ",
    "って何だっけ",
    "ってなんですか",
    "って何ですか",
    "ってなに",
    "って何",
    "とはなんですか",
    "とは何ですか",
    "とはなに",
    "とは何",
    "について教えてください",
    "について教えて",
    "を教えてください",
    "を教えて",
    "教えてください",
    "教えて",
    "どういう意味",
    "どういうこと",
    "の意味",
    "意味",
    "でしたっけ",
    "なんだっけ",
    "何だっけ",
    "だっけ",
    "ですか",
    "なんで",
    "なぜ",
    "どうして",
    "どんな",
    "どういう",
    "決めた理由",
    "選んだ理由",
    "の理由",
    "理由",
    "の違い",
    "違い",
    "について",
    "とは",
    "って",
    "what is",
    "what's",
    "what does",
    "mean",
    "meaning of",
    "何",
    "なに",
];

const PARTICLES: &[char] = &['の', 'は', 'が', 'を', 'に', 'で', 'と', 'も', 'や', 'へ'];

fn is_separator(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '、' | '。' | ',' | '.' | '?' | '？' | '!' | '！' | '「' | '」' | '『' | '』' | '`'
                | '"' | '\'' | '(' | ')' | '（' | '）' | ':' | '：' | '・' | '/' | '［' | '］'
                | '[' | ']'
        )
}

fn is_hiragana(c: char) -> bool {
    ('\u{3041}'..='\u{309F}').contains(&c)
}

fn is_ascii_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// Take the last token of `before` (the text preceding a project word).
fn last_token(before: &str) -> Option<String> {
    let tok: String = before
        .trim_end()
        .chars()
        .rev()
        .take_while(|c| !is_separator(*c))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let tok = tok.trim_start_matches(PARTICLES).to_string();
    (!tok.is_empty()).then_some(tok)
}

fn first_token(after: &str) -> Option<String> {
    let tok: String = after
        .trim_start()
        .trim_start_matches(['`', '「', '『', '"'])
        .chars()
        .take_while(|c| !is_separator(*c))
        .collect();
    (!tok.is_empty() && tok.chars().all(is_ascii_word)).then_some(tok)
}

/// Strip quote marks around a token: `` `seguito` `` → `seguito`.
fn unquote(s: &str) -> String {
    s.trim()
        .trim_matches(['`', '「', '」', '『', '』', '"', '\''])
        .trim()
        .to_string()
}

const ENGLISH_STOPWORDS: &[&str] = &[
    "a", "an", "the", "in", "of", "for", "on", "at", "to", "is", "are", "was", "this", "that",
    "my", "our", "your", "which", "what", "about", "from",
];

/// `X プロジェクト` — the (possibly quoted) token before the project word.
/// Returns the token and the byte offset where it starts.
fn hint_before(n: &str, start: usize) -> Option<(String, usize)> {
    let before = n[..start].trim_end();
    if let Some(b) = before.strip_suffix(['`', '」', '』', '"']) {
        if let Some(i) = b.rfind(['`', '「', '『', '"']) {
            let tok = unquote(&b[i..]);
            if !tok.is_empty() {
                return Some((tok, i));
            }
        }
    }
    let tok = last_token(before)?;
    Some((tok.clone(), before.len() - tok.len()))
}

/// `project X` — the ASCII token after the project word, and its end offset.
fn hint_after(n: &str, end: usize) -> Option<(String, usize)> {
    let tok = first_token(&n[end..])?;
    let at = end + n[end..].find(tok.as_str())?;
    Some((tok.clone(), at + tok.len()))
}

fn plausible_hint(tok: &str) -> bool {
    !tok.chars().all(is_hiragana) && !ENGLISH_STOPWORDS.contains(&tok)
}

/// Find `X プロジェクト` (or `project X`) and return (hint, byte range to cut).
fn find_project_hint(n: &str) -> Option<(String, std::ops::Range<usize>)> {
    for word in PROJECT_WORDS {
        let mut search_from = 0;
        while let Some(rel) = n[search_from..].find(word) {
            let start = search_from + rel;
            let end = start + word.len();
            search_from = end;
            if word.is_ascii() {
                // Skip ASCII words embedded in longer words ("projects", "subproject").
                let prev = n[..start].chars().next_back();
                let next = n[end..].chars().next();
                if prev.is_some_and(is_ascii_word) || next.is_some_and(is_ascii_word) {
                    continue;
                }
                if let Some((tok, tok_end)) = hint_after(n, end).filter(|(t, _)| plausible_hint(t)) {
                    return Some((tok, start..tok_end));
                }
            }
            if let Some((tok, tok_start)) = hint_before(n, start).filter(|(t, _)| plausible_hint(t)) {
                let mut cut_end = end;
                // Drop the possessive particle: `X プロジェクトの`.
                if n[cut_end..].starts_with('の') {
                    cut_end += 'の'.len_utf8();
                }
                return Some((tok, tok_start..cut_end));
            }
        }
    }
    None
}

/// Split a chunk at particles that sit between two content characters
/// (`ト書きと台本` → `ト書き`, `台本`), and trim leading/trailing particles.
fn split_particles(chunk: &str) -> Vec<String> {
    let chars: Vec<char> = chunk.chars().collect();
    let mut parts = Vec::new();
    let mut cur = String::new();
    for (i, &c) in chars.iter().enumerate() {
        let next = chars.get(i + 1).copied();
        let boundary = PARTICLES.contains(&c)
            && !cur.is_empty()
            && next.is_some_and(|n| !is_hiragana(n));
        if boundary {
            parts.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    parts.push(cur);
    parts
        .into_iter()
        .map(|p| {
            p.trim_start_matches(PARTICLES)
                .trim_end_matches(PARTICLES)
                .to_string()
        })
        .filter(|p| p.chars().count() >= 2 && !p.chars().all(is_hiragana))
        .collect()
}

/// Reduce a natural-language question to a project hint and keywords.
pub fn parse_query(query: &str) -> ParsedQuery {
    let normalized = normalize_text(query.trim());
    let mut rest = normalized.clone();
    let project_hint = find_project_hint(&normalized).map(|(hint, range)| {
        rest.replace_range(range, " ");
        hint
    });

    for phrase in STOP_PHRASES {
        rest = rest.replace(phrase, " ");
    }

    let mut keywords = Vec::new();
    let mut seen = HashSet::new();
    for chunk in rest.split(is_separator).filter(|c| !c.is_empty()) {
        for kw in split_particles(chunk) {
            if seen.insert(kw.clone()) {
                keywords.push(kw);
            }
        }
    }
    ParsedQuery {
        raw: query.to_string(),
        normalized,
        project_hint,
        keywords,
    }
}

/// Does `needle` occur in `haystack` as a whole word? ASCII needles must not be
/// glued to other ASCII letters (so `db` does not match `dbeaver`); CJK needles
/// match anywhere.
pub fn contains_word(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let ascii_edges = needle.chars().next().is_some_and(is_ascii_word)
        || needle.chars().next_back().is_some_and(is_ascii_word);
    if !ascii_edges {
        return haystack.contains(needle);
    }
    haystack.match_indices(needle).any(|(i, m)| {
        let prev = haystack[..i].chars().next_back();
        let next = haystack[i + m.len()..].chars().next();
        let first = needle.chars().next().unwrap();
        let last = needle.chars().next_back().unwrap();
        let glued_before = is_ascii_word(first) && prev.is_some_and(is_ascii_word);
        let glued_after = is_ascii_word(last) && next.is_some_and(is_ascii_word);
        !glued_before && !glued_after
    })
}

fn resolve_projects(projects: &[Project], hint: &str) -> Vec<Project> {
    let h = normalize_text(&unquote(hint));
    if h.is_empty() {
        return Vec::new();
    }
    let exact: Vec<Project> = projects
        .iter()
        .filter(|p| normalize_text(&p.name) == h)
        .cloned()
        .collect();
    if !exact.is_empty() {
        return exact;
    }
    // `あのseguito` style: hint ends with the project name.
    let suffix: Vec<Project> = projects
        .iter()
        .filter(|p| {
            let name = normalize_text(&p.name);
            name.chars().count() >= 2 && h.ends_with(&name)
        })
        .cloned()
        .collect();
    if !suffix.is_empty() {
        return suffix;
    }
    // Abbreviated hint (`seguito` for `seguito-app`).
    if h.chars().count() >= 4 {
        return projects
            .iter()
            .filter(|p| normalize_text(&p.name).starts_with(&h))
            .cloned()
            .collect();
    }
    Vec::new()
}

/// Projects whose name literally appears in the normalized query.
fn mentioned_projects(projects: &[Project], normalized: &str) -> Vec<Project> {
    projects
        .iter()
        .filter(|p| {
            let name = normalize_text(&p.name);
            name.chars().count() >= 3 && contains_word(normalized, &name)
        })
        .cloned()
        .collect()
}

// ---------------------------------------------------------------------------
// Scoring
// ---------------------------------------------------------------------------

struct Scorer<'a> {
    keywords: &'a [String],
}

impl Scorer<'_> {
    /// Sum `weight` for each keyword found in `text`, recording matches.
    fn field(&self, text: Option<&str>, weight: f64, matched: &mut Vec<String>) -> f64 {
        let Some(text) = text else { return 0.0 };
        let text = normalize_text(text);
        let mut score = 0.0;
        for kw in self.keywords {
            if contains_word(&text, kw) {
                score += weight;
                if !matched.contains(kw) {
                    matched.push(kw.clone());
                }
            }
        }
        score
    }

    /// How well a record *name* (term / project name) matches.
    fn name(&self, name: &str, matched: &mut Vec<String>) -> f64 {
        let name = normalize_text(name);
        let mut best = 0.0f64;
        for kw in self.keywords {
            let s = if name == *kw {
                100.0
            } else if name.chars().count() >= 2 && contains_word(kw, &name) {
                70.0
            } else if contains_word(&name, kw) {
                50.0
            } else {
                0.0
            };
            if s > 0.0 && !matched.contains(kw) {
                matched.push(kw.clone());
            }
            best = best.max(s);
        }
        best
    }
}

const MIN_SCORE: f64 = 10.0;
/// Other-project records must match by name/title (not just a passing word in
/// a long text) before they are offered as context for the current project.
const OTHER_PROJECT_MIN_SCORE: f64 = 40.0;
const MESSAGE_CANDIDATES: usize = 200;

/// Context for the overseer's next decision: memories of the current project
/// and, kept clearly separate, strongly related memories of other projects.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextBundle {
    pub current_project_id: String,
    pub current_project_name: String,
    pub query: String,
    pub current: Vec<SearchHit>,
    pub other_projects: Vec<SearchHit>,
}

impl ContextBundle {
    pub fn is_empty(&self) -> bool {
        self.current.is_empty() && self.other_projects.is_empty()
    }

    /// Render as a prompt section with explicit provenance on every line, so
    /// the model cannot confuse another project's decision with this one's.
    pub fn to_prompt_section(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "## 現在のプロジェクト「{}」の記憶\n",
            self.current_project_name
        ));
        if self.current.is_empty() {
            out.push_str("- （該当する記録なし）\n");
        }
        for hit in &self.current {
            out.push_str(&render_hit(hit));
        }
        out.push_str("\n## 他プロジェクトの関連記憶（参考情報。現在のプロジェクトの決定ではない）\n");
        if self.other_projects.is_empty() {
            out.push_str("- （該当する記録なし）\n");
        }
        for hit in &self.other_projects {
            out.push_str(&render_hit(hit));
        }
        out
    }
}

fn render_hit(hit: &SearchHit) -> String {
    let mut line = format!("- [{}] {}: {}", hit.kind.label_ja(), hit.title, hit.body);
    if let Some(ctx) = &hit.context {
        line.push_str(&format!("（背景: {ctx}）"));
    }
    line.push_str(&format!(
        " 〔出典: project={} ({}), session={}, ref={}〕\n",
        hit.project_name,
        hit.project_id,
        hit.session_id.as_deref().unwrap_or("-"),
        hit.source_ref
    ));
    line
}

impl MemoryStore {
    /// Search glossary terms, decisions, projects and messages across all
    /// projects for a natural-language (Japanese or English) question.
    ///
    /// * `project_hint` — explicit project name; overrides any hint parsed
    ///   from the query. An unknown project yields an empty result.
    /// * Without any hint every project is searched and same-named terms from
    ///   different projects are all returned, each with its own provenance.
    /// * An empty `Vec` means "no record" — never fabricate an answer from it.
    pub fn search_cross_project(
        &self,
        query: &str,
        project_hint: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SearchHit>> {
        let parsed = parse_query(query);
        let projects = self.list_projects()?;

        let hint = project_hint
            .map(str::to_string)
            .or_else(|| parsed.project_hint.clone());
        let scope: Option<Vec<Project>> = match hint {
            Some(h) => {
                let matched = resolve_projects(&projects, &h);
                if matched.is_empty() {
                    return Ok(Vec::new());
                }
                Some(matched)
            }
            None => {
                let mentioned = mentioned_projects(&projects, &parsed.normalized);
                (!mentioned.is_empty()).then_some(mentioned)
            }
        };

        // Keywords must not include the project names that defined the scope.
        let scope_names: HashSet<String> = scope
            .iter()
            .flatten()
            .map(|p| normalize_text(&p.name))
            .collect();
        let mut keywords: Vec<String> = parsed
            .keywords
            .iter()
            .filter(|k| !scope_names.contains(*k))
            .map(|k| {
                // `seguitoのト書き` with an implicit hint leaves the name glued on.
                let mut k = k.clone();
                for name in &scope_names {
                    if let Some(rest) = k.strip_prefix(name.as_str()) {
                        k = rest.trim_start_matches(PARTICLES).to_string();
                    }
                }
                k
            })
            .filter(|k| k.chars().count() >= 2)
            .collect();

        let scope_ids: Option<Vec<String>> =
            scope.as_ref().map(|s| s.iter().map(|p| p.id.clone()).collect());
        self.add_dictionary_terms(&parsed.normalized, scope_ids.as_deref(), &scope_names, &mut keywords)?;
        dedupe(&mut keywords);

        if keywords.is_empty() {
            // 「seguito プロジェクトって何？」 — answer with the project itself.
            return Ok(match scope {
                Some(s) => s.iter().map(project_hit_self).take(limit).collect(),
                None => Vec::new(),
            });
        }

        let mut hits = self.scored_hits(&keywords, scope_ids.as_deref(), &projects, query)?;
        sort_hits(&mut hits);
        hits.truncate(limit);
        Ok(hits)
    }

    /// Recall memories relevant to `query` for work on `current_project_id`:
    /// current-project hits (any session, past or present) plus other-project
    /// hits that pass a stricter relevance bar. Conversation snippets from
    /// other projects are never included.
    pub fn recall_for_project(
        &self,
        current_project_id: &str,
        query: &str,
        limit: usize,
    ) -> Result<ContextBundle> {
        let current = self.get_project(current_project_id)?;
        let parsed = parse_query(query);
        let projects = self.list_projects()?;
        let mut keywords = parsed.keywords.clone();
        self.add_dictionary_terms(&parsed.normalized, None, &HashSet::new(), &mut keywords)?;
        dedupe(&mut keywords);

        let mut hits = if keywords.is_empty() {
            Vec::new()
        } else {
            self.scored_hits(&keywords, None, &projects, query)?
        };
        sort_hits(&mut hits);

        let (mine, others): (Vec<_>, Vec<_>) = hits
            .into_iter()
            .partition(|h| h.project_id == current.id);
        let others = others
            .into_iter()
            .filter(|h| h.kind != HitKind::Message && h.score >= OTHER_PROJECT_MIN_SCORE)
            .take(limit)
            .collect();
        Ok(ContextBundle {
            current_project_id: current.id.clone(),
            current_project_name: current.name.clone(),
            query: query.to_string(),
            current: mine.into_iter().take(limit).collect(),
            other_projects: others,
        })
    }

    /// Add stored glossary terms that literally occur in the query.
    fn add_dictionary_terms(
        &self,
        normalized_query: &str,
        scope_ids: Option<&[String]>,
        exclude: &HashSet<String>,
        keywords: &mut Vec<String>,
    ) -> Result<()> {
        let terms = match scope_ids {
            Some(ids) => self.query_strings("SELECT DISTINCT term FROM glossary_terms", ids)?,
            None => self.query_strings("SELECT DISTINCT term FROM glossary_terms", &[])?,
        };
        for term in terms {
            let t = normalize_text(term.trim());
            if t.chars().count() >= 2 && !exclude.contains(&t) && contains_word(normalized_query, &t)
            {
                keywords.push(t);
            }
        }
        Ok(())
    }

    fn query_strings(&self, base: &str, scope_ids: &[String]) -> Result<Vec<String>> {
        let (sql, args) = scoped_sql(base, "WHERE", scope_ids);
        let mut stmt = self.conn().prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(args.iter()), |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    fn scored_hits(
        &self,
        keywords: &[String],
        scope_ids: Option<&[String]>,
        projects: &[Project],
        raw_query: &str,
    ) -> Result<Vec<SearchHit>> {
        let names: BTreeMap<&str, &str> = projects
            .iter()
            .map(|p| (p.id.as_str(), p.name.as_str()))
            .collect();
        let project_name = |id: &str| names.get(id).copied().unwrap_or("").to_string();
        let scorer = Scorer { keywords };
        let ids = scope_ids.unwrap_or(&[]);
        let mut hits = Vec::new();

        // Glossary terms.
        let terms = match scope_ids {
            Some(_) => self.terms_in(ids)?,
            None => self.list_all_terms()?,
        };
        for t in terms {
            let mut matched = Vec::new();
            let score = scorer.name(&t.term, &mut matched)
                + scorer.field(Some(&t.meaning), 15.0, &mut matched)
                + scorer.field(t.context.as_deref(), 10.0, &mut matched);
            if score >= MIN_SCORE {
                hits.push(SearchHit {
                    kind: HitKind::Term,
                    source_ref: t.source_ref.clone().unwrap_or_else(|| format!("glossary_terms:{}", t.id)),
                    project_name: project_name(&t.project_id),
                    id: t.id,
                    project_id: t.project_id,
                    session_id: t.session_id,
                    title: t.term,
                    body: t.meaning,
                    context: t.context,
                    tradeoffs: None,
                    score,
                    matched_keywords: matched,
                    recorded_at: t.updated_at,
                });
            }
        }

        // Design decisions.
        let decisions = match scope_ids {
            Some(_) => self.decisions_in(ids)?,
            None => self.list_all_decisions()?,
        };
        for d in decisions {
            let mut matched = Vec::new();
            let score = scorer.field(Some(&d.title), 40.0, &mut matched)
                + scorer.field(Some(&d.conclusion), 25.0, &mut matched)
                + scorer.field(d.rationale.as_deref(), 15.0, &mut matched)
                + scorer.field(d.tradeoffs.as_deref(), 10.0, &mut matched);
            if score >= MIN_SCORE {
                hits.push(SearchHit {
                    kind: HitKind::Decision,
                    source_ref: d.source_ref.clone().unwrap_or_else(|| format!("decisions:{}", d.id)),
                    project_name: project_name(&d.project_id),
                    id: d.id,
                    project_id: d.project_id,
                    session_id: d.session_id,
                    title: d.title,
                    body: d.conclusion,
                    context: d.rationale,
                    tradeoffs: d.tradeoffs,
                    score,
                    matched_keywords: matched,
                    recorded_at: d.created_at,
                });
            }
        }

        // Projects themselves (name / description).
        for p in projects {
            if scope_ids.is_some_and(|ids| !ids.contains(&p.id)) {
                continue;
            }
            let mut matched = Vec::new();
            let score = scorer.name(&p.name, &mut matched) * 0.8
                + scorer.field(p.description.as_deref(), 15.0, &mut matched);
            if score >= MIN_SCORE {
                let mut hit = project_hit_self(p);
                hit.score = score;
                hit.matched_keywords = matched;
                hits.push(hit);
            }
        }

        // Conversation messages: prefilter in SQL, rescore here.
        let raw_trimmed = raw_query.trim();
        for m in self.message_candidates(keywords, scope_ids)? {
            if m.content.trim() == raw_trimmed {
                continue; // the question itself, if it was already logged
            }
            let mut matched = Vec::new();
            let score = scorer.field(Some(&m.content), 10.0, &mut matched);
            if score >= MIN_SCORE {
                hits.push(SearchHit {
                    kind: HitKind::Message,
                    source_ref: format!("message:{}", m.id),
                    project_name: project_name(&m.project_id),
                    id: m.id,
                    project_id: m.project_id,
                    session_id: Some(m.session_id),
                    title: m.role,
                    body: m.content,
                    context: None,
                    tradeoffs: None,
                    score,
                    matched_keywords: matched,
                    recorded_at: m.created_at,
                });
            }
        }
        Ok(hits)
    }

    fn terms_in(&self, ids: &[String]) -> Result<Vec<super::GlossaryTerm>> {
        let (sql, args) = scoped_sql(
            &format!("SELECT {} FROM glossary_terms", super::TERM_COLS),
            "WHERE",
            ids,
        );
        let mut stmt = self.conn().prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(args.iter()), super::term_from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    fn decisions_in(&self, ids: &[String]) -> Result<Vec<super::Decision>> {
        let (sql, args) = scoped_sql(
            &format!("SELECT {} FROM decisions", super::DECISION_COLS),
            "WHERE",
            ids,
        );
        let mut stmt = self.conn().prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(args.iter()), super::decision_from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    fn message_candidates(
        &self,
        keywords: &[String],
        scope_ids: Option<&[String]>,
    ) -> Result<Vec<super::Message>> {
        let like_clause = vec!["content LIKE ? ESCAPE '\\'"; keywords.len()].join(" OR ");
        let mut args: Vec<String> = keywords
            .iter()
            .map(|k| format!("%{}%", escape_like(k)))
            .collect();
        let mut sql = format!(
            // Q&A exchanges and progress notices are not memories themselves
            // (they only restate records), so they are never search hits.
            "SELECT id, project_id, session_id, role, kind, content, created_at FROM messages
             WHERE kind IN ('chat', 'plan', 'report') AND ({like_clause})"
        );
        if let Some(ids) = scope_ids {
            sql.push_str(&format!(" AND project_id IN ({})", placeholders(ids.len())));
            args.extend(ids.iter().cloned());
        }
        sql.push_str(&format!(" ORDER BY seq DESC LIMIT {MESSAGE_CANDIDATES}"));
        let mut stmt = self.conn().prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(args.iter()), super::message_from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }
}

fn project_hit_self(p: &Project) -> SearchHit {
    SearchHit {
        kind: HitKind::Project,
        id: p.id.clone(),
        project_id: p.id.clone(),
        project_name: p.name.clone(),
        session_id: None,
        title: p.name.clone(),
        body: p.description.clone().unwrap_or_default(),
        context: p.root_path.clone(),
        tradeoffs: None,
        source_ref: p
            .root_path
            .clone()
            .unwrap_or_else(|| format!("projects:{}", p.id)),
        score: 100.0,
        matched_keywords: Vec::new(),
        recorded_at: p.updated_at.clone(),
    }
}

fn placeholders(n: usize) -> String {
    vec!["?"; n].join(", ")
}

/// Append `project_id IN (...)` when scoped. With an empty id list the query
/// is left unscoped (callers pass `&[]` for "all projects").
fn scoped_sql(base: &str, keyword: &str, ids: &[String]) -> (String, Vec<String>) {
    if ids.is_empty() {
        (base.to_string(), Vec::new())
    } else {
        (
            format!("{base} {keyword} project_id IN ({})", placeholders(ids.len())),
            ids.to_vec(),
        )
    }
}

fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

fn dedupe(v: &mut Vec<String>) {
    let mut seen = HashSet::new();
    v.retain(|k| seen.insert(k.clone()));
}

fn sort_hits(hits: &mut [SearchHit]) {
    hits.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then(a.kind.cmp(&b.kind))
            .then_with(|| a.project_name.cmp(&b.project_name))
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.id.cmp(&b.id))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_fullwidth_and_case() {
        assert_eq!(normalize_text("ＳＥＧＵＩＴＯ　プロジェクト"), "seguito プロジェクト");
    }

    #[test]
    fn parses_backticked_project_and_term() {
        let q = parse_query("`seguito` プロジェクトの `ト書き` ってどういう意味だっけ？");
        assert_eq!(q.project_hint.as_deref(), Some("seguito"));
        assert_eq!(q.keywords, vec!["ト書き"]);
    }

    #[test]
    fn parses_unspaced_japanese_question() {
        let q = parse_query("seguitoプロジェクトのト書きって何？");
        assert_eq!(q.project_hint.as_deref(), Some("seguito"));
        assert_eq!(q.keywords, vec!["ト書き"]);
    }

    #[test]
    fn parses_english_word_order() {
        let q = parse_query("what is togaki in project seguito?");
        assert_eq!(q.project_hint.as_deref(), Some("seguito"));
        assert!(q.keywords.contains(&"togaki".to_string()));
    }

    #[test]
    fn question_without_project_has_no_hint() {
        let q = parse_query("ト書きと台本の違いは？");
        assert_eq!(q.project_hint, None);
        assert_eq!(q.keywords, vec!["ト書き", "台本"]);
    }

    #[test]
    fn pure_question_words_yield_no_keywords() {
        let q = parse_query("って何だっけ？");
        assert!(q.keywords.is_empty());
    }

    #[test]
    fn ascii_word_boundaries() {
        assert!(contains_word("use sqlite here", "sqlite"));
        assert!(!contains_word("dbeaver", "db"));
        assert!(contains_word("ト書きの話", "ト書き"));
    }

    #[test]
    fn resolve_projects_exact_suffix_prefix() {
        let mk = |name: &str| Project {
            id: name.into(),
            name: name.into(),
            root_path: None,
            description: None,
            created_at: String::new(),
            updated_at: String::new(),
        };
        let ps = vec![mk("seguito"), mk("kantoku-app")];
        assert_eq!(resolve_projects(&ps, "Seguito")[0].name, "seguito");
        assert_eq!(resolve_projects(&ps, "あのseguito")[0].name, "seguito");
        assert_eq!(resolve_projects(&ps, "kantoku")[0].name, "kantoku-app");
        assert!(resolve_projects(&ps, "nope").is_empty());
    }
}
