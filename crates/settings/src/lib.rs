//! User settings: `~/.config/sai-rs/settings.toml` (or the platform's config dir).
//!
//! Every field has a default, so a missing or partial file is fine. Unknown
//! keys are ignored so older builds can read newer files. Parse errors are
//! reported, and the previous (or default) settings stay in effect.

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use serde::{Deserialize, Serialize};

pub const APP_DIR: &str = "sai-rs";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub ui: Ui,
    pub editor: Editor,
    pub layout: Layout,
    pub webview: Webview,
    pub chat: Chat,
    pub update: Update,
    pub git: Git,
    pub link: Link,
    /// Extra key bindings, applied after the defaults so they win.
    pub keymap: Vec<KeymapEntry>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Update {
    /// Look for a new release on start and every few hours.
    pub check: bool,
    /// Install new releases and restart into them while nobody is using
    /// sai-rs and nothing is running. For computers left on their own.
    pub auto: bool,
}

impl Default for Update {
    fn default() -> Self {
        Self {
            check: true,
            auto: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Link {
    /// Serve chats to paired devices (sai link). Off until the first
    /// pairing, which turns it on.
    pub enabled: bool,
    /// How paired devices see this computer. Empty means its hostname
    /// (see [`Link::display_name`]).
    pub name: String,
    /// Where repositories cloned for other computers' agents go (swarm).
    /// Empty means `~/sai-projects` (see [`Link::clone_root`]).
    pub clone_dir: String,
}

impl Link {
    /// The folder fresh clones for agents on other computers go in: the
    /// setting (`~` expanded), else `~/sai-projects`.
    pub fn clone_root(&self) -> std::path::PathBuf {
        let home = dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."));
        let dir = self.clone_dir.as_str();
        if dir.is_empty() {
            home.join("sai-projects")
        } else if dir == "~" {
            home
        } else if let Some(rest) = dir.strip_prefix("~/").or_else(|| dir.strip_prefix("~\\")) {
            home.join(rest)
        } else {
            std::path::PathBuf::from(dir)
        }
    }

    /// The name devices see: `name`, or this computer's hostname. Looked up
    /// only when asked (on macOS that runs `scutil`), never at startup.
    pub fn display_name(&self) -> String {
        if self.name.is_empty() {
            hostname()
        } else {
            self.name.clone()
        }
    }
}

/// This computer's name, or `sai-rs` when it can't be found.
pub fn hostname() -> String {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        let env = ["COMPUTERNAME", "HOSTNAME"]
            .iter()
            .filter_map(|k| std::env::var(k).ok());
        let files = ["/etc/hostname", "/proc/sys/kernel/hostname"]
            .iter()
            .filter_map(|f| fs::read_to_string(f).ok());
        #[cfg(target_os = "macos")]
        let mac = std::process::Command::new("scutil")
            .args(["--get", "ComputerName"])
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok());
        #[cfg(not(target_os = "macos"))]
        let mac: Option<String> = None;
        env.chain(mac)
            .chain(files)
            .map(|s| s.trim().to_string())
            .find(|s| !s.is_empty())
            .unwrap_or_else(|| "sai-rs".into())
    })
    .clone()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Git {
    /// The Claude model that writes commit messages.
    pub commit_model: String,
}

impl Default for Git {
    fn default() -> Self {
        Self {
            commit_model: "haiku".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ui {
    /// UI text size in px; every label, list, body and title scales from it.
    pub font_size: f32,
    /// Draw sai-rs's own title bar. Off uses the system's. Needs a restart.
    pub custom_titlebar: bool,
    /// "dark" | "light" | "system" (follows the OS appearance).
    pub theme: String,
    /// Keep running with an icon in the system tray when the last window
    /// closes (chats keep working; the icon brings the windows back).
    pub tray: bool,
    /// Start sai-rs when the user logs in (in the tray when `tray` is on).
    pub launch_at_login: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Editor {
    pub font_size: f32,
    pub line_height: f32,
    pub tab_size: u8,
    /// Font family; empty uses the bundled mono font.
    pub font_family: String,
    /// Wrap long lines in files that haven't toggled it themselves.
    pub soft_wrap: bool,
    pub line_numbers: bool,
    pub highlight_current_line: bool,
    /// Blame for the cursor line, in files that haven't toggled it.
    pub inline_blame: bool,
    /// Column of a vertical guide line; 0 = none.
    pub ruler: u16,
    /// "none" | "trailing" | "all".
    pub show_whitespace: String,
    /// Keep the line's indent on Enter (and indent after `{ ( [ :`).
    pub auto_indent: bool,
    /// Indent with spaces (tab_size of them) instead of a tab.
    pub insert_spaces: bool,
    /// Follow a file's own indentation: tab-indented files indent with tabs.
    pub detect_indentation: bool,
    pub trim_trailing_whitespace: bool,
    pub insert_final_newline: bool,
    /// Save files a second after the last edit.
    pub auto_save: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Layout {
    pub sidebar_visible: bool,
    pub sidebar_width: f32,
    /// Share of the space right of the sidebar given to chat (0.2–0.8).
    pub chat_share: f32,
    /// Whether the editor/terminal pane right of chat is open.
    pub right_visible: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WebviewBackend {
    /// Native Wayland where available; web panes open in the browser there.
    Auto,
    /// Run under X11/XWayland on Linux so web panes embed.
    X11,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Webview {
    pub backend: WebviewBackend,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Chat {
    /// `claude`, `codex` or `antigravity`.
    pub provider: String,
    /// `ask` (default), `auto-edits` (edits in the project don't ask) or
    /// `bypass` (never ask, full access).
    pub approvals: String,
    /// Model per provider; empty means the CLI's default.
    pub claude_model: String,
    pub codex_model: String,
    pub antigravity_model: String,
    /// Extra args passed to the provider CLI.
    /// Name new chats with a short summary (one Claude Haiku call) instead
    /// of their first line.
    pub auto_title: bool,
    /// Archive chats untouched for this many days; 0 never does.
    pub auto_archive_days: u16,
    /// Ask the agent for a lead line and short `##` sections. Read when a
    /// session starts, so it affects new sessions only.
    pub style_hint: bool,
    /// Run each chat in its own git worktree.
    pub worktrees: bool,
    /// What Enter does while the agent is working: `queue` (send after the
    /// turn), `inject` (the agent takes it in at its next step, without
    /// stopping; queues where the provider can't) or `interrupt` (stop the
    /// turn and send now). Ctrl/Cmd+Enter interrupts, or injects when this
    /// is `interrupt`.
    pub send_while_busy: String,
    /// Desktop notifications when a turn ends, a chat needs you or the
    /// agent asks for one: `off`, `unfocused` (only while the window isn't
    /// focused) or `always`.
    pub notifications: String,
    /// Show background tasks in one line that cycles through them, and jobs
    /// on other computers in another.
    pub marquee_background_tasks: bool,
    /// Chats still working when sai-rs quits, restarts into an update or
    /// crashes pick up where they left off when it starts again.
    pub resume_after_restart: bool,
    /// How agents are told about paired computers they can hand work to
    /// (swarm): `prefer` (peers do subagent-sized work by default),
    /// `suggest` (the agent decides) or `off`.
    pub swarm: String,
    pub claude_args: Vec<String>,
    pub codex_args: Vec<String>,
    pub antigravity_args: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KeymapEntry {
    /// e.g. `ctrl-shift-p`, `secondary-k secondary-s` (secondary = cmd on macOS, ctrl elsewhere).
    pub keys: String,
    /// Action name as shown in the command palette's id column, e.g. `workspace::ToggleSidebar`.
    /// An empty string unbinds the keys.
    pub action: String,
    /// Optional key context, e.g. `Editor`.
    #[serde(default)]
    pub context: Option<String>,
}

impl Default for Ui {
    fn default() -> Self {
        Self {
            font_size: 13.,
            custom_titlebar: true,
            theme: "dark".into(),
            tray: false,
            launch_at_login: false,
        }
    }
}

impl Default for Editor {
    fn default() -> Self {
        Self {
            font_size: 12.5,
            line_height: 20.,
            tab_size: 4,
            font_family: String::new(),
            soft_wrap: false,
            line_numbers: true,
            highlight_current_line: true,
            inline_blame: true,
            ruler: 0,
            show_whitespace: "none".into(),
            auto_indent: true,
            insert_spaces: true,
            detect_indentation: true,
            trim_trailing_whitespace: false,
            insert_final_newline: false,
            auto_save: false,
        }
    }
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            sidebar_visible: true,
            sidebar_width: 220.,
            chat_share: 0.5,
            right_visible: true,
        }
    }
}

impl Default for Webview {
    fn default() -> Self {
        Self {
            backend: WebviewBackend::Auto,
        }
    }
}

impl Default for Chat {
    fn default() -> Self {
        Self {
            provider: "claude".into(),
            approvals: "ask".into(),
            claude_model: String::new(),
            codex_model: String::new(),
            antigravity_model: String::new(),
            auto_title: true,
            auto_archive_days: 0,
            style_hint: true,
            worktrees: true,
            send_while_busy: "inject".into(),
            notifications: "unfocused".into(),
            marquee_background_tasks: false,
            resume_after_restart: true,
            swarm: "prefer".into(),
            claude_args: Vec::new(),
            codex_args: Vec::new(),
            antigravity_args: Vec::new(),
        }
    }
}

impl Settings {
    /// Parse settings, then clamp values into sane ranges.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut s: Settings = toml::from_str(text).map_err(|e| e.to_string())?;
        s.sanitize();
        Ok(s)
    }

    fn sanitize(&mut self) {
        self.ui.font_size = self.ui.font_size.clamp(8., 32.);
        self.editor.font_size = self.editor.font_size.clamp(8., 48.);
        self.editor.line_height = self.editor.line_height.clamp(self.editor.font_size, 96.);
        self.editor.tab_size = self.editor.tab_size.clamp(1, 16);
        self.editor.ruler = self.editor.ruler.min(400);
        self.chat.auto_archive_days = self.chat.auto_archive_days.min(365);
        self.editor.font_family = self.editor.font_family.trim().to_string();
        if !["dark", "light", "system"].contains(&self.ui.theme.as_str()) {
            self.ui.theme = "dark".into();
        }
        if !["queue", "inject", "interrupt"].contains(&self.chat.send_while_busy.as_str()) {
            self.chat.send_while_busy = "inject".into();
        }
        if !["off", "unfocused", "always"].contains(&self.chat.notifications.as_str()) {
            self.chat.notifications = "unfocused".into();
        }
        if !["none", "trailing", "all"].contains(&self.editor.show_whitespace.as_str()) {
            self.editor.show_whitespace = "none".into();
        }
        self.layout.sidebar_width = self.layout.sidebar_width.clamp(120., 800.);
        self.layout.chat_share = self.layout.chat_share.clamp(0.2, 0.8);
        self.git.commit_model = self.git.commit_model.trim().to_string();
        if self.git.commit_model.is_empty() {
            self.git.commit_model = Git::default().commit_model;
        }
        self.link.name = self.link.name.trim().to_string();
        self.link.clone_dir = self.link.clone_dir.trim().to_string();
    }
}

/// `<config dir>/sai-rs`, e.g. `~/.config/sai-rs` on Linux.
pub fn config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(APP_DIR)
}

/// `<data dir>/sai-rs`, for chat logs and other state that isn't settings.
pub fn data_dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(APP_DIR)
}

/// `<local data dir>/sai-rs`, for bulky machine-local state (never synced
/// with a Windows roaming profile). Same as [`data_dir`] on Linux.
pub fn data_local_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(APP_DIR)
}

pub fn settings_path() -> PathBuf {
    config_dir().join("settings.toml")
}

/// Commented starter file written the first time settings are opened.
pub const TEMPLATE: &str = r#"# sai-rs settings. Every key is optional; delete what you don't change.
# Saved changes apply right away.

[ui]
font_size = 13        # UI text size; labels and titles scale from it
custom_titlebar = true  # false = the system title bar (restart to apply)
theme = "dark"        # dark | light | system (follows the OS)
tray = false          # keep running in the system tray when the last window closes
launch_at_login = false  # start sai-rs when you log in (in the tray when tray = true)

[editor]
font_size = 12.5
line_height = 20
tab_size = 4
font_family = ""          # empty = bundled Lilex
soft_wrap = false         # per file: alt-z
line_numbers = true
highlight_current_line = true
inline_blame = true
ruler = 0                 # column of a guide line, 0 = none
show_whitespace = "none"  # none | trailing | all
auto_indent = true
insert_spaces = true      # false = indent with tabs
detect_indentation = true # tab-indented files keep tabs
trim_trailing_whitespace = false  # on save
insert_final_newline = false      # on save
auto_save = false         # save a second after the last edit

[layout]
sidebar_visible = true
sidebar_width = 220
chat_share = 0.5      # share of the main area given to chat (0.2-0.8)
right_visible = true  # editor/terminal pane right of chat (toggle: ctrl/cmd-j)

[webview]
# "auto": native Wayland, web panes open in the browser there.
# "x11":  run under XWayland on Linux so web panes embed. Needs a restart.
backend = "auto"

[chat]
provider = "claude"   # claude | codex | antigravity
approvals = "ask"     # ask | auto-edits | bypass
claude_model = ""     # empty = the CLI's default
codex_model = ""
antigravity_model = ""
auto_title = true     # name chats with a short summary (one Claude Haiku call)
auto_archive_days = 0 # archive chats untouched for this many days, 0 = never
style_hint = true     # ask the agent for a lead line and short ## sections
worktrees = true     # run each chat in its own git worktree
send_while_busy = "inject"  # queue | inject | interrupt: Enter while the agent works (inject = it reads the message at its next step without stopping; queues where the provider can't). ctrl/cmd-enter interrupts, or injects when this is interrupt
notifications = "unfocused"  # off | unfocused | always: desktop notifications when a turn ends or a chat needs you
marquee_background_tasks = false  # show background tasks, and jobs on other computers, in one line each that cycles through them
resume_after_restart = true  # chats still working when sai-rs quits, updates or crashes continue when it starts again
swarm = "prefer"     # prefer | suggest | off: how agents are told about your paired computers (prefer = they take subagent-sized work)

[update]
check = true          # look for new releases on start and every 6 hours
auto = false          # install them and restart when idle: nothing running, nobody here for 10 minutes

[git]
commit_model = "haiku"  # the Claude model that writes commit messages

[link]
enabled = false  # serve chats to paired phones and computers (sai link); pairing turns it on
name = ""        # how paired devices see this computer; empty = its hostname
clone_dir = ""   # where repos cloned for other computers' agents go; empty = ~/sai-projects

# Extra key bindings. "secondary" means cmd on macOS and ctrl elsewhere.
# The command palette shows every action's id.
# [[keymap]]
# keys = "secondary-shift-e"
# action = "workspace::ToggleSidebar"
"#;

/// Loaded settings plus what's needed to notice the file changing.
pub struct SettingsFile {
    pub path: PathBuf,
    pub settings: Settings,
    pub error: Option<String>,
    modified: Option<SystemTime>,
}

impl SettingsFile {
    pub fn load_default() -> Self {
        Self::load(settings_path())
    }

    pub fn load(path: PathBuf) -> Self {
        let mut this = Self {
            path,
            settings: Settings::default(),
            error: None,
            modified: None,
        };
        this.reload();
        this
    }

    fn mtime(path: &Path) -> Option<SystemTime> {
        fs::metadata(path).and_then(|m| m.modified()).ok()
    }

    /// Re-read the file. On a parse error the previous settings are kept.
    pub fn reload(&mut self) {
        self.modified = Self::mtime(&self.path);
        match fs::read_to_string(&self.path) {
            Ok(text) => match Settings::parse(&text) {
                Ok(s) => {
                    self.settings = s;
                    self.error = None;
                    self.migrate(&text);
                }
                Err(e) => self.error = Some(e),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.settings = Settings::default();
                self.error = None;
            }
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    /// Rewrite settings the app wrote for an older version, then re-read.
    /// Failure to write is harmless: the next load tries again.
    fn migrate(&mut self, text: &str) {
        let Some(new) = migrate_template_font_size(text) else {
            return;
        };
        if write_atomic(&self.path, new.as_bytes()).is_ok()
            && let Ok(s) = Settings::parse(&new)
        {
            self.settings = s;
            self.modified = Self::mtime(&self.path);
        }
    }

    /// Whether the file's mtime differs from when it was last read.
    pub fn changed_on_disk(&self) -> bool {
        Self::mtime(&self.path) != self.modified
    }

    /// Set `[section] key = value` in the file, keeping its comments and
    /// layout, then reload.
    pub fn set_string(&mut self, section: &str, key: &str, value: &str) -> io::Result<()> {
        self.set(section, key, SettingValue::Str(value.into()))
    }

    /// Set one typed value in the file, keeping its comments, layout and
    /// unknown keys, then reload. A file that doesn't parse is left alone.
    pub fn set(&mut self, section: &str, key: &str, value: SettingValue) -> io::Result<()> {
        self.ensure_exists()?;
        let text = fs::read_to_string(&self.path)?;
        let text = set_in(&text, section, key, &value)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        write_atomic(&self.path, text.as_bytes())?;
        self.reload();
        Ok(())
    }

    /// Create the file from [`TEMPLATE`] if it doesn't exist yet.
    pub fn ensure_exists(&self) -> io::Result<()> {
        if self.path.exists() {
            return Ok(());
        }
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        write_atomic(&self.path, TEMPLATE.as_bytes())
    }
}

/// A value written by [`SettingsFile::set`].
#[derive(Clone, Debug, PartialEq)]
pub enum SettingValue {
    Str(String),
    Bool(bool),
    Float(f64),
    Int(i64),
    List(Vec<String>),
}

impl SettingValue {
    fn to_toml(&self) -> toml_edit::Value {
        match self {
            Self::Str(s) => s.as_str().into(),
            Self::Bool(b) => (*b).into(),
            Self::Float(f) => (*f).into(),
            Self::Int(i) => (*i).into(),
            Self::List(l) => l
                .iter()
                .map(String::as_str)
                .collect::<toml_edit::Array>()
                .into(),
        }
    }
}

/// The comment older templates wrote after `[ui] font_size = 13.5`.
const OLD_FONT_SIZE_COMMENT: &str = "# chat prose, px";

/// Older templates wrote `font_size = 13.5      # chat prose, px`. If that
/// line is still untouched, return the text with the new default (13) and
/// comment; `None` for anything the user changed.
pub fn migrate_template_font_size(text: &str) -> Option<String> {
    let mut doc: toml_edit::DocumentMut = text.parse().ok()?;
    let v = doc
        .get_mut("ui")?
        .as_table_like_mut()?
        .get_mut("font_size")?
        .as_value_mut()?;
    let untouched = v.as_float() == Some(13.5)
        && v.decor().suffix().and_then(|s| s.as_str()).map(str::trim)
            == Some(OLD_FONT_SIZE_COMMENT);
    if !untouched {
        return None;
    }
    let mut new = toml_edit::Value::from(13);
    new.decor_mut().set_prefix(" ");
    new.decor_mut()
        .set_suffix("        # UI text size; labels and titles scale from it");
    *v = new;
    Some(doc.to_string())
}

/// Set `[section] key = value` in `text`, keeping comments and layout.
pub fn set_in(
    text: &str,
    section: &str,
    key: &str,
    value: &SettingValue,
) -> Result<String, String> {
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e| format!("{e}"))?;
    let table = doc
        .entry(section)
        .or_insert_with(toml_edit::table)
        .as_table_like_mut()
        .ok_or_else(|| format!("[{section}] isn't a table"))?;
    match table.get_mut(key).and_then(|i| i.as_value_mut()) {
        // Keep the comment after the value.
        Some(v) => {
            let decor = v.decor().clone();
            *v = value.to_toml();
            *v.decor_mut() = decor;
        }
        None => {
            table.insert(key, toml_edit::Item::Value(value.to_toml()));
        }
    }
    Ok(doc.to_string())
}

/// Write via a temp file in the same directory and rename, so a crash never
/// leaves a half-written file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_atomic_mode(path, bytes, 0o666)
}

/// [`write_atomic`] for secrets: on Unix the file is readable only by the
/// user from the moment it's created, not just after the rename.
pub fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_atomic_mode(path, bytes, 0o600)
}

/// `mode` is the Unix permission bits the temp file is created with (less
/// the umask); ignored elsewhere.
fn write_atomic_mode(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    use std::io::Write;
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".{}.tmp-{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        std::process::id()
    ));
    // A leftover from a crashed run: start fresh so `mode` applies.
    let _ = fs::remove_file(&tmp);
    let result = (|| {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, mode);
        #[cfg(not(unix))]
        let _ = mode;
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        rename_retrying(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// `fs::rename`, retried once on Windows, where a virus scanner or the
/// search indexer briefly holding the target makes it fail.
fn rename_retrying(from: &Path, to: &Path) -> io::Result<()> {
    match fs::rename(from, to) {
        Err(_) if cfg!(windows) => {
            std::thread::sleep(std::time::Duration::from_millis(100));
            fs::rename(from, to)
        }
        r => r,
    }
}

#[cfg(test)]
mod write_tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("sai-settings-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn write_atomic_replaces() {
        let d = scratch("atomic");
        let p = d.join("a.txt");
        write_atomic(&p, b"one").unwrap();
        write_atomic(&p, b"two").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"two");
        assert_eq!(
            fs::read_dir(&d).unwrap().count(),
            1,
            "temp file left behind"
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn write_private_is_never_group_or_world_readable() {
        use std::os::unix::fs::PermissionsExt;
        let d = scratch("private");
        let p = d.join("token.json");
        // An existing readable file, and a stale temp file from a crash.
        fs::write(&p, b"old").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o644)).unwrap();
        let stale = d.join(format!(".token.json.tmp-{}", std::process::id()));
        fs::write(&stale, b"stale").unwrap();
        fs::set_permissions(&stale, fs::Permissions::from_mode(0o644)).unwrap();
        write_private(&p, b"secret").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"secret");
        assert_eq!(
            fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(!stale.exists());
        let _ = fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod set_tests {
    #[test]
    fn set_keeps_comments() {
        let t = "# top\n[chat]\napprovals = \"ask\"     # ask | bypass\nx = 1\n";
        let out = super::set_in(
            t,
            "chat",
            "approvals",
            &super::SettingValue::Str("bypass".into()),
        )
        .unwrap();
        assert_eq!(
            out,
            "# top\n[chat]\napprovals = \"bypass\"     # ask | bypass\nx = 1\n"
        );
        let out = super::set_in(
            "",
            "chat",
            "approvals",
            &super::SettingValue::Str("bypass".into()),
        )
        .unwrap();
        assert!(out.contains("[chat]") && out.contains("approvals = \"bypass\""));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_defaults_to_dark_and_rejects_unknown() {
        assert_eq!(Settings::default().ui.theme, "dark");
        let s = Settings::parse("[ui]\ntheme = \"light\"\n").unwrap();
        assert_eq!(s.ui.theme, "light");
        let s = Settings::parse("[ui]\ntheme = \"solarized\"\n").unwrap();
        assert_eq!(s.ui.theme, "dark");
    }

    #[test]
    fn template_parses_to_defaults() {
        assert_eq!(Settings::parse(TEMPLATE).unwrap(), Settings::default());
    }

    #[test]
    fn link_is_off_and_named_after_the_host() {
        let s = Settings::default();
        assert!(!s.link.enabled);
        // Not looked up until someone asks.
        assert_eq!(s.link.name, "");
        assert_eq!(s.link.display_name(), hostname());
        assert!(!s.link.display_name().is_empty());
        let s = Settings::parse("[link]\nenabled = true\nname = \"  desk  \"\n").unwrap();
        assert!(s.link.enabled);
        assert_eq!(s.link.name, "desk");
        assert_eq!(s.link.display_name(), "desk");
        let s = Settings::parse("[link]\nname = \"\"\n").unwrap();
        assert_eq!(s.link.display_name(), hostname());
        let home = dirs::home_dir().unwrap();
        assert_eq!(s.link.clone_root(), home.join("sai-projects"));
        let s = Settings::parse("[link]\nclone_dir = \" ~/src \"\n").unwrap();
        assert_eq!(s.link.clone_root(), home.join("src"));
    }

    #[test]
    fn style_hint_default_on() {
        assert!(Chat::default().style_hint);
        let s = Settings::parse("[chat]\nstyle_hint = false\n").unwrap();
        assert!(!s.chat.style_hint);
        assert!(Settings::parse(TEMPLATE).unwrap().chat.style_hint);
    }

    #[test]
    fn worktrees_default_on() {
        assert!(Chat::default().worktrees);
        let s = Settings::parse("[chat]\nprovider = \"codex\"\n").unwrap();
        assert!(s.chat.worktrees);
        let s = Settings::parse("[chat]\nworktrees = false\n").unwrap();
        assert!(!s.chat.worktrees);
    }

    #[test]
    fn notifications_default_to_unfocused() {
        assert_eq!(Chat::default().notifications, "unfocused");
        let s = Settings::parse("[chat]\nnotifications = \"always\"\n").unwrap();
        assert_eq!(s.chat.notifications, "always");
        let s = Settings::parse("[chat]\nnotifications = \"loud\"\n").unwrap();
        assert_eq!(s.chat.notifications, "unfocused");
    }

    #[test]
    fn send_while_busy_is_queue_inject_or_interrupt() {
        assert_eq!(Chat::default().send_while_busy, "inject");
        for v in ["queue", "inject", "interrupt"] {
            let s = Settings::parse(&format!("[chat]\nsend_while_busy = \"{v}\"\n")).unwrap();
            assert_eq!(s.chat.send_while_busy, v);
        }
        let s = Settings::parse("[chat]\nsend_while_busy = \"steer\"\n").unwrap();
        assert_eq!(s.chat.send_while_busy, "inject");
    }

    #[test]
    fn partial_file_keeps_other_defaults() {
        let s = Settings::parse("[editor]\nfont_size = 15\n").unwrap();
        assert_eq!(s.editor.font_size, 15.);
        assert_eq!(s.editor.tab_size, 4);
        assert_eq!(s.layout, Layout::default());
    }

    #[test]
    fn values_are_clamped_and_unknown_keys_ignored() {
        let s = Settings::parse("future_thing = 1\n[layout]\nchat_share = 3\nsidebar_width = 5\n")
            .unwrap();
        assert_eq!(s.layout.chat_share, 0.8);
        assert_eq!(s.layout.sidebar_width, 120.);
    }

    #[test]
    fn keymap_and_backend() {
        let s = Settings::parse(
            "[webview]\nbackend = \"x11\"\n[[keymap]]\nkeys = \"ctrl-e\"\naction = \"a::B\"\n",
        )
        .unwrap();
        assert_eq!(s.webview.backend, WebviewBackend::X11);
        assert_eq!(s.keymap[0].action, "a::B");
        assert_eq!(s.keymap[0].context, None);
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sai-settings-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn set_bool_float_list_keep_comments_and_keymap() {
        let text = "[ui]\nfont_size = 13.5 # prose\n\n[[keymap]]\nkeys = \"ctrl-k\"\naction = \"x\"\n\n[extra]\nfoo = 1\n";
        let t = set_in(text, "ui", "font_size", &SettingValue::Float(15.0)).unwrap();
        let t = set_in(&t, "ui", "custom_titlebar", &SettingValue::Bool(false)).unwrap();
        let t = set_in(
            &t,
            "chat",
            "claude_args",
            &SettingValue::List(vec!["--a".into(), "b".into()]),
        )
        .unwrap();
        let t = set_in(&t, "editor", "tab_size", &SettingValue::Int(2)).unwrap();
        assert!(t.contains("# prose"));
        assert!(t.contains("[extra]") && t.contains("foo = 1"));
        let s = Settings::parse(&t).unwrap();
        assert_eq!(s.ui.font_size, 15.0);
        assert!(!s.ui.custom_titlebar);
        assert_eq!(s.chat.claude_args, vec!["--a", "b"]);
        assert_eq!(s.editor.tab_size, 2);
        assert_eq!(s.keymap.len(), 1);
    }

    #[test]
    fn set_creates_file_from_template() {
        let dir = scratch("create");
        let mut f = SettingsFile::load(dir.join("settings.toml"));
        f.set("editor", "tab_size", SettingValue::Int(2)).unwrap();
        assert_eq!(f.settings.editor.tab_size, 2);
        assert!(
            fs::read_to_string(&f.path)
                .unwrap()
                .starts_with("# sai-rs settings.")
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn set_on_unparseable_file_errors_and_leaves_file() {
        let dir = scratch("broken");
        let path = dir.join("settings.toml");
        fs::write(&path, "[ui\nbroken").unwrap();
        let mut f = SettingsFile::load(path.clone());
        assert!(f.set("ui", "font_size", SettingValue::Float(14.0)).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "[ui\nbroken");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bad_file_keeps_previous_settings() {
        let dir = std::env::temp_dir().join(format!("sai-settings-test-{}", std::process::id()));
        let path = dir.join("settings.toml");
        write_atomic(&path, b"[editor]\nfont_size = 20\n").unwrap();
        let mut f = SettingsFile::load(path.clone());
        assert_eq!(f.settings.editor.font_size, 20.);
        write_atomic(&path, b"[editor\n").unwrap();
        f.reload();
        assert!(f.error.is_some());
        assert_eq!(f.settings.editor.font_size, 20.);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn default_ui_font_size_is_13() {
        assert_eq!(Settings::default().ui.font_size, 13.);
    }

    #[test]
    fn mono_size_key_is_ignored() {
        assert!(Settings::parse("[ui]\nmono_size = 14\n").is_ok());
    }

    #[test]
    fn migrates_untouched_template_value() {
        let old = "[ui]\nfont_size = 13.5      # chat prose, px\n";
        let new = migrate_template_font_size(old).unwrap();
        assert_eq!(Settings::parse(&new).unwrap().ui.font_size, 13.);
        assert!(new.contains("# UI text size; labels and titles scale from it"));
    }

    #[test]
    fn leaves_user_values_alone() {
        assert_eq!(migrate_template_font_size("[ui]\nfont_size = 13.5\n"), None);
        assert_eq!(
            migrate_template_font_size("[ui]\nfont_size = 14      # chat prose, px\n"),
            None
        );
        assert_eq!(
            migrate_template_font_size("[ui]\nfont_size = 13.5 # mine\n"),
            None
        );
        assert_eq!(
            migrate_template_font_size("[editor]\nfont_size = 13.5      # chat prose, px\n"),
            None
        );
    }

    #[test]
    fn reload_rewrites_template_value_on_disk() {
        let dir = scratch("migrate");
        let path = dir.join("settings.toml");
        fs::write(
            &path,
            "[ui]\nfont_size = 13.5      # chat prose, px\ntheme = \"light\"\n",
        )
        .unwrap();
        let f = SettingsFile::load(path.clone());
        assert_eq!(f.settings.ui.font_size, 13.);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("font_size = 13") && !text.contains("13.5"));
        assert!(text.contains("theme = \"light\""));
        assert!(!f.changed_on_disk());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reload_does_not_rewrite_unparseable_file() {
        let dir = scratch("migrate-broken");
        let path = dir.join("settings.toml");
        let bad = "[ui]\nfont_size = 13.5      # chat prose, px\n[[[";
        fs::write(&path, bad).unwrap();
        let f = SettingsFile::load(path.clone());
        assert!(f.error.is_some());
        assert_eq!(fs::read_to_string(&path).unwrap(), bad);
        fs::remove_dir_all(dir).unwrap();
    }
}
