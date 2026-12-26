//! Swarm: agents here hand chats to paired computers (see
//! `docs/superpowers/specs/2026-12-24-swarm-design.md`).
//!
//! - this module: what a machine is (facts), which repository a folder is,
//!   and picking a machine for a job.
//! - [`client`]: the `peer_*` MCP tools, run on their own threads.
//! - [`watch`]: follows the jobs and brings their results back.
//! - [`jobs`]: shows them in the UI.
//!
//! The serving side (`peer.info`, `agent.*`) is `link_host::agents`.

use std::path::Path;

use serde::{Deserialize, Serialize};

pub mod client;
pub mod jobs;
pub mod presence;
pub mod watch;

/// Answer a `peer_*` tool call on its own thread, for the chat's project.
pub fn run_tool(call: sai_bridge::ToolCall, cx: &mut gpui::App) {
    let (root, cwd) = crate::workspace::target(call.window, cx)
        .map(|(_, shell)| {
            let shell = shell.read(cx);
            let cwd = call.chat.as_deref().and_then(|id| shell.chat_cwd(id, cx));
            (shell.root.clone(), cwd)
        })
        .unzip();
    let cwd: Option<std::path::PathBuf> = cwd.flatten();
    let dir = crate::link_host::link_dir(cx);
    let spawned = std::thread::Builder::new()
        .name("peer-tool".into())
        .spawn(move || {
            let asking = match (&call.chat, &root) {
                (Some(c), Some(r)) => Some(client::Asking {
                    chat_id: c,
                    root: r,
                    cwd: cwd.as_deref().unwrap_or(r),
                }),
                _ => None,
            };
            let r = client::call(
                &dir,
                root.as_deref(),
                asking.as_ref(),
                &call.name,
                &call.args,
            );
            let _ = call.reply.send_blocking(r);
        });
    if let Err(e) = spawned {
        eprintln!("sai-rs: couldn't start a peer tool thread: {e}");
    }
}

/// What a machine offers, for choosing where work runs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Facts {
    pub os: String,
    pub arch: String,
    pub cpus: u32,
    /// Total memory; 0 when unknown.
    pub memory_mb: u64,
    /// Provider ids whose CLI is installed.
    pub providers: Vec<String>,
}

/// This machine's facts. Looks for provider CLIs: run it off the UI thread.
pub fn facts() -> Facts {
    Facts {
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        cpus: std::thread::available_parallelism().map_or(1, |n| n.get() as u32),
        memory_mb: memory_mb().unwrap_or(0),
        providers: sai_chat::ProviderKind::ALL
            .into_iter()
            .filter(|p| sai_chat::process::find_binary(p.binary()).is_some())
            .map(|p| p.id().to_string())
            .collect(),
    }
}

#[cfg(target_os = "linux")]
fn memory_mb() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = text.lines().find(|l| l.starts_with("MemTotal:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024)
}

#[cfg(target_os = "macos")]
fn memory_mb() -> Option<u64> {
    let mut bytes: u64 = 0;
    let mut len = std::mem::size_of::<u64>();
    // SAFETY: the name is NUL-terminated and `bytes`/`len` describe a u64.
    let r = unsafe {
        libc::sysctlbyname(
            c"hw.memsize".as_ptr(),
            (&mut bytes as *mut u64).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (r == 0).then_some(bytes / (1024 * 1024))
}

#[cfg(windows)]
fn memory_mb() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: a zeroed MEMORYSTATUSEX with dwLength set is what the call
    // expects.
    unsafe {
        let mut m: MEMORYSTATUSEX = std::mem::zeroed();
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        (GlobalMemoryStatusEx(&mut m) != 0).then_some(m.ullTotalPhys / (1024 * 1024))
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn memory_mb() -> Option<u64> {
    None
}

/// A git remote URL as `host/owner/repo`, lowercase, whatever its form
/// (`https://`, `ssh://`, `git@host:owner/repo.git`), so clones of one
/// repository match across machines.
pub fn normalize_remote(url: &str) -> Option<String> {
    let url = url.trim();
    let rest = if let Some((_, after)) = url.split_once("://") {
        // Drop `user@` and a port from the authority.
        let (auth, path) = after.split_once('/').unwrap_or((after, ""));
        let host = auth.rsplit('@').next().unwrap_or(auth);
        let host = host.split(':').next().unwrap_or(host);
        format!("{host}/{path}")
    } else if let Some((auth, path)) = url.split_once(':') {
        // scp-like `git@github.com:owner/repo`; a Windows path (`C:\…`)
        // or a bare local path isn't a remote.
        if auth.len() < 2 || auth.contains('/') || auth.contains('\\') {
            return None;
        }
        let host = auth.rsplit('@').next().unwrap_or(auth);
        format!("{host}/{path}")
    } else {
        return None;
    };
    let rest = rest.trim_end_matches('/');
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let rest = rest.trim_end_matches('/').to_lowercase();
    (rest.contains('/') && !rest.starts_with('/')).then_some(rest)
}

/// The `origin` URL of the repository at `dir`, as configured (runs git).
pub fn origin_url(dir: &Path) -> Option<String> {
    let out = sai_git::command(dir)
        .args(["remote", "get-url", "origin"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|u| !u.is_empty())
}

/// The normalized `origin` of the repository at `dir` (runs git).
pub fn repo_of(dir: &Path) -> Option<String> {
    normalize_remote(&origin_url(dir)?)
}

/// How much a job asks of a machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Effort {
    Low,
    #[default]
    Medium,
    High,
}

impl Effort {
    pub fn parse(s: &str) -> Option<Effort> {
        match s.trim().to_ascii_lowercase().as_str() {
            "low" | "light" | "quick" => Some(Effort::Low),
            "medium" | "normal" => Some(Effort::Medium),
            "high" | "heavy" | "max" => Some(Effort::High),
            _ => None,
        }
    }

    /// The model a chat of `provider` runs at this effort when none was
    /// named: Claude's aliases; other providers keep their setting.
    pub fn model(self, provider: sai_chat::ProviderKind) -> Option<&'static str> {
        match provider {
            sai_chat::ProviderKind::Claude => Some(match self {
                Effort::Low => "haiku",
                Effort::Medium => "sonnet",
                Effort::High => "opus",
            }),
            _ => None,
        }
    }
}

/// `linux`, `macos` or `windows` for the names people use.
pub fn normalize_os(s: &str) -> String {
    match s.trim().to_ascii_lowercase().as_str() {
        "mac" | "macos" | "osx" | "darwin" | "apple" => "macos".into(),
        "win" | "windows" | "win32" | "win64" => "windows".into(),
        "linux" | "gnu/linux" => "linux".into(),
        other => other.into(),
    }
}

/// A paired computer as the picker sees it.
#[derive(Clone, Debug, Default)]
pub struct Candidate {
    pub name: String,
    pub online: bool,
    /// It lets agents from here start chats.
    pub accepts: bool,
    /// It has a clone of the project the job is for.
    pub has_project: bool,
    /// It doesn't, but would clone it.
    pub can_clone: bool,
    pub facts: Facts,
    /// Chats working there now.
    pub busy: u32,
}

/// What a job needs.
#[derive(Clone, Debug, Default)]
pub struct Needs {
    pub os: Option<String>,
    pub provider: Option<String>,
    pub effort: Effort,
    pub min_memory_mb: Option<u64>,
}

/// The candidate the job should go to, or why none fits. Among those that
/// fit, the least busy wins; a high-effort job prefers the biggest machine
/// (cores, then memory) before load, and a low one the least busy and then
/// the smallest, leaving big machines free.
pub fn pick(cands: &[Candidate], needs: &Needs) -> Result<usize, String> {
    let os = needs.os.as_deref().map(normalize_os);
    let mut why: Vec<String> = Vec::new();
    let fits: Vec<usize> = cands
        .iter()
        .enumerate()
        .filter(|(_, c)| {
            let miss = if !c.online {
                Some("offline")
            } else if !c.accepts {
                Some("doesn't let agents from here start chats")
            } else if !c.has_project && !c.can_clone {
                Some("has no clone of this project and can't clone it")
            } else if os.as_deref().is_some_and(|o| o != c.facts.os) {
                Some("wrong OS")
            } else if needs
                .provider
                .as_deref()
                .is_some_and(|p| !c.facts.providers.iter().any(|q| q == p))
            {
                Some("doesn't have that provider")
            } else if needs
                .min_memory_mb
                .is_some_and(|m| c.facts.memory_mb != 0 && c.facts.memory_mb < m)
            {
                Some("not enough memory")
            } else {
                None
            };
            if let Some(m) = miss {
                why.push(format!("{}: {m}", c.name));
            }
            miss.is_none()
        })
        .map(|(i, _)| i)
        .collect();
    // A machine that has the project beats one that would clone it first.
    let size = |c: &Candidate| (c.facts.cpus, c.facts.memory_mb);
    let best = match needs.effort {
        Effort::High => fits.iter().copied().max_by_key(|&i| {
            let c = &cands[i];
            (c.has_project, size(c), std::cmp::Reverse(c.busy))
        }),
        Effort::Medium => fits.iter().copied().min_by_key(|&i| {
            let c = &cands[i];
            (!c.has_project, c.busy, std::cmp::Reverse(size(c)))
        }),
        Effort::Low => fits.iter().copied().min_by_key(|&i| {
            let c = &cands[i];
            (!c.has_project, c.busy, size(c))
        }),
    };
    best.ok_or_else(|| {
        if cands.is_empty() {
            "no computers are paired: pair one in Settings › Devices › Pair a computer".into()
        } else {
            format!("no paired computer fits: {}", why.join("; "))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remotes_normalize_alike() {
        let want = Some("github.com/darkharasho/sai-rs".to_string());
        for u in [
            "https://github.com/darkharasho/sai-rs.git",
            "https://github.com/darkharasho/sai-rs",
            "https://user@github.com/darkharasho/sai-rs/",
            "ssh://git@github.com:22/darkharasho/sai-rs.git",
            "git@github.com:darkharasho/sai-rs.git",
            "git@GitHub.com:DarkHarasho/sai-rs\n",
        ] {
            assert_eq!(normalize_remote(u), want, "{u}");
        }
        assert_eq!(normalize_remote(r"C:\repos\x"), None);
        assert_eq!(normalize_remote("/srv/git/x.git"), None);
        assert_eq!(normalize_remote(""), None);
    }

    fn cand(name: &str, os: &str, cpus: u32, mem: u64, busy: u32) -> Candidate {
        Candidate {
            name: name.into(),
            online: true,
            accepts: true,
            has_project: true,
            can_clone: false,
            facts: Facts {
                os: os.into(),
                arch: "x86_64".into(),
                cpus,
                memory_mb: mem,
                providers: vec!["claude".into()],
            },
            busy,
        }
    }

    #[test]
    fn picks_by_os_and_load() {
        let c = vec![
            cand("titan", "linux", 32, 64_000, 2),
            cand("venus", "windows", 8, 16_000, 0),
            cand("mini", "linux", 8, 16_000, 0),
        ];
        let needs = |os: Option<&str>, effort| Needs {
            os: os.map(str::to_string),
            effort,
            ..Needs::default()
        };
        assert_eq!(pick(&c, &needs(Some("win"), Effort::Medium)), Ok(1));
        // Medium: least busy, bigger first among equals.
        assert_eq!(pick(&c, &needs(Some("linux"), Effort::Medium)), Ok(2));
        // High: the biggest, even if busy.
        assert_eq!(pick(&c, &needs(None, Effort::High)), Ok(0));
        // Low: least busy, smallest.
        assert_eq!(pick(&c, &needs(None, Effort::Low)), Ok(1));
    }

    #[test]
    fn explains_why_nothing_fits() {
        let mut off = cand("titan", "linux", 32, 64_000, 0);
        off.online = false;
        let mut shut = cand("venus", "windows", 8, 16_000, 0);
        shut.accepts = false;
        let mut bare = cand("mini", "macos", 8, 16_000, 0);
        bare.has_project = false;
        let e = pick(&[off, shut, bare], &Needs::default()).unwrap_err();
        assert!(e.contains("titan: offline"), "{e}");
        assert!(e.contains("venus: doesn't let agents"), "{e}");
        assert!(e.contains("mini: has no clone"), "{e}");
        // One that would clone it fits, behind one that has it.
        let mut cloner = cand("mini", "macos", 64, 128_000, 0);
        cloner.has_project = false;
        cloner.can_clone = true;
        let has = cand("titan", "linux", 8, 16_000, 3);
        let n = Needs::default();
        assert_eq!(pick(&[cloner.clone(), has.clone()], &n), Ok(1));
        assert_eq!(pick(&[cloner.clone()], &n), Ok(0));
        let n = Needs {
            effort: Effort::High,
            ..Needs::default()
        };
        assert_eq!(pick(&[cloner, has], &n), Ok(1));
        assert!(
            pick(&[], &Needs::default())
                .unwrap_err()
                .contains("Pair a computer")
        );
    }

    #[test]
    fn provider_and_memory_needs_filter() {
        let mut a = cand("a", "linux", 8, 8_000, 0);
        a.facts.providers = vec!["codex".into()];
        let b = cand("b", "linux", 8, 32_000, 1);
        let n = Needs {
            provider: Some("claude".into()),
            ..Needs::default()
        };
        assert_eq!(pick(&[a.clone(), b.clone()], &n), Ok(1));
        let n = Needs {
            min_memory_mb: Some(16_000),
            ..Needs::default()
        };
        assert_eq!(pick(&[a, b], &n), Ok(1));
    }

    #[test]
    fn effort_models() {
        use sai_chat::ProviderKind::*;
        assert_eq!(Effort::parse("HIGH"), Some(Effort::High));
        assert_eq!(Effort::High.model(Claude), Some("opus"));
        assert_eq!(Effort::Low.model(Claude), Some("haiku"));
        assert_eq!(Effort::High.model(Codex), None);
    }
}
