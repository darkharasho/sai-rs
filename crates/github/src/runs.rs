//! GitHub Actions runs for the chat's live CI cards. Blocking calls: run
//! them off the UI thread.

use std::io;

use serde_json::Value;

use crate::{UA, agent, err};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Queued,
    Running,
    Passed,
    Failed,
    Cancelled,
    Skipped,
}

impl State {
    fn from(status: &str, conclusion: Option<&str>) -> Self {
        match status {
            "completed" => match conclusion.unwrap_or("") {
                "success" => State::Passed,
                "cancelled" => State::Cancelled,
                "skipped" | "neutral" => State::Skipped,
                _ => State::Failed,
            },
            "in_progress" => State::Running,
            _ => State::Queued,
        }
    }

    pub fn done(self) -> bool {
        !matches!(self, State::Queued | State::Running)
    }

    pub fn label(self) -> &'static str {
        match self {
            State::Queued => "queued",
            State::Running => "running",
            State::Passed => "passed",
            State::Failed => "failed",
            State::Cancelled => "cancelled",
            State::Skipped => "skipped",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Job {
    pub name: String,
    pub state: State,
    /// The step running now, or the one that failed.
    pub step: Option<String>,
    /// Unix seconds.
    pub started: Option<u64>,
    pub finished: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct Run {
    pub id: u64,
    pub number: u64,
    /// Workflow file name, e.g. `release.yml`.
    pub workflow: String,
    pub title: String,
    pub branch: String,
    pub sha: String,
    pub url: String,
    pub state: State,
    pub started: Option<u64>,
    pub updated: Option<u64>,
    pub jobs: Vec<Job>,
}

/// GET an API path, signed in when a token is given.
fn get(path: &str, token: Option<&str>) -> io::Result<Value> {
    let url = format!("https://api.github.com{path}");
    let mut req = agent()
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", UA);
    let auth;
    if let Some(t) = token {
        auth = format!("Bearer {t}");
        req = req.header("Authorization", &auth);
    }
    let mut resp = req.call().map_err(|e| err(e.to_string()))?;
    let status = resp.status().as_u16();
    let text = resp.body_mut().read_to_string().unwrap_or_default();
    let json: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if status >= 400 {
        let msg = json
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("request failed");
        return Err(err(format!("GitHub {status}: {msg}")));
    }
    Ok(json)
}

/// A token for API calls: the sai-rs GitHub sign-in, else the `gh` CLI's.
pub fn token() -> Option<String> {
    if let Some(a) = crate::load_account() {
        return Some(a.token);
    }
    // Through sai_host: the host's gh inside a Flatpak, no console on Windows.
    let out = sai_host::command("gh", &[])
        .args(["auth", "token"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let t = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (out.status.success() && !t.is_empty()).then_some(t)
}

/// `https://github.com/<owner>/<repo>/actions/runs/<id>[/…]`.
pub fn parse_run_url(url: &str) -> Option<(String, String, u64)> {
    let rest = url
        .trim()
        .strip_prefix("https://github.com/")
        .or_else(|| url.trim().strip_prefix("http://github.com/"))?;
    let mut parts = rest.split('/');
    let owner = parts.next()?.to_string();
    let repo = parts.next()?.to_string();
    if parts.next()? != "actions" || parts.next()? != "runs" {
        return None;
    }
    let id = parts.next()?.parse().ok()?;
    (!owner.is_empty() && !repo.is_empty()).then_some((owner, repo, id))
}

/// Newest run created at or after `after` (unix seconds) on `branch`,
/// optionally of one workflow file.
pub fn find_run(
    owner: &str,
    repo: &str,
    branch: Option<&str>,
    workflow: Option<&str>,
    after: u64,
    token: Option<&str>,
) -> io::Result<Option<u64>> {
    let base = match workflow {
        Some(w) => format!("/repos/{owner}/{repo}/actions/workflows/{w}/runs"),
        None => format!("/repos/{owner}/{repo}/actions/runs"),
    };
    let mut path = format!("{base}?per_page=10");
    if let Some(b) = branch {
        path.push_str("&branch=");
        path.push_str(&encode(b));
    }
    let json = get(&path, token)?;
    let runs = json
        .get("workflow_runs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(runs
        .iter()
        .filter(|r| {
            r.get("created_at")
                .and_then(Value::as_str)
                .and_then(iso_secs)
                .is_some_and(|t| t >= after)
        })
        .find_map(|r| r.get("id").and_then(Value::as_u64)))
}

/// A run and its jobs.
pub fn run(owner: &str, repo: &str, id: u64, token: Option<&str>) -> io::Result<Run> {
    let r = get(&format!("/repos/{owner}/{repo}/actions/runs/{id}"), token)?;
    let j = get(
        &format!("/repos/{owner}/{repo}/actions/runs/{id}/jobs?per_page=100"),
        token,
    )?;
    Ok(parse(&r, &j))
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn time(v: &Value, k: &str) -> Option<u64> {
    v.get(k).and_then(Value::as_str).and_then(iso_secs)
}

fn parse(r: &Value, j: &Value) -> Run {
    let jobs = j
        .get("jobs")
        .and_then(Value::as_array)
        .map(|jobs| {
            jobs.iter()
                .map(|job| {
                    let state = State::from(s(job, "status"), job["conclusion"].as_str());
                    let steps = job.get("steps").and_then(Value::as_array);
                    let pick = |want: &dyn Fn(&Value) -> bool| {
                        steps
                            .and_then(|st| st.iter().find(|x| want(x)))
                            .map(|x| s(x, "name").to_string())
                    };
                    let step = match state {
                        State::Running => pick(&|x| s(x, "status") == "in_progress"),
                        State::Failed => pick(&|x| s(x, "conclusion") == "failure"),
                        _ => None,
                    };
                    Job {
                        name: s(job, "name").to_string(),
                        state,
                        step,
                        started: time(job, "started_at"),
                        finished: time(job, "completed_at"),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let path = s(r, "path");
    let workflow = path.rsplit('/').next().unwrap_or(path);
    // `path` can carry a ref suffix: `.github/workflows/ci.yml@main`.
    let workflow = workflow.split('@').next().unwrap_or(workflow);
    Run {
        id: r["id"].as_u64().unwrap_or(0),
        number: r["run_number"].as_u64().unwrap_or(0),
        workflow: if workflow.is_empty() {
            s(r, "name").to_string()
        } else {
            workflow.to_string()
        },
        title: s(r, "display_title").to_string(),
        branch: s(r, "head_branch").to_string(),
        sha: s(r, "head_sha").chars().take(7).collect(),
        url: s(r, "html_url").to_string(),
        state: State::from(s(r, "status"), r["conclusion"].as_str()),
        started: time(r, "run_started_at").or_else(|| time(r, "created_at")),
        updated: time(r, "updated_at"),
        jobs,
    }
}

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// `2026-12-15T10:04:05Z` → unix seconds.
pub fn iso_secs(t: &str) -> Option<u64> {
    let b = t.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[10] != b'T' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| t.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let (hh, mm, ss) = (n(11..13)?, n(14..16)?, n(17..19)?);
    // Days from civil (Howard Hinnant).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + hh * 3600 + mm * 60 + ss).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn iso() {
        assert_eq!(iso_secs("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(iso_secs("2024-02-29T12:00:00Z"), Some(1_709_208_000));
        assert_eq!(iso_secs("nope"), None);
    }

    #[test]
    fn run_urls() {
        assert_eq!(
            parse_run_url("https://github.com/a/b/actions/runs/42/job/7"),
            Some(("a".into(), "b".into(), 42))
        );
        assert_eq!(parse_run_url("https://github.com/a/b/pull/3"), None);
    }

    #[test]
    fn parses_run_and_jobs() {
        let r = json!({"id": 9, "run_number": 142, "path": ".github/workflows/release.yml@v1",
            "display_title": "v0.1.7", "head_branch": "main", "head_sha": "dae57ee0123",
            "html_url": "https://x", "status": "in_progress", "conclusion": null,
            "run_started_at": "2026-12-15T10:00:00Z"});
        let j = json!({"jobs": [
            {"name": "linux", "status": "completed", "conclusion": "success", "steps": []},
            {"name": "mac", "status": "in_progress", "conclusion": null, "steps": [
                {"name": "checkout", "status": "completed", "conclusion": "success"},
                {"name": "build", "status": "in_progress", "conclusion": null}]},
            {"name": "test", "status": "completed", "conclusion": "failure", "steps": [
                {"name": "cargo test", "status": "completed", "conclusion": "failure"}]}
        ]});
        let run = parse(&r, &j);
        assert_eq!(run.workflow, "release.yml");
        assert_eq!(run.sha, "dae57ee");
        assert_eq!(run.state, State::Running);
        assert_eq!(run.jobs[0].state, State::Passed);
        assert_eq!(run.jobs[1].step.as_deref(), Some("build"));
        assert_eq!(run.jobs[2].state, State::Failed);
        assert_eq!(run.jobs[2].step.as_deref(), Some("cargo test"));
    }
}
