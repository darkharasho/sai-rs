//! GitHub sign-in (OAuth device flow) and settings sync to a private
//! `sai-rs-config` repo via the contents API. Blocking calls: run them off
//! the UI thread.
//!
//! The token is kept in `<data dir>/sai-rs/github.json`, readable only by
//! the user on Unix.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Once,
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD as B64};
use serde::{Deserialize, Serialize};

pub mod runs;
pub mod update;

/// darkharasho's OAuth app (the same one sai uses).
const CLIENT_ID: &str = "Ov23lix7TYcz9hm8M874";
pub const SYNC_REPO: &str = "sai-rs-config";
const SYNC_FILE: &str = "settings.toml";
pub(crate) const UA: &str = "sai-rs";

pub(crate) fn install_tls() {
    static TLS: Once = Once::new();
    TLS.call_once(|| {
        // ring builds everywhere without cmake/NASM; aws-lc (post-quantum)
        // would complicate the Windows build for little gain here.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// The client for API calls: small responses, so a 30 s deadline.
pub(crate) fn agent() -> ureq::Agent {
    install_tls();
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .into()
}

pub(crate) fn err(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

#[derive(Clone, Debug, Deserialize)]
pub struct DeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    #[serde(default = "five")]
    pub interval: u64,
    #[serde(default = "nine_hundred")]
    pub expires_in: u64,
}

fn five() -> u64 {
    5
}
fn nine_hundred() -> u64 {
    900
}

#[derive(Debug, PartialEq)]
pub enum Poll {
    Pending,
    SlowDown,
    Token(String),
    Failed(String),
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Account {
    pub login: String,
    pub name: Option<String>,
    pub token: String,
    /// SHA of settings.toml in the sync repo at the last sync.
    #[serde(default)]
    pub remote_sha: Option<String>,
    /// Hash of the local file content at the last sync.
    #[serde(default)]
    pub local_hash: Option<u64>,
}

pub fn start_device_flow() -> io::Result<DeviceCode> {
    let mut resp = agent()
        .post("https://github.com/login/device/code")
        .header("Accept", "application/json")
        .header("User-Agent", UA)
        .send_form([("client_id", CLIENT_ID), ("scope", "repo read:user")])
        .map_err(|e| err(e.to_string()))?;
    resp.body_mut()
        .read_json::<DeviceCode>()
        .map_err(|e| err(format!("device flow: {e}")))
}

pub fn poll_device_flow(code: &DeviceCode) -> io::Result<Poll> {
    #[derive(Deserialize)]
    struct R {
        access_token: Option<String>,
        error: Option<String>,
    }
    let mut resp = agent()
        .post("https://github.com/login/oauth/access_token")
        .header("Accept", "application/json")
        .header("User-Agent", UA)
        .send_form([
            ("client_id", CLIENT_ID),
            ("device_code", code.device_code.as_str()),
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ])
        .map_err(|e| err(e.to_string()))?;
    let r: R = resp
        .body_mut()
        .read_json()
        .map_err(|e| err(e.to_string()))?;
    Ok(match (r.access_token, r.error.as_deref()) {
        (Some(t), _) => Poll::Token(t),
        (None, Some("authorization_pending")) | (None, None) => Poll::Pending,
        (None, Some("slow_down")) => Poll::SlowDown,
        (None, Some(e)) => Poll::Failed(e.to_string()),
    })
}

fn api(
    method: &str,
    path: &str,
    token: &str,
    body: Option<serde_json::Value>,
) -> io::Result<(u16, serde_json::Value)> {
    let url = format!("https://api.github.com{path}");
    let a = agent();
    let auth = format!("Bearer {token}");
    let resp = match (method, body) {
        ("GET", _) => a
            .get(&url)
            .header("Authorization", &auth)
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", UA)
            .call(),
        ("PUT", Some(b)) => a
            .put(&url)
            .header("Authorization", &auth)
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", UA)
            .send_json(b),
        ("POST", Some(b)) => a
            .post(&url)
            .header("Authorization", &auth)
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", UA)
            .send_json(b),
        _ => return Err(err("bad request")),
    };
    let mut resp = resp.map_err(|e| err(e.to_string()))?;
    let status = resp.status().as_u16();
    if status == 401 {
        // The token was revoked or expired; callers sign out on this kind.
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "GitHub sign-in expired or was revoked",
        ));
    }
    let text = resp.body_mut().read_to_string().unwrap_or_default();
    let json = serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
    Ok((status, json))
}

fn api_ok(
    method: &str,
    path: &str,
    token: &str,
    body: Option<serde_json::Value>,
) -> io::Result<serde_json::Value> {
    let (status, json) = api(method, path, token, body)?;
    if status >= 400 {
        let msg = json
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("request failed");
        return Err(err(format!("GitHub {status}: {msg}")));
    }
    Ok(json)
}

/// Finish sign-in: look up the user for a fresh token.
pub fn account_for(token: String) -> io::Result<Account> {
    let me = api_ok("GET", "/user", &token, None)?;
    Ok(Account {
        login: me["login"]
            .as_str()
            .ok_or_else(|| err("no login"))?
            .to_string(),
        name: me["name"].as_str().map(str::to_string),
        token,
        remote_sha: None,
        local_hash: None,
    })
}

// ---- token storage --------------------------------------------------------

pub fn account_path() -> PathBuf {
    sai_settings::data_dir().join("github.json")
}

pub fn load_account() -> Option<Account> {
    serde_json::from_slice(&fs::read(account_path()).ok()?).ok()
}

pub fn save_account(a: &Account) -> io::Result<()> {
    let path = account_path();
    // Created 0600: the token is never readable by others, even briefly.
    sai_settings::write_private(
        &path,
        &serde_json::to_vec_pretty(a).map_err(io::Error::other)?,
    )
}

pub fn sign_out() -> io::Result<()> {
    match fs::remove_file(account_path()) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

// ---- sync ----------------------------------------------------------------

/// FNV-1a; only used to notice local edits between syncs.
pub fn hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum Plan {
    /// Nothing changed anywhere.
    UpToDate,
    /// Remote changed, local didn't: take remote.
    Pull,
    /// Local changed (or remote is empty): upload.
    Push,
    /// Both changed since the last sync: keep local and upload it.
    ConflictKeepLocal,
}

/// Decide what to do from what changed since the last sync.
pub fn plan(
    last_remote_sha: Option<&str>,
    remote_sha: Option<&str>,
    last_local: Option<u64>,
    local: u64,
) -> Plan {
    let remote_changed = remote_sha.is_some() && remote_sha != last_remote_sha;
    let local_changed = last_local != Some(local);
    match (remote_sha.is_none(), remote_changed, local_changed) {
        (true, _, _) => Plan::Push,
        (false, false, false) => Plan::UpToDate,
        (false, true, false) => Plan::Pull,
        (false, false, true) => Plan::Push,
        (false, true, true) if last_remote_sha.is_none() => Plan::Pull,
        (false, true, true) => Plan::ConflictKeepLocal,
    }
}

fn ensure_repo(a: &Account) -> io::Result<()> {
    let (status, _) = api(
        "GET",
        &format!("/repos/{}/{SYNC_REPO}", a.login),
        &a.token,
        None,
    )?;
    if status == 200 {
        return Ok(());
    }
    if status != 404 {
        return Err(err(format!("GitHub {status} checking {SYNC_REPO}")));
    }
    api_ok(
        "POST",
        "/user/repos",
        &a.token,
        Some(serde_json::json!({
            "name": SYNC_REPO,
            "private": true,
            "description": "sai-rs settings sync",
            "auto_init": true,
        })),
    )?;
    std::thread::sleep(Duration::from_millis(1500));
    Ok(())
}

/// Sync `settings_file` with the repo. Returns a short summary and updates
/// `a`'s sync markers (caller saves the account).
pub fn sync(a: &mut Account, settings_file: &Path) -> io::Result<String> {
    ensure_repo(a)?;
    let path = format!("/repos/{}/{SYNC_REPO}/contents/{SYNC_FILE}", a.login);
    let (status, remote) = api("GET", &path, &a.token, None)?;
    let (remote_sha, remote_text) = if status == 200 {
        let sha = remote["sha"].as_str().map(str::to_string);
        let content: String = remote["content"]
            .as_str()
            .unwrap_or("")
            .split_whitespace()
            .collect();
        let text = B64.decode(content).map_err(|e| err(e.to_string()))?;
        (sha, Some(text))
    } else if status == 404 {
        (None, None)
    } else {
        return Err(err(format!("GitHub {status} reading settings")));
    };
    let local = fs::read(settings_file).unwrap_or_default();
    let local_hash = hash(&local);
    let decision = plan(
        a.remote_sha.as_deref(),
        remote_sha.as_deref(),
        a.local_hash,
        local_hash,
    );
    let summary = match decision {
        Plan::UpToDate => "Settings are in sync".to_string(),
        Plan::Pull => {
            let text = remote_text.unwrap_or_default();
            sai_settings::write_atomic(settings_file, &text)?;
            a.local_hash = Some(hash(&text));
            a.remote_sha = remote_sha;
            return Ok("Pulled settings from GitHub".into());
        }
        Plan::Push | Plan::ConflictKeepLocal => {
            if local.is_empty() {
                return Ok("No local settings to sync yet".into());
            }
            let mut body = serde_json::json!({ "message": "sync: update settings", "content": B64.encode(&local) });
            if let Some(sha) = &remote_sha {
                body["sha"] = serde_json::json!(sha);
            }
            let r = api_ok("PUT", &path, &a.token, Some(body))?;
            a.remote_sha = r["content"]["sha"].as_str().map(str::to_string);
            if decision == Plan::ConflictKeepLocal {
                "Both copies changed; kept this machine's settings".to_string()
            } else {
                "Pushed settings to GitHub".to_string()
            }
        }
    };
    a.local_hash = Some(local_hash);
    if decision == Plan::UpToDate {
        a.remote_sha = remote_sha;
    }
    Ok(summary)
}

/// A fetched resource: status, content type, body.
pub struct Fetched {
    pub status: u16,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

/// GET `url` (blocking), following redirects, with the body capped at
/// `limit` bytes. For loading images shown in chat.
pub fn fetch(url: &str, limit: u64) -> io::Result<Fetched> {
    let mut res = agent()
        .get(url)
        .header("User-Agent", UA)
        .call()
        .map_err(|e| err(e.to_string()))?;
    let status = res.status().as_u16();
    let content_type = res
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let body = res
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(|e| err(e.to_string()))?;
    Ok(Fetched {
        status,
        content_type,
        body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_plans() {
        // First sync on a fresh account: remote empty → push.
        assert_eq!(plan(None, None, None, 1), Plan::Push);
        // New machine signs in to an existing remote → pull.
        assert_eq!(plan(None, Some("a"), None, 1), Plan::Pull);
        // Nothing changed.
        assert_eq!(plan(Some("a"), Some("a"), Some(1), 1), Plan::UpToDate);
        // Edited locally.
        assert_eq!(plan(Some("a"), Some("a"), Some(1), 2), Plan::Push);
        // Edited on another machine.
        assert_eq!(plan(Some("a"), Some("b"), Some(1), 1), Plan::Pull);
        // Both.
        assert_eq!(
            plan(Some("a"), Some("b"), Some(1), 2),
            Plan::ConflictKeepLocal
        );
    }

    #[test]
    fn device_code_parses_with_defaults() {
        let c: DeviceCode = serde_json::from_str(
            r#"{"device_code":"d","user_code":"ABCD-1234","verification_uri":"https://github.com/login/device"}"#,
        )
        .unwrap();
        assert_eq!(c.interval, 5);
        assert_eq!(c.user_code, "ABCD-1234");
    }

    #[test]
    fn tls_agent_builds() {
        let _ = agent();
    }

    /// Network check: `cargo test -p sai-github -- --ignored`.
    #[test]
    #[ignore]
    fn tls_reaches_github() {
        let mut r = agent()
            .get("https://api.github.com/zen")
            .header("User-Agent", UA)
            .call()
            .unwrap();
        assert_eq!(r.status().as_u16(), 200);
        assert!(!r.body_mut().read_to_string().unwrap().is_empty());
    }
}
