//! Model catalogs for the overseer brain and worker CLIs (`claude`, `codex`,
//! `agy`).
//!
//! * Built-in curated lists always provide explicit version numbers (e.g.
//!   `claude-opus-5-5`, `gpt-6.1-sol`, `gemini-4-neon-high`) so the Settings UI
//!   never falls back to an ambiguous bare alias or an empty dropdown.
//! * On the desktop, [`discover_catalog`] augments those lists with live local
//!   sources when available: `$CODEX_HOME/models_cache.json` (or
//!   `~/.codex/models_cache.json`) for Codex and `<agy> models` for `agy`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::process::{self, CommandSpec};
use crate::settings::KantokuSettings;

const AGY_MODELS_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelOption {
    pub id: String,
    pub label: String,
    /// `"cli"`, `"cache"` or `"builtin"`.
    pub source: String,
    /// Supported `--effort` levels when known. `None` = use the CLI's general
    /// effort list; `Some([])` = effort is fixed by the model itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub efforts: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCatalog {
    pub claude: Vec<ModelOption>,
    pub codex: Vec<ModelOption>,
    pub agy: Vec<ModelOption>,
}

const EFFORT_ORDER: &[&str] = &["low", "medium", "high", "xhigh", "max"];

fn opt(id: &str, label: &str, source: &str) -> ModelOption {
    ModelOption {
        id: id.into(),
        label: label.into(),
        source: source.into(),
        efforts: None,
    }
}

fn opt_with_efforts(id: &str, label: &str, source: &str, efforts: &[&str]) -> ModelOption {
    ModelOption {
        id: id.into(),
        label: label.into(),
        source: source.into(),
        efforts: Some(efforts.iter().map(|e| (*e).to_string()).collect()),
    }
}

pub fn builtin_claude_models() -> Vec<ModelOption> {
    vec![
        opt("claude-opus-5-5", "Claude Opus 5.5（claude-opus-5-5）", "builtin"),
        opt("claude-sonnet-5-5", "Claude Sonnet 5.5（claude-sonnet-5-5）", "builtin"),
        opt("claude-haiku-5-5", "Claude Haiku 5.5（claude-haiku-5-5）", "builtin"),
        opt("claude-fable-5-2", "Claude Fable 5.2（claude-fable-5-2）", "builtin"),
        opt("claude-opus-4-6", "Claude Opus 4.6（claude-opus-4-6・旧世代）", "builtin"),
        opt("claude-sonnet-4-6", "Claude Sonnet 4.6（claude-sonnet-4-6・旧世代）", "builtin"),
        opt("opus", "Claude Opus 5.5（最新エイリアス: opus）", "builtin"),
        opt("sonnet", "Claude Sonnet 5.5（最新エイリアス: sonnet）", "builtin"),
        opt("fable", "Claude Fable 5.2（最新エイリアス: fable）", "builtin"),
        opt("haiku", "Claude Haiku 5.5（最新エイリアス: haiku）", "builtin"),
    ]
}

pub fn builtin_codex_models() -> Vec<ModelOption> {
    vec![
        opt("gpt-6.1-sol", "GPT-6.1 Sol（gpt-6.1-sol）", "builtin"),
        opt("gpt-6.1-terra", "GPT-6.1 Terra（gpt-6.1-terra）", "builtin"),
        opt("gpt-6-astra", "GPT-6 Astra（gpt-6-astra）", "builtin"),
        opt("gpt-6-luna", "GPT-6 Luna（gpt-6-luna）", "builtin"),
        opt("gpt-5.6-sol", "GPT-5.6 Sol（gpt-5.6-sol）", "builtin"),
        opt("gpt-5.6-terra", "GPT-5.6 Terra（gpt-5.6-terra）", "builtin"),
        opt("gpt-5.4", "GPT-5.4（gpt-5.4）", "builtin"),
        opt("gpt-5.3-codex", "GPT-5.3 Codex（gpt-5.3-codex）", "builtin"),
    ]
}

pub fn builtin_agy_models() -> Vec<ModelOption> {
    vec![
        opt_with_efforts(
            "gemini-4-neon",
            "Gemini 4 Neon（gemini-4-neon）",
            "builtin",
            &["low", "medium", "high", "xhigh"],
        ),
        opt_with_efforts(
            "gemini-4-carbon",
            "Gemini 4 Carbon（gemini-4-carbon）",
            "builtin",
            &["low", "medium", "high"],
        ),
        opt_with_efforts(
            "gemini-4-argon",
            "Gemini 4 Argon（gemini-4-argon）",
            "builtin",
            &["low", "medium", "high"],
        ),
        opt_with_efforts(
            "gemini-4-hydrogen",
            "Gemini 4 Hydrogen（gemini-4-hydrogen）",
            "builtin",
            &["low", "medium", "high", "xhigh"],
        ),
        opt_with_efforts(
            "gemini-3.8-flash",
            "Gemini 3.8 Flash（gemini-3.8-flash）",
            "builtin",
            &["low", "medium", "high"],
        ),
        opt_with_efforts(
            "claude-opus-5-5",
            "Claude Opus 5.5（claude-opus-5-5）",
            "builtin",
            &["low", "medium", "high"],
        ),
        opt_with_efforts(
            "claude-sonnet-5-5",
            "Claude Sonnet 5.5（claude-sonnet-5-5）",
            "builtin",
            &["low", "medium", "high"],
        ),
        opt_with_efforts(
            "gemini-pro-orchestrator-neon",
            "Orchestrator (Neon)（gemini-pro-orchestrator-neon）",
            "builtin",
            &[],
        ),
        opt_with_efforts(
            "gpt-oss-120b-medium",
            "GPT-OSS 120B (Medium)（gpt-oss-120b-medium）",
            "builtin",
            &[],
        ),
    ]
}

pub fn builtin_catalog() -> ModelCatalog {
    ModelCatalog {
        claude: builtin_claude_models(),
        codex: builtin_codex_models(),
        agy: builtin_agy_models(),
    }
}

fn format_label(display: Option<&str>, id: &str) -> String {
    match display.map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) if name.eq_ignore_ascii_case(id) => id.to_string(),
        Some(name) if name.contains(id) => name.to_string(),
        Some(name) => format!("{name}（{id}）"),
        None => id.to_string(),
    }
}

fn merge_unique(primary: Vec<ModelOption>, fallback: Vec<ModelOption>) -> Vec<ModelOption> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in primary.into_iter().chain(fallback) {
        if seen.insert(item.id.clone()) {
            out.push(item);
        }
    }
    out
}

/// Strip basic ANSI CSI escape sequences (e.g. color/cursor codes from CLIs).
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

fn split_effort_suffix(id: &str, display: &str) -> Option<(String, String, &'static str)> {
    for &effort in EFFORT_ORDER {
        let suffix = format!("-{effort}");
        let Some(base_id) = id.strip_suffix(&suffix).filter(|s| !s.is_empty()) else {
            continue;
        };
        let paren = format!("({effort})");
        let trimmed = display.trim();
        let base_display = if trimmed.len() > paren.len()
            && trimmed[trimmed.len() - paren.len()..].eq_ignore_ascii_case(&paren)
        {
            trimmed[..trimmed.len() - paren.len()].trim()
        } else {
            continue;
        };
        if !base_display.is_empty() {
            return Some((base_id.to_string(), base_display.to_string(), effort));
        }
    }
    None
}

/// Parse `<agy> models` output.
///
/// * Handles `\r` spinner overwrites on the first model line.
/// * Collapses expanded `(model × effort)` variants (e.g. `gemini-4-neon-low` /
///   `-medium` / `-high` / `-xhigh`) into a single base model (`gemini-4-neon`)
///   with `efforts` populated, since `agy --model <base> --effort <level>`
///   accepts model and effort separately.
/// * Single-variant / fixed models (e.g. `gemini-pro-orchestrator-neon`,
///   `gpt-oss-120b-medium`) stay as-is with `efforts: Some([])`.
pub fn parse_agy_models_output(stdout: &str) -> Vec<ModelOption> {
    struct RawEntry {
        id: String,
        display: String,
    }
    let mut raw_entries = Vec::new();
    let mut seen_raw = HashSet::new();
    for raw_line in stdout.lines() {
        let segment = raw_line
            .split('\r')
            .rev()
            .find(|s| !s.trim().is_empty())
            .unwrap_or("");
        let clean = strip_ansi(segment);
        let line = clean.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(2, char::is_whitespace);
        let id = parts.next().unwrap_or("").trim();
        let display = parts.next().map(str::trim).filter(|s| !s.is_empty());
        let valid_id = !id.is_empty()
            && id.len() <= 80
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':' | b'/'))
            && id.bytes().any(|b| b.is_ascii_alphanumeric())
            && !matches!(id.to_ascii_lowercase().as_str(), "usage" | "error" | "available" | "fetching");
        let Some(display) = display else {
            continue;
        };
        if !valid_id {
            continue;
        }
        if seen_raw.insert(id.to_string()) {
            raw_entries.push(RawEntry {
                id: id.to_string(),
                display: display.to_string(),
            });
        }
    }

    // Group entries that share a base model ID across multiple effort suffixes.
    let mut group_efforts: std::collections::HashMap<String, Vec<&'static str>> = std::collections::HashMap::new();
    for e in &raw_entries {
        if let Some((base_id, _, effort)) = split_effort_suffix(&e.id, &e.display) {
            let list = group_efforts.entry(base_id).or_default();
            if !list.contains(&effort) {
                list.push(effort);
            }
        }
    }

    let mut out = Vec::new();
    let mut emitted = HashSet::new();
    for e in raw_entries {
        if let Some((base_id, base_display, _)) = split_effort_suffix(&e.id, &e.display) {
            if let Some(efforts) = group_efforts.get(&base_id).filter(|v| v.len() >= 2) {
                if emitted.insert(base_id.clone()) {
                    let ordered: Vec<String> = EFFORT_ORDER
                        .iter()
                        .filter(|lvl| efforts.contains(lvl))
                        .map(|lvl| (*lvl).to_string())
                        .collect();
                    out.push(ModelOption {
                        label: format_label(Some(&base_display), &base_id),
                        id: base_id,
                        source: "cli".into(),
                        efforts: Some(ordered),
                    });
                }
                continue;
            }
        }
        if emitted.insert(e.id.clone()) {
            out.push(ModelOption {
                label: format_label(Some(&e.display), &e.id),
                id: e.id,
                source: "cli".into(),
                efforts: Some(Vec::new()),
            });
        }
    }
    out
}

/// Parse Codex's local `models_cache.json` (`{"models": [{"slug", "display_name", "visibility"}]}`).
pub fn parse_codex_models_cache(json: &str) -> Vec<ModelOption> {
    let Ok(root) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    let Some(models) = root.get("models").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for entry in models {
        if entry.get("visibility").and_then(Value::as_str) == Some("hide") {
            continue;
        }
        let Some(slug) = entry
            .get("slug")
            .or_else(|| entry.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let display = entry
            .get("display_name")
            .or_else(|| entry.get("name"))
            .and_then(Value::as_str);
        if seen.insert(slug.to_string()) {
            out.push(opt(slug, &format_label(display, slug), "cache"));
        }
    }
    out
}

fn codex_cache_path() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("CODEX_HOME") {
        let p = PathBuf::from(home).join("models_cache.json");
        if p.is_file() {
            return Some(p);
        }
    }
    std::env::var_os("HOME")
        .map(|h| PathBuf::from(h).join(".codex").join("models_cache.json"))
        .filter(|p| p.is_file())
}

fn load_codex_models_from_file(path: &Path) -> Vec<ModelOption> {
    std::fs::read_to_string(path)
        .map(|s| parse_codex_models_cache(&s))
        .unwrap_or_default()
}

fn load_agy_models_from_cli(binary: &str) -> Vec<ModelOption> {
    let bin = binary.trim();
    if bin.is_empty() {
        return Vec::new();
    }
    let spec = CommandSpec::new(bin).arg("models");
    match process::run(&spec, AGY_MODELS_TIMEOUT) {
        Ok(out) if !out.timed_out && out.exit_code == Some(0) => parse_agy_models_output(&out.stdout),
        _ => Vec::new(),
    }
}

/// Build the full model catalog, preferring live local CLI / cache entries and
/// falling back to the built-in curated versioned lists.
pub fn discover_catalog(settings: &KantokuSettings) -> ModelCatalog {
    let codex_live = codex_cache_path()
        .map(|p| load_codex_models_from_file(&p))
        .unwrap_or_default();
    let agy_live = load_agy_models_from_cli(&settings.workers.agy_binary);

    let codex = if codex_live.is_empty() {
        builtin_codex_models()
    } else {
        merge_unique(codex_live, builtin_codex_models())
    };
    let agy = if agy_live.is_empty() {
        builtin_agy_models()
    } else {
        agy_live
    };

    ModelCatalog {
        claude: builtin_claude_models(),
        codex,
        agy,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_agy_models_output_with_spinner_frames() {
        let raw = "\r⠋ Fetching available models...\r⠙ Fetching available models...\rgemini-4-neon-high             Gemini 4 Neon (High)\ngemini-4-neon-xhigh            Gemini 4 Neon (XHigh)\ngemini-4-neon-low              Gemini 4 Neon (Low)\nclaude-opus-5-5-high           Claude Opus 5.5 (High)\nclaude-opus-5-5-medium         Claude Opus 5.5 (Medium)\ngemini-pro-orchestrator-neon   Orchestrator (Neon)\n\x1b[32mgpt-oss-120b-medium\x1b[0m            GPT-OSS 120B (Medium)\n";
        let list = parse_agy_models_output(raw);
        assert_eq!(list.len(), 4);
        assert_eq!(list[0].id, "gemini-4-neon");
        assert_eq!(list[0].label, "Gemini 4 Neon（gemini-4-neon）");
        assert_eq!(list[0].source, "cli");
        assert_eq!(
            list[0].efforts.as_deref(),
            Some(&["low".to_string(), "high".to_string(), "xhigh".to_string()][..])
        );
        assert_eq!(list[1].id, "claude-opus-5-5");
        assert_eq!(
            list[1].efforts.as_deref(),
            Some(&["medium".to_string(), "high".to_string()][..])
        );
        assert_eq!(list[2].id, "gemini-pro-orchestrator-neon");
        assert_eq!(list[2].efforts.as_deref(), Some(&[][..]));
        assert_eq!(list[3].id, "gpt-oss-120b-medium");
        assert_eq!(list[3].efforts.as_deref(), Some(&[][..]));
    }

    #[test]
    fn parses_codex_models_cache_json_and_skips_hidden() {
        let json = r#"{
            "models": [
                {"slug": "gpt-6.1-sol", "display_name": "GPT-6.1 Sol", "visibility": "list"},
                {"slug": "internal-hidden", "display_name": "Hidden", "visibility": "hide"},
                {"slug": "gpt-5.4", "display_name": "gpt-5.4"}
            ]
        }"#;
        let list = parse_codex_models_cache(json);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "gpt-6.1-sol");
        assert_eq!(list[0].label, "GPT-6.1 Sol（gpt-6.1-sol）");
        assert_eq!(list[0].source, "cache");
        assert_eq!(list[1].id, "gpt-5.4");
        assert_eq!(list[1].label, "gpt-5.4");
    }

    #[test]
    fn builtin_catalog_has_explicit_version_numbers() {
        let c = builtin_catalog();
        assert!(c.claude.iter().any(|m| m.id == "claude-opus-5-5" && m.label.contains("5.5")));
        assert!(c.claude.iter().any(|m| m.id == "opus" && m.label.contains("5.5")));
        assert!(c.codex.iter().any(|m| m.id == "gpt-6.1-sol"));
        assert!(c.agy.iter().any(|m| m.id == "gemini-4-neon" && m.efforts.is_some()));
    }
}
