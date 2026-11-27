//! Parsers for Daihon's on-disk formats: scenario markdown with YAML-ish
//! frontmatter and the generated `.daihon/NEXT_TASK.md`.

use std::collections::BTreeMap;

use super::{CheckItem, CheckMode, CheckState, NextTask, ScenarioKind, ScenarioState, ScenarioStep};

/// Frontmatter value: Daihon only writes scalars, `null` and string lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FmValue {
    Null,
    Scalar(String),
    List(Vec<String>),
}

impl FmValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            FmValue::Scalar(s) => Some(s.as_str()),
            _ => None,
        }
    }
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        // YAML double-quoted scalar: undo `\"` / `\\` style escapes.
        let inner = &s[1..s.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c != '\\' {
                out.push(c);
                continue;
            }
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            }
        }
        return out;
    }
    if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        return s[1..s.len() - 1].replace("''", "'");
    }
    s.to_string()
}

fn scalar(raw: &str) -> FmValue {
    let v = raw.trim();
    if v.is_empty() || v == "null" || v == "~" {
        FmValue::Null
    } else if v == "[]" {
        FmValue::List(Vec::new())
    } else {
        FmValue::Scalar(unquote(v))
    }
}

/// Split `---\n<frontmatter>\n---\n<body>`; returns (frontmatter map, body).
pub fn split_frontmatter(text: &str) -> (BTreeMap<String, FmValue>, &str) {
    let mut map = BTreeMap::new();
    let trimmed = text.trim_start_matches('\u{feff}');
    let Some(after_open) = trimmed
        .strip_prefix("---\n")
        .or_else(|| trimmed.strip_prefix("---\r\n"))
    else {
        return (map, trimmed);
    };
    let (fm, body) = match after_open.find("\n---") {
        Some(i) => {
            let rest = &after_open[i + 4..];
            let body = rest
                .strip_prefix("\r\n")
                .or_else(|| rest.strip_prefix('\n'))
                .unwrap_or(rest);
            (&after_open[..i], body)
        }
        None => (after_open, ""),
    };

    let mut current_list: Option<String> = None;
    for line in fm.lines() {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let indented = line.starts_with(' ') || line.starts_with('\t');
        if indented {
            if let (Some(key), Some(item)) = (&current_list, line.trim().strip_prefix("- ")) {
                if let Some(FmValue::List(items)) = map.get_mut(key) {
                    items.push(unquote(item));
                }
            }
            continue;
        }
        current_list = None;
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_string();
            if v.trim().is_empty() {
                map.insert(key.clone(), FmValue::List(Vec::new()));
                current_list = Some(key);
            } else {
                map.insert(key, scalar(v));
            }
        }
    }
    // `key:` with no list items following is a null, not an empty list.
    for v in map.values_mut() {
        if matches!(v, FmValue::List(items) if items.is_empty()) {
            *v = FmValue::Null;
        }
    }
    (map, body)
}

fn fm_str(map: &BTreeMap<String, FmValue>, key: &str) -> Option<String> {
    map.get(key).and_then(FmValue::as_str).map(str::to_string)
}

fn check_state(marker: &str) -> CheckState {
    match marker.trim() {
        "" => CheckState::Pending,
        "x" | "X" => CheckState::Passed,
        "!" => CheckState::Failed,
        "-" | "~" => CheckState::Skipped,
        _ => CheckState::Pending,
    }
}

/// `- [!] [auto] s1-c1: description`
fn parse_check_line(line: &str) -> Option<CheckItem> {
    let rest = line.trim_start().strip_prefix("- [")?;
    let close = rest.find(']')?;
    let state = check_state(&rest[..close]);
    let rest = rest[close + 1..].trim_start();
    let (mode, rest) = match rest.strip_prefix('[') {
        Some(r) => {
            let close = r.find(']')?;
            let mode = match r[..close].trim() {
                "auto" => CheckMode::Auto,
                "manual" => CheckMode::Manual,
                _ => CheckMode::Other,
            };
            (mode, r[close + 1..].trim_start())
        }
        None => (CheckMode::Other, rest),
    };
    let (id, description) = rest.split_once(':')?;
    let id = id.trim();
    if id.is_empty() || id.contains(' ') {
        return None;
    }
    Some(CheckItem {
        id: id.to_string(),
        mode,
        state,
        description: description.trim().to_string(),
        reason: None,
    })
}

/// `### Step 2: title` (also accepts a full-width colon).
fn parse_step_heading(line: &str) -> Option<(u32, String)> {
    let rest = line.strip_prefix("### Step ")?;
    let (num, title) = rest.split_once(':').or_else(|| rest.split_once('：'))?;
    Some((num.trim().parse().ok()?, title.trim().to_string()))
}

/// Parse one scenario file. Fields derived from step states (passed/total,
/// stopped step) are computed here; drift and blocked-by-parent are filled
/// in later from runs and sibling scenarios.
pub fn parse_scenario(text: &str, path: Option<&str>) -> Option<ScenarioState> {
    let (fm, body) = split_frontmatter(text);
    let id = fm_str(&fm, "id")?;
    let kind = match fm_str(&fm, "kind").as_deref() {
        Some("togaki") => ScenarioKind::Togaki,
        _ => ScenarioKind::Scenario,
    };
    let tags = match fm.get("tags") {
        Some(FmValue::List(items)) => items.clone(),
        _ => Vec::new(),
    };

    let mut summary_lines: Vec<&str> = Vec::new();
    let mut in_summary = false;
    let mut steps: Vec<ScenarioStep> = Vec::new();
    for line in body.lines() {
        if line.starts_with("## ") {
            in_summary = line.trim() == "## 概要" || line.trim().eq_ignore_ascii_case("## summary");
            continue;
        }
        if let Some((number, title)) = parse_step_heading(line) {
            in_summary = false;
            steps.push(ScenarioStep {
                number,
                title,
                status: "pending".into(),
                failed_check: None,
                checks: Vec::new(),
            });
            continue;
        }
        if in_summary {
            summary_lines.push(line);
            continue;
        }
        let Some(step) = steps.last_mut() else { continue };
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if let Some(check) = parse_check_line(line).filter(|_| indent == 0) {
            step.checks.push(check);
        } else if let Some(v) = trimmed.strip_prefix("- status:") {
            if indent == 0 {
                step.status = v.trim().to_string();
            }
        } else if let Some(v) = trimmed.strip_prefix("- failed_check:") {
            if indent == 0 {
                let v = v.trim();
                step.failed_check = (!v.is_empty() && v != "null").then(|| v.to_string());
            }
        } else if let Some(v) = trimmed.strip_prefix("- reason:") {
            if let Some(check) = step.checks.last_mut() {
                let v = v.trim();
                check.reason = (!v.is_empty()).then(|| v.to_string());
            }
        }
    }

    let passed_steps = steps.iter().filter(|s| s.status == "passed").count() as u32;
    let stopped = steps.iter().find(|s| s.status == "failed");
    let summary = summary_lines.join("\n").trim().to_string();
    Some(ScenarioState {
        title: fm_str(&fm, "title").unwrap_or_else(|| id.clone()),
        kind,
        parent: fm_str(&fm, "parent"),
        blocked_by_parent: None,
        priority: fm_str(&fm, "priority").unwrap_or_else(|| "P9".into()),
        status: fm_str(&fm, "status").unwrap_or_else(|| "pending".into()),
        summary: (!summary.is_empty()).then_some(summary),
        tags,
        path: path.map(str::to_string),
        passed_steps,
        total_steps: steps.len() as u32,
        stopped_step: stopped.map(|s| s.number),
        failed_check: stopped.and_then(|s| {
            s.failed_check.clone().or_else(|| {
                s.checks
                    .iter()
                    .find(|c| c.state == CheckState::Failed)
                    .map(|c| c.id.clone())
            })
        }),
        drift: None,
        last_checked_at: fm_str(&fm, "last_checked_at"),
        last_checked_by: fm_str(&fm, "last_checked_by"),
        steps,
        id,
    })
}

/// Text after the first `: ` / `：` of a `- label: value` bullet.
fn bullet_value<'a>(line: &'a str, label: &str) -> Option<&'a str> {
    let rest = line.trim().strip_prefix("- ")?.strip_prefix(label)?;
    rest.strip_prefix(':')
        .or_else(|| rest.strip_prefix('：'))
        .map(str::trim)
}

fn between<'a>(s: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = s.find(open)? + open.len();
    let end = s[start..].find(close)? + start;
    Some(&s[start..end])
}

pub fn parse_next_task(text: &str) -> NextTask {
    let mut task = NextTask {
        drift_detected: text.contains("[DRIFT]"),
        raw: text.to_string(),
        ..Default::default()
    };
    for line in text.lines() {
        if let Some(v) = bullet_value(line, "更新日時") {
            task.updated_at = Some(v.to_string());
        } else if let Some(v) = bullet_value(line, "最優先停止シナリオ") {
            // **[P0] title** (`scenario-id`)
            task.scenario_id = between(v, "(`", "`)").map(str::to_string);
            if let Some(bold) = between(v, "**", "**") {
                match bold.strip_prefix('[').and_then(|b| b.split_once(']')) {
                    Some((prio, title)) => {
                        task.priority = Some(prio.to_string());
                        task.scenario_title = Some(title.trim().to_string());
                    }
                    None => task.scenario_title = Some(bold.to_string()),
                }
            }
        } else if let Some(v) = bullet_value(line, "止まったステップ") {
            task.stopped_step = v
                .strip_prefix("Step ")
                .and_then(|r| r.split(':').next())
                .and_then(|n| n.trim().parse().ok());
            task.stopped_step_title = Some(v.to_string());
        } else if let Some(v) = bullet_value(line, "失敗したチェック項目") {
            task.failed_check_id = between(v, "`", "`").map(str::to_string);
            task.failed_check_text = v
                .split_once('—')
                .map(|(_, t)| t.trim().to_string())
                .filter(|t| !t.is_empty());
        } else if let Some(v) = bullet_value(line, "失敗理由") {
            task.failed_reason = Some(v.to_string());
        } else if let Some(v) = bullet_value(line, "停滞状況") {
            task.stagnation = Some(v.to_string());
        }
    }
    task
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCENARIO: &str = r#"---
id: demo
title: デモ
kind: togaki
parent: root-scenario
priority: P1
status: failed
last_checked_at: null
tags:
  - a
  - b
---

## 概要
概要の本文。

## ステップ

### Step 1: 最初
- status: passed

- [x] [auto] s1-c1: 一つ目
- [ ] [manual] s1-c2: 手動

### Step 2: 二つ目
- status: failed
- failed_check: s2-c1

- [!] [auto] s2-c1: 失敗する
  - reason: 動かなかった
"#;

    #[test]
    fn parses_frontmatter_steps_checks_and_reasons() {
        let s = parse_scenario(SCENARIO, Some("x.md")).unwrap();
        assert_eq!(s.id, "demo");
        assert_eq!(s.kind, ScenarioKind::Togaki);
        assert_eq!(s.parent.as_deref(), Some("root-scenario"));
        assert_eq!(s.tags, vec!["a", "b"]);
        assert_eq!(s.last_checked_at, None);
        assert_eq!(s.summary.as_deref(), Some("概要の本文。"));
        assert_eq!(s.total_steps, 2);
        assert_eq!(s.passed_steps, 1);
        assert_eq!(s.stopped_step, Some(2));
        assert_eq!(s.failed_check.as_deref(), Some("s2-c1"));
        let c = &s.steps[1].checks[0];
        assert_eq!(c.state, CheckState::Failed);
        assert_eq!(c.mode, CheckMode::Auto);
        assert_eq!(c.reason.as_deref(), Some("動かなかった"));
        assert_eq!(s.steps[0].checks[1].mode, CheckMode::Manual);
    }

    #[test]
    fn file_without_id_is_rejected() {
        assert!(parse_scenario("---\ntitle: x\n---\n", None).is_none());
        assert!(parse_scenario("no frontmatter", None).is_none());
    }

    #[test]
    fn parses_next_task() {
        let t = parse_next_task(
            "# x\n- 更新日時: 2026-11-26T00:57:36+09:00\n- 最優先停止シナリオ: **[P0] タイトル** (`demo`)\n- 止まったステップ: Step 1: 起動\n- 失敗したチェック項目: `s1-c1` — 起動できる\n- 失敗理由: だめ\n- 停滞状況: 3 回連続で Step 1 (s1-c1) に停止しています [DRIFT]\n",
        );
        assert_eq!(t.scenario_id.as_deref(), Some("demo"));
        assert_eq!(t.priority.as_deref(), Some("P0"));
        assert_eq!(t.scenario_title.as_deref(), Some("タイトル"));
        assert_eq!(t.stopped_step, Some(1));
        assert_eq!(t.failed_check_id.as_deref(), Some("s1-c1"));
        assert_eq!(t.failed_check_text.as_deref(), Some("起動できる"));
        assert_eq!(t.failed_reason.as_deref(), Some("だめ"));
        assert!(t.drift_detected);
    }
}
