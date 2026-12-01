//! Reader of `.daihon/NEXT_TASK.md`, the hand-off note written by the v1
//! `daihon watch` CLI (older Daihon versions; still shown when present).
//!
//! This is *not* the Daihon script format (scenarios, state): that is read
//! only through Daihon's shared crate `daihon-core` (see [`super::script`]).
//! NEXT_TASK.md is an output of the old watcher, which daihon-core does not
//! model, so the small reader stays here until the v1 watcher is retired.

use super::NextTask;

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
