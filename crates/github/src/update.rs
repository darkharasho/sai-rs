//! Self-update from GitHub releases. Blocking calls: run them off the UI thread.
//!
//! Each release carries one archive per platform plus `SHA256SUMS`. An update
//! downloads the archive for this platform, checks it against the sums, and
//! swaps the installed copy in place:
//! - AppImage: the file at `$APPIMAGE`
//! - Linux tarball: the running executable
//! - Windows: the running exe (renamed to `.old` first, removed next start)
//! - macOS: the whole `.app` bundle
//!
//! The new version runs after a restart.

use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::Command,
};

use sha2::{Digest, Sha256};

use crate::{UA, agent, err};

pub const REPO: &str = "darkharasho/sai-rs";

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    pub url: String,
    asset_name: String,
    asset_url: String,
    sums_url: String,
}

/// How this copy was installed, which decides what to download and replace.
#[derive(Clone, Debug, PartialEq)]
pub enum Install {
    AppImage(PathBuf),
    Exe(PathBuf),
    MacBundle(PathBuf),
}

pub fn current_install() -> io::Result<Install> {
    let exe = fs::canonicalize(std::env::current_exe()?)?;
    if cfg!(target_os = "linux")
        && let Some(image) = own_appimage(
            &exe,
            std::env::var_os("APPIMAGE"),
            std::env::var_os("APPDIR"),
        )
    {
        return Ok(Install::AppImage(image));
    }
    if cfg!(target_os = "macos") {
        // .../sai-rs.app/Contents/MacOS/sai-rs
        let bundle = exe
            .ancestors()
            .nth(3)
            .filter(|b| b.extension().is_some_and(|e| e == "app"));
        return match bundle {
            Some(b) => Ok(Install::MacBundle(b.to_path_buf())),
            None => Err(err("not running from an .app bundle")),
        };
    }
    Ok(Install::Exe(exe))
}

/// The AppImage this process runs from, if any. `$APPIMAGE` alone isn't
/// proof: it's inherited by everything another AppImage app starts (its
/// terminals, its child processes), and trusting it would overwrite that
/// app. Only count it when the running executable is inside the image's
/// own mount, `$APPDIR`.
fn own_appimage(
    exe: &Path,
    appimage: Option<std::ffi::OsString>,
    appdir: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    let image = PathBuf::from(appimage?);
    let dir = PathBuf::from(appdir?);
    let dir = fs::canonicalize(&dir).unwrap_or(dir);
    // AppImage managers rename files freely (`sairs.appimage`, `Sai_Rs-x86_64…`),
    // so compare letters and digits only.
    let named_like_us = image
        .file_name()
        .map(|n| {
            n.to_string_lossy()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .collect::<String>()
                .to_lowercase()
        })
        .is_some_and(|n| n.contains("sairs"));
    (exe.starts_with(&dir) && named_like_us).then_some(image)
}

/// Suffix of the release asset for this platform and install kind.
fn asset_suffix(install: &Install) -> &'static str {
    match install {
        Install::AppImage(_) => "-x86_64.AppImage",
        Install::MacBundle(_) => "-macos-universal.zip",
        Install::Exe(_) if cfg!(windows) => "-windows-x86_64.zip",
        Install::Exe(_) => "-linux-x86_64.tar.gz",
    }
}

/// `1.2.3` (any `-pre` suffix ignored) as comparable numbers.
fn parse_version(v: &str) -> Vec<u64> {
    v.trim_start_matches('v')
        .split(['-', '+'])
        .next()
        .unwrap_or("")
        .split('.')
        .map(|n| n.parse().unwrap_or(0))
        .collect()
}

pub fn is_newer(candidate: &str, current: &str) -> bool {
    let (mut a, mut b) = (parse_version(candidate), parse_version(current));
    let n = a.len().max(b.len());
    a.resize(n, 0);
    b.resize(n, 0);
    a > b
}

fn pick(json: &serde_json::Value, current: &str, install: &Install) -> Option<Release> {
    let tag = json["tag_name"].as_str()?;
    if json["draft"].as_bool() == Some(true) || json["prerelease"].as_bool() == Some(true) {
        return None;
    }
    let version = tag.trim_start_matches('v').to_string();
    if !is_newer(&version, current) {
        return None;
    }
    let assets = json["assets"].as_array()?;
    let url_of = |pred: &dyn Fn(&str) -> bool| {
        assets.iter().find_map(|a| {
            let name = a["name"].as_str()?;
            let url = a["browser_download_url"].as_str()?;
            pred(name).then(|| (name.to_string(), url.to_string()))
        })
    };
    let suffix = asset_suffix(install);
    let (asset_name, asset_url) = url_of(&|n| n.ends_with(suffix))?;
    let (_, sums_url) = url_of(&|n| n == "SHA256SUMS")?;
    Some(Release {
        version,
        url: json["html_url"].as_str().unwrap_or_default().to_string(),
        asset_name,
        asset_url,
        sums_url,
    })
}

/// The latest release, if it's newer than `current` and has a build for this install.
pub fn check(current: &str) -> io::Result<Option<Release>> {
    let install = current_install()?;
    let mut resp = agent()
        .get(format!(
            "https://api.github.com/repos/{REPO}/releases/latest"
        ))
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", UA)
        .call()
        .map_err(|e| err(e.to_string()))?;
    match resp.status().as_u16() {
        200 => {}
        404 => return Ok(None),
        s => return Err(err(format!("GitHub returned {s}"))),
    }
    let json: serde_json::Value = resp
        .body_mut()
        .read_json()
        .map_err(|e| err(e.to_string()))?;
    Ok(pick(
        &json,
        env_override_version().as_deref().unwrap_or(current),
        &install,
    ))
}

/// `SAI_RS_UPDATE_FROM=0.0.1` pretends to be an older build, for testing.
fn env_override_version() -> Option<String> {
    std::env::var("SAI_RS_UPDATE_FROM")
        .ok()
        .filter(|v| !v.is_empty())
}

fn download(url: &str) -> io::Result<Vec<u8>> {
    let mut resp = agent()
        .get(url)
        .header("User-Agent", UA)
        .call()
        .map_err(|e| err(e.to_string()))?;
    if resp.status().as_u16() != 200 {
        return Err(err(format!(
            "download failed: HTTP {}",
            resp.status().as_u16()
        )));
    }
    let mut buf = Vec::new();
    resp.body_mut()
        .with_config()
        .limit(512 * 1024 * 1024)
        .reader()
        .read_to_end(&mut buf)?;
    Ok(buf)
}

fn expected_sum(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let mut parts = l.split_whitespace();
        let sum = parts.next()?;
        let file = parts.next()?.trim_start_matches('*');
        (file == name).then(|| sum.to_lowercase())
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn run(cmd: &mut Command) -> io::Result<()> {
    let out = cmd.output()?;
    if out.status.success() {
        Ok(())
    } else {
        Err(err(format!(
            "{:?} failed: {}",
            cmd.get_program(),
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

/// Find `name` anywhere under `dir`.
fn find(dir: &Path, name: &str) -> Option<PathBuf> {
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let p = entry.path();
        if p.file_name().is_some_and(|n| n == name) {
            return Some(p);
        }
        if p.is_dir()
            && let Some(found) = find(&p, name)
        {
            return Some(found);
        }
    }
    None
}

/// Write `src` to `dest` via a sibling temp file and an atomic rename.
#[cfg(unix)]
fn replace_file(src: &Path, dest: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = dest.with_extension("update-new");
    fs::copy(src, &tmp)?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
    fs::rename(&tmp, dest).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// Download, verify and install `release`. Returns the program to start for
/// the new version.
pub fn install(release: &Release) -> io::Result<PathBuf> {
    let install = current_install()?;
    let work = std::env::temp_dir().join(format!("sai-rs-update-{}", release.version));
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work)?;

    let sums = String::from_utf8_lossy(&download(&release.sums_url)?).into_owned();
    let want = expected_sum(&sums, &release.asset_name)
        .ok_or_else(|| err(format!("{} is missing from SHA256SUMS", release.asset_name)))?;
    let bytes = download(&release.asset_url)?;
    let got = hex(&Sha256::digest(&bytes));
    if got != want {
        return Err(err("checksum mismatch; update discarded"));
    }
    let archive = work.join(&release.asset_name);
    fs::write(&archive, &bytes)?;

    let result = apply(&install, &archive, &work);
    let _ = fs::remove_dir_all(&work);
    result
}

fn apply(install: &Install, archive: &Path, work: &Path) -> io::Result<PathBuf> {
    match install {
        #[cfg(unix)]
        Install::AppImage(target) => {
            replace_file(archive, target)?;
            Ok(target.clone())
        }
        #[cfg(target_os = "macos")]
        Install::MacBundle(bundle) => {
            let out = work.join("x");
            run(Command::new("ditto")
                .arg("-x")
                .arg("-k")
                .arg(archive)
                .arg(&out))?;
            let new = find(&out, "sai-rs.app").ok_or_else(|| err("no sai-rs.app in the update"))?;
            let old = bundle.with_extension("app.old");
            let _ = fs::remove_dir_all(&old);
            fs::rename(bundle, &old)?;
            if let Err(e) = fs::rename(&new, bundle)
                .or_else(|_| run(Command::new("ditto").arg(&new).arg(bundle)))
            {
                let _ = fs::rename(&old, bundle);
                return Err(e);
            }
            let _ = fs::remove_dir_all(&old);
            Ok(bundle.join("Contents/MacOS/sai-rs"))
        }
        #[cfg(windows)]
        Install::Exe(exe) => {
            let out = work.join("x");
            fs::create_dir_all(&out)?;
            // Windows 10+ ships bsdtar, which reads zip. Name it by path: a
            // GNU tar earlier on PATH (Git for Windows) can't.
            let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
            let mut tar = Command::new(Path::new(&root).join("System32").join("tar.exe"));
            sai_host::no_window(&mut tar);
            run(tar
                .arg("-xf")
                .arg(archive)
                .arg("-C")
                .arg(&out))?;
            let new = find(&out, "sai-rs.exe").ok_or_else(|| err("no sai-rs.exe in the update"))?;
            // A running exe can be renamed but not overwritten.
            let old = exe.with_extension("exe.old");
            let _ = fs::remove_file(&old);
            fs::rename(exe, &old)?;
            if let Err(e) = fs::copy(&new, exe) {
                let _ = fs::rename(&old, exe);
                return Err(e);
            }
            Ok(exe.clone())
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        Install::Exe(exe) => {
            // Inside an AppImage mount we couldn't match to its image file:
            // the mount is read-only, and replacing it would do nothing.
            if exe.to_string_lossy().contains("/.mount_") {
                return Err(err(
                    "can't find the AppImage file this copy runs from; download the new version from the release page",
                ));
            }
            let out = work.join("x");
            fs::create_dir_all(&out)?;
            run(Command::new("tar")
                .arg("-xzf")
                .arg(archive)
                .arg("-C")
                .arg(&out))?;
            let new = find(&out, "sai-rs")
                .filter(|p| p.is_file())
                .ok_or_else(|| err("no sai-rs in the update"))?;
            replace_file(&new, exe).map_err(|e| {
                if e.kind() == io::ErrorKind::PermissionDenied {
                    err(format!(
                        "can't write {}; update it with your package manager",
                        exe.display()
                    ))
                } else {
                    e
                }
            })?;
            Ok(exe.clone())
        }
        #[allow(unreachable_patterns)]
        _ => Err(err("self-update isn't supported for this install")),
    }
}

/// Remove what a previous Windows update left behind.
pub fn cleanup() {
    if cfg!(windows)
        && let Ok(exe) = std::env::current_exe()
    {
        let _ = fs::remove_file(exe.with_extension("exe.old"));
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn inherited_appimage_is_not_ours() {
        use super::own_appimage;
        use std::path::Path;
        let some = |s: &str| Some(std::ffi::OsString::from(s));
        // Started from another AppImage app's terminal: exe is outside its mount.
        assert_eq!(
            own_appimage(
                Path::new("/opt/sai-rs/sai-rs"),
                some("/home/u/AppImages/sai.appimage"),
                some("/tmp/.mount_saiX")
            ),
            None
        );
        // Our own AppImage: exe inside the mount.
        assert_eq!(
            own_appimage(
                Path::new("/tmp/.mount_saiRsY/usr/bin/sai-rs"),
                some("/home/u/sai-rs-0.1.0-x86_64.AppImage"),
                some("/tmp/.mount_saiRsY")
            ),
            Some("/home/u/sai-rs-0.1.0-x86_64.AppImage".into())
        );
        // Renamed by an AppImage manager.
        assert_eq!(
            own_appimage(
                Path::new("/tmp/.mount_sairsZ/usr/bin/sai-rs"),
                some("/home/u/AppImages/sairs.appimage"),
                some("/tmp/.mount_sairsZ")
            ),
            Some("/home/u/AppImages/sairs.appimage".into())
        );
        // Inside a mount, but the image is some other app: refuse.
        assert_eq!(
            own_appimage(
                Path::new("/tmp/.m/usr/bin/sai-rs"),
                some("/home/u/other.AppImage"),
                some("/tmp/.m")
            ),
            None
        );
        assert_eq!(own_appimage(Path::new("/x/sai-rs"), None, None), None);
    }

    use super::*;

    #[test]
    fn versions_compare() {
        assert!(is_newer("0.2.0", "0.1.9"));
        assert!(is_newer("v1.0.0", "0.9"));
        assert!(is_newer("0.1.1", "0.1"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.1.0-beta", "0.1.0"));
        assert!(!is_newer("0.0.9", "0.1.0"));
    }

    #[test]
    fn sums_parse() {
        let sums =
            "abc123  sai-rs-0.2.0-x86_64.AppImage\nDEF456 *sai-rs-0.2.0-windows-x86_64.zip\n";
        assert_eq!(
            expected_sum(sums, "sai-rs-0.2.0-x86_64.AppImage").as_deref(),
            Some("abc123")
        );
        assert_eq!(
            expected_sum(sums, "sai-rs-0.2.0-windows-x86_64.zip").as_deref(),
            Some("def456")
        );
        assert_eq!(expected_sum(sums, "nope"), None);
    }

    #[test]
    fn picks_platform_asset() {
        let json = serde_json::json!({
            "tag_name": "v0.2.0",
            "html_url": "https://github.com/darkharasho/sai-rs/releases/tag/v0.2.0",
            "assets": [
                {"name": "sai-rs-0.2.0-x86_64.AppImage", "browser_download_url": "https://x/a"},
                {"name": "sai-rs-0.2.0-linux-x86_64.tar.gz", "browser_download_url": "https://x/t"},
                {"name": "sai-rs-0.2.0-windows-x86_64.zip", "browser_download_url": "https://x/w"},
                {"name": "sai-rs-0.2.0-macos-universal.zip", "browser_download_url": "https://x/m"},
                {"name": "SHA256SUMS", "browser_download_url": "https://x/s"}
            ]
        });
        let r = pick(&json, "0.1.0", &Install::AppImage("/x".into())).unwrap();
        assert_eq!(r.asset_url, "https://x/a");
        assert_eq!(r.sums_url, "https://x/s");
        let r = pick(&json, "0.1.0", &Install::MacBundle("/x".into())).unwrap();
        assert_eq!(r.asset_url, "https://x/m");
        assert!(pick(&json, "0.2.0", &Install::AppImage("/x".into())).is_none());
    }
}
