//! What hooks cost and catch, from the usage log: the evidence for keeping, tuning or
//! dropping each hook (e.g. whether `Bash` on PostToolUse earns its latency). Per repo,
//! what was captured against how often it was read back: whether driftr earns its keep there.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Serialize)]
pub struct Row {
    pub event: String,
    pub tool: String,
    pub runs: usize,
    /// Runs that took at least one snapshot: changes the hook actually caught.
    pub caught: usize,
    /// Runs where the end-of-turn sweep caught a change the targeted hooks hadn't.
    pub swept: usize,
    /// Runs settled by the fingerprint alone (no git).
    pub fast: usize,
    pub busy: usize,
    pub errors: usize,
    pub p50_ms: f64,
    pub p95_ms: f64,
}

/// One row per (event, tool), busiest first. `since` is a unix time lower bound.
pub fn summarize(records: &[Value], since: u64) -> Vec<Row> {
    let mut groups: BTreeMap<(String, String), Vec<&Value>> = BTreeMap::new();
    for r in hook_runs(records, since) {
        let event = r["event"].as_str().unwrap_or("?").to_string();
        let tool = r["tool"].as_str().unwrap_or("-").to_string();
        groups.entry((event, tool)).or_default().push(r);
    }
    let mut rows: Vec<Row> = groups
        .into_iter()
        .map(|((event, tool), rs)| {
            let visits = |r: &Value| r["visits"].as_array().cloned().unwrap_or_default();
            let any = |r: &Value, f: &dyn Fn(&Value) -> bool| visits(r).iter().any(f);
            let mut ms: Vec<f64> = rs
                .iter()
                .filter_map(|r| r["profile"]["total_ms"].as_f64())
                .collect();
            ms.sort_by(f64::total_cmp);
            Row {
                runs: rs.len(),
                caught: rs
                    .iter()
                    .filter(|r| any(r, &|v| v["snapshot"].is_string()))
                    .count(),
                swept: rs
                    .iter()
                    .filter(|r| any(r, &|v| v["via"] == "sweep" && v["snapshot"].is_string()))
                    .count(),
                fast: rs.iter().filter(|r| any(r, &|v| v["fast"] == true)).count(),
                busy: rs.iter().filter(|r| any(r, &|v| v["busy"] == true)).count(),
                errors: rs.iter().filter(|r| r["error"].is_string()).count(),
                p50_ms: percentile(&ms, 0.5),
                p95_ms: percentile(&ms, 0.95),
                event,
                tool,
            }
        })
        .collect();
    rows.sort_by(|a, b| b.runs.cmp(&a.runs).then(a.event.cmp(&b.event)));
    rows
}

/// Hook runs at or after `since`; the log also holds read commands, which aren't hook runs.
fn hook_runs(records: &[Value], since: u64) -> impl Iterator<Item = &Value> {
    records
        .iter()
        .filter(move |r| r["time"].as_u64().unwrap_or(0) >= since && r["command"].is_null())
}

#[derive(Debug, Default, Serialize)]
pub struct RepoRow {
    pub repo: String,
    /// Hook runs that visited the repo.
    pub visits: usize,
    pub caught: usize,
    pub swept: usize,
    pub fast: usize,
    pub busy: usize,
    pub log: usize,
    /// Diffs, and restore previews (`restore --dry-run`).
    pub diff: usize,
    pub show: usize,
    /// Restores applied.
    pub restore: usize,
}

/// One row per repo, most visited first: what hooks captured there, and what was read back.
pub fn summarize_repos(records: &[Value], since: u64) -> Vec<RepoRow> {
    let mut repos: BTreeMap<String, RepoRow> = BTreeMap::new();
    fn entry<'a>(repos: &'a mut BTreeMap<String, RepoRow>, repo: &Value) -> &'a mut RepoRow {
        let repo = repo.as_str().unwrap_or("?").to_string();
        repos.entry(repo.clone()).or_insert_with(|| RepoRow {
            repo,
            ..Default::default()
        })
    }
    for r in records
        .iter()
        .filter(|r| r["time"].as_u64().unwrap_or(0) >= since)
    {
        if let Some(command) = r["command"].as_str() {
            let row = entry(&mut repos, &r["repo"]);
            match (command, r["dry_run"] == true) {
                ("log", _) => row.log += 1,
                ("diff", _) | ("restore", true) => row.diff += 1,
                ("show", _) => row.show += 1,
                ("restore", false) => row.restore += 1,
                _ => {}
            }
            continue;
        }
        for v in r["visits"].as_array().into_iter().flatten() {
            let row = entry(&mut repos, &v["repo"]);
            let caught = v["snapshot"].is_string();
            row.visits += 1;
            row.caught += usize::from(caught);
            row.swept += usize::from(caught && v["via"] == "sweep");
            row.fast += usize::from(v["fast"] == true);
            row.busy += usize::from(v["busy"] == true);
        }
    }
    let mut rows: Vec<RepoRow> = repos.into_values().collect();
    rows.sort_by(|a, b| b.visits.cmp(&a.visits).then(a.repo.cmp(&b.repo)));
    rows
}

pub fn render_repos(rows: &[RepoRow]) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut out = format!(
        "{:>6} {:>7} {:>6} {:>6} {:>5} {:>5} {:>5} {:>5} {:>7}  {}\n",
        "visits", "caught", "swept", "fast", "busy", "log", "diff", "show", "restore", "repo"
    );
    for r in rows {
        out.push_str(&format!(
            "{:>6} {:>7} {:>6} {:>6} {:>5} {:>5} {:>5} {:>5} {:>7}  {}\n",
            r.visits,
            r.caught,
            r.swept,
            r.fast,
            r.busy,
            r.log,
            r.diff,
            r.show,
            r.restore,
            tilde(&r.repo, &home)
        ));
    }
    out
}

/// `~` for the home directory, matched on whole path components.
fn tilde(path: &str, home: &str) -> String {
    let home = home.trim_end_matches('/');
    match path.strip_prefix(home) {
        Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => {
            format!("~{rest}")
        }
        _ => path.to_string(),
    }
}

/// Nearest-rank percentile, to 0.1 ms.
fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let i = ((sorted.len() as f64 * p).ceil() as usize).clamp(1, sorted.len()) - 1;
    (sorted[i] * 10.0).round() / 10.0
}

pub fn render(rows: &[Row]) -> String {
    let mut out = format!(
        "{:<18} {:<14} {:>6} {:>7} {:>6} {:>6} {:>5} {:>6} {:>8} {:>8}\n",
        "event", "tool", "runs", "caught", "swept", "fast", "busy", "errors", "p50 ms", "p95 ms"
    );
    for r in rows {
        out.push_str(&format!(
            "{:<18} {:<14} {:>6} {:>7} {:>6} {:>6} {:>5} {:>6} {:>8.1} {:>8.1}\n",
            r.event,
            r.tool,
            r.runs,
            r.caught,
            r.swept,
            r.fast,
            r.busy,
            r.errors,
            r.p50_ms,
            r.p95_ms
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn groups_by_event_and_tool_and_counts_outcomes() {
        let records = vec![
            json!({"time": 10, "event": "PostToolUse", "tool": "Bash", "profile": {"total_ms": 10.0}, "visits": [{"fast": true}]}),
            json!({"time": 11, "event": "PostToolUse", "tool": "Bash", "profile": {"total_ms": 90.0}, "visits": [{"snapshot": "abc"}]}),
            json!({"time": 12, "event": "PostToolUse", "tool": "Bash", "profile": {"total_ms": 20.0}, "visits": [{"busy": true}]}),
            json!({"time": 13, "event": "Stop", "profile": {"total_ms": 5.0}, "error": "boom"}),
            json!({"time": 14, "event": "Stop", "profile": {"total_ms": 7.0}, "visits": [{"via": "cwd", "fast": true}, {"via": "sweep", "snapshot": "def"}]}),
            json!({"time": 1, "event": "Stop", "profile": {"total_ms": 5.0}}),
        ];
        let rows = summarize(&records, 10);
        assert_eq!(rows.len(), 2);
        let bash = &rows[0];
        assert_eq!(
            (bash.event.as_str(), bash.tool.as_str()),
            ("PostToolUse", "Bash")
        );
        assert_eq!(
            (bash.runs, bash.caught, bash.fast, bash.busy, bash.errors),
            (3, 1, 1, 1, 0)
        );
        assert_eq!((bash.p50_ms, bash.p95_ms), (20.0, 90.0));
        let stop = &rows[1];
        assert_eq!((stop.tool.as_str(), stop.runs, stop.errors), ("-", 2, 1));
        assert_eq!((stop.caught, stop.swept, stop.fast), (1, 1, 1));
    }

    #[test]
    fn tilde_shortens_only_whole_home_components() {
        assert_eq!(tilde("/Users/me/.claude", "/Users/me"), "~/.claude");
        assert_eq!(tilde("/Users/me", "/Users/me/"), "~");
        assert_eq!(tilde("/Users/meg/x", "/Users/me"), "/Users/meg/x");
        assert_eq!(tilde("/srv/x", ""), "/srv/x");
    }

    #[test]
    fn read_commands_are_not_hook_runs() {
        let records = vec![
            json!({"time": 10, "event": "Stop", "profile": {"total_ms": 5.0}, "visits": []}),
            json!({"time": 11, "command": "show", "repo": "/a"}),
        ];
        let rows = summarize(&records, 0);
        assert_eq!((rows.len(), rows[0].runs), (1, 1));
    }

    #[test]
    fn per_repo_counts_captures_and_reads() {
        let records = vec![
            json!({"time": 10, "event": "Stop", "visits": [
                {"repo": "/a", "via": "cwd", "fast": true},
                {"repo": "/b", "via": "sweep", "snapshot": "x"},
            ]}),
            json!({"time": 11, "event": "PostToolUse", "visits": [{"repo": "/a", "via": "file", "snapshot": "y"}]}),
            json!({"time": 12, "event": "PreToolUse", "visits": [{"repo": "/a", "via": "file", "busy": true}]}),
            json!({"time": 13, "command": "log", "repo": "/b"}),
            json!({"time": 14, "command": "diff", "repo": "/b"}),
            json!({"time": 15, "command": "restore", "dry_run": true, "repo": "/b"}),
            json!({"time": 16, "command": "restore", "repo": "/b"}),
            json!({"time": 17, "command": "show", "repo": "/c"}),
            json!({"time": 1, "command": "show", "repo": "/a"}),
        ];
        let rows = summarize_repos(&records, 10);
        let a = &rows[0];
        assert_eq!(a.repo, "/a");
        assert_eq!(
            (a.visits, a.caught, a.swept, a.fast, a.busy, a.show),
            (3, 1, 0, 1, 1, 0)
        );
        let b = rows.iter().find(|r| r.repo == "/b").unwrap();
        assert_eq!(
            (b.visits, b.caught, b.swept, b.log, b.diff, b.restore),
            (1, 1, 1, 1, 2, 1)
        );
        let c = rows.iter().find(|r| r.repo == "/c").unwrap();
        assert_eq!((c.visits, c.show), (0, 1));
    }
}
