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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCatalog {
    pub claude: Vec<ModelOption>,
    pub codex: Vec<ModelOption>,
    pub agy: Vec<ModelOption>,
}

fn opt(id: &str, label: &str, source: &str) -> ModelOption {
    ModelOption {
        id: id.into(),
        label: label.into(),
        source: source.into(),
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
        opt("gemini-4-neon-high", "Gemini 4 Neon (High)（gemini-4-neon-high）", "builtin"),
        opt("gemini-4-neon-xhigh", "Gemini 4 Neon (XHigh)（gemini-4-neon-xhigh）", "builtin"),
        opt("gemini-4-neon-medium", "Gemini 4 Neon (Medium)（gemini-4-neon-medium）", "builtin"),
        opt("gemini-4-carbon-high", "Gemini 4 Carbon (High)（gemini-4-carbon-high）", "builtin"),
        opt("gemini-4-argon-high", "Gemini 4 Argon (High)（gemini-4-argon-high）", "builtin"),
        opt("gemini-4-hydrogen-high", "Gemini 4 Hydrogen (High)（gemini-4-hydrogen-high）", "builtin"),
        opt("gemini-3.8-flash-high", "Gemini 3.8 Flash (High)（gemini-3.8-flash-high）", "builtin"),
        opt("claude-opus-5-5-high", "Claude Opus 5.5 (High)（claude-opus-5-5-high）", "builtin"),
        opt("claude-sonnet-5-5-high", "Claude Sonnet 5.5 (High)（claude-sonnet-5-5-high）", "builtin"),
        opt("gpt-oss-120b-medium", "GPT-OSS 120B (Medium)（gpt-oss-120b-medium）", "builtin"),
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

/// Parse `<agy> models` output. Handles `\r` spinner overwrites on the first
/// model line (e.g. `\r⠋ Fetching...\rgemini-4-neon-high  Gemini 4 Neon (High)`).
pub fn parse_agy_models_output(stdout: &str) -> Vec<ModelOption> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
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
        if !valid_id || display.is_none() {
            continue;
        }
        if seen.insert(id.to_string()) {
            out.push(opt(id, &format_label(display, id), "cli"));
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
        let raw = "\r⠋ Fetching available models...\r⠙ Fetching available models...\rgemini-4-neon-high             Gemini 4 Neon (High)\nclaude-opus-5-5-high           Claude Opus 5.5 (High)\n\x1b[32mgpt-oss-120b-medium\x1b[0m            GPT-OSS 120B (Medium)\n";
        let list = parse_agy_models_output(raw);
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].id, "gemini-4-neon-high");
        assert_eq!(list[0].label, "Gemini 4 Neon (High)（gemini-4-neon-high）");
        assert_eq!(list[0].source, "cli");
        assert_eq!(list[1].id, "claude-opus-5-5-high");
        assert_eq!(list[2].id, "gpt-oss-120b-medium");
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
        assert!(c.agy.iter().any(|m| m.id == "gemini-4-neon-high"));
    }
}
