//! Claude Code plugins, through the `claude plugin` CLI: what's installed
//! (and which scope applies in this project) and what the marketplaces offer.

use std::{
    io,
    path::{Path, PathBuf},
};

use serde::Deserialize;

use crate::{auth::command, providers::ProviderKind};

/// Most specific first: the first applicable scope supplies a plugin's state.
const SCOPE_PRECEDENCE: [&str; 4] = ["managed", "local", "project", "user"];

#[derive(Clone, Debug, PartialEq)]
pub struct Installed {
    pub id: String,
    pub name: String,
    pub marketplace: String,
    pub version: String,
    pub enabled: bool,
    /// Scopes it's installed at that apply here, most specific first.
    pub scopes: Vec<String>,
    /// The scope whose enabled flag the CLI honours here.
    pub active_scope: String,
    pub mcp_servers: Vec<String>,
}

impl Installed {
    pub fn managed(&self) -> bool {
        self.scopes.iter().any(|s| s == "managed")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Available {
    pub id: String,
    pub name: String,
    pub description: String,
    pub marketplace: String,
    pub installs: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Catalog {
    pub installed: Vec<Installed>,
    /// Not installed here, most installed first.
    pub available: Vec<Available>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawInstalled {
    id: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    scope: String,
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    project_path: Option<PathBuf>,
    #[serde(default)]
    mcp_servers: serde_json::Map<String, serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAvailable {
    plugin_id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    marketplace_name: String,
    #[serde(default)]
    install_count: u64,
}

#[derive(Deserialize)]
struct RawList {
    #[serde(default)]
    installed: Vec<RawInstalled>,
    #[serde(default)]
    available: Vec<RawAvailable>,
}

fn split_id(id: &str) -> (String, String) {
    match id.rsplit_once('@') {
        Some((n, m)) if !n.is_empty() => (n.into(), m.into()),
        _ => (id.into(), String::new()),
    }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    a == b
        || std::fs::canonicalize(a)
            .ok()
            .zip(std::fs::canonicalize(b).ok())
            .is_some_and(|(a, b)| a == b)
}

/// Parse `claude plugin list --json --available`. One row per plugin id,
/// from the scopes that apply in `project`.
pub fn parse(json: &str, project: &Path) -> serde_json::Result<Catalog> {
    let raw: RawList = serde_json::from_str(json)?;
    let applies = |p: &RawInstalled| {
        p.scope == "user"
            || p.scope == "managed"
            || p.project_path
                .as_deref()
                .is_some_and(|d| same_dir(d, project))
    };
    let rank = |s: &str| {
        SCOPE_PRECEDENCE
            .iter()
            .position(|x| *x == s)
            .unwrap_or(SCOPE_PRECEDENCE.len())
    };
    let mut groups: Vec<(String, Vec<RawInstalled>)> = Vec::new();
    for p in raw.installed.into_iter().filter(applies) {
        match groups.iter_mut().find(|(id, _)| *id == p.id) {
            Some((_, v)) => v.push(p),
            None => groups.push((p.id.clone(), vec![p])),
        }
    }
    let mut installed: Vec<Installed> = groups
        .into_iter()
        .map(|(id, mut entries)| {
            entries.sort_by_key(|e| rank(&e.scope));
            let top = &entries[0];
            let (name, marketplace) = split_id(&id);
            Installed {
                name,
                marketplace,
                version: top.version.clone(),
                enabled: top.enabled,
                active_scope: top.scope.clone(),
                mcp_servers: top.mcp_servers.keys().cloned().collect(),
                scopes: entries.iter().map(|e| e.scope.clone()).collect(),
                id,
            }
        })
        .collect();
    installed.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    let mut available: Vec<Available> = raw
        .available
        .into_iter()
        .filter(|a| !installed.iter().any(|i| i.id == a.plugin_id))
        .map(|a| Available {
            name: if a.name.is_empty() {
                split_id(&a.plugin_id).0
            } else {
                a.name
            },
            id: a.plugin_id,
            description: a.description,
            marketplace: a.marketplace_name,
            installs: a.install_count,
        })
        .collect();
    available.sort_by(|a, b| {
        b.installs
            .cmp(&a.installs)
            .then_with(|| a.name.cmp(&b.name))
    });
    // A marketplace can be registered twice; keep each id once (most installs).
    let mut seen = std::collections::HashSet::new();
    available.retain(|a| seen.insert(a.id.clone()));
    Ok(Catalog {
        installed,
        available,
    })
}

/// Run `claude plugin <args>` in `project`. Errors carry the CLI's message.
pub fn run(project: &Path, args: &[&str]) -> io::Result<String> {
    let mut cmd = command(ProviderKind::Claude)?;
    cmd.arg("plugin").args(args).current_dir(project);
    let out = cmd.output()?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let msg = err
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .last()
        .unwrap_or("the claude CLI failed");
    Err(io::Error::other(msg.to_string()))
}

/// Everything installed and available. Reads the CLI's local marketplace
/// clones; blocks for as long as the CLI takes.
pub fn load(project: &Path) -> io::Result<Catalog> {
    let json = run(project, &["list", "--json", "--available"])?;
    parse(&json, project).map_err(io::Error::other)
}

pub fn install(project: &Path, id: &str) -> io::Result<String> {
    run(project, &["install", id])
}

/// Uninstall from every scope that applies here, so it's really gone.
pub fn uninstall(project: &Path, p: &Installed) -> io::Result<String> {
    if p.managed() {
        return Err(io::Error::other(
            "managed by your organization; it can't be uninstalled here",
        ));
    }
    let mut out = String::new();
    for scope in &p.scopes {
        out = run(project, &["uninstall", &p.id, "--scope", scope])?;
    }
    Ok(out)
}

/// Flip the enabled flag of the scope that applies here.
pub fn set_enabled(project: &Path, p: &Installed, on: bool) -> io::Result<String> {
    if p.active_scope == "managed" {
        return Err(io::Error::other("managed by your organization"));
    }
    run(
        project,
        &[
            if on { "enable" } else { "disable" },
            &p.id,
            "--scope",
            &p.active_scope,
        ],
    )
}

pub fn update(project: &Path, p: &Installed) -> io::Result<String> {
    run(project, &["update", &p.id, "--scope", &p.active_scope])
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = r#"{
      "installed": [
        {"id":"a@m1","version":"1.0","scope":"user","enabled":true,"mcpServers":{"srv":{}}},
        {"id":"a@m1","version":"1.1","scope":"project","enabled":false,"projectPath":"/work/p"},
        {"id":"b@m2","version":"2.0","scope":"project","enabled":true,"projectPath":"/elsewhere"},
        {"id":"c@m1","version":"0.1","scope":"local","enabled":true,"projectPath":"/work/p"}
      ],
      "available": [
        {"pluginId":"a@m1","name":"a","description":"","marketplaceName":"m1","installCount":5},
        {"pluginId":"x@m1","name":"x","description":"few","marketplaceName":"m1","installCount":3},
        {"pluginId":"y@m2","name":"y","description":"many","marketplaceName":"m2","installCount":90},
        {"pluginId":"y@m2","name":"y","description":"many","marketplaceName":"m2","installCount":0}
      ]
    }"#;

    #[test]
    fn most_specific_scope_wins_and_other_projects_are_ignored() {
        let c = parse(LIST, Path::new("/work/p")).unwrap();
        let ids: Vec<&str> = c.installed.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["a@m1", "c@m1"]);
        let a = &c.installed[0];
        assert_eq!(
            (a.active_scope.as_str(), a.enabled, a.version.as_str()),
            ("project", false, "1.1")
        );
        assert_eq!(a.scopes, ["project", "user"]);
        assert_eq!((a.name.as_str(), a.marketplace.as_str()), ("a", "m1"));
        // b is installed for another project only and no marketplace offers it.
        let avail: Vec<&str> = c.available.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(avail, ["y@m2", "x@m1"]);
    }

    #[test]
    fn elsewhere_sees_only_user_scope() {
        let c = parse(LIST, Path::new("/other")).unwrap();
        assert_eq!(c.installed.len(), 1);
        assert_eq!(c.installed[0].active_scope, "user");
        assert!(c.installed[0].enabled);
        assert_eq!(c.installed[0].mcp_servers, ["srv"]);
    }
}
