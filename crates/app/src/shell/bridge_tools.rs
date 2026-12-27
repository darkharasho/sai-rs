//! Tool calls from agents over the sai-rs MCP bridge: previews, canvases,
//! notifications and CI watches.

use std::path::PathBuf;

use gpui::{App, Context, Window};
use sai_theme::Theme;
use sai_webview::WebContent;

use crate::canvas_view;

use super::{
    Shell,
    web::{mermaid_page, url_label},
};

impl Shell {
    /// The folder chat `id` works in: its worktree, or the project.
    pub fn chat_cwd(&self, id: &str, cx: &App) -> Option<PathBuf> {
        let model = self.chat.read(cx).project_model().read(cx);
        model.core(id).map(|c| c.cwd.clone())
    }

    /// Run a tool call from an agent (via the MCP bridge). What it opens
    /// shows but never takes the keyboard: the user may be typing, or in
    /// another app and coming back to the chat.
    pub fn handle_tool(
        &mut self,
        call: &sai_bridge::ToolCall,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> sai_bridge::ToolResult {
        let before = window.focused(cx);
        let tab = |this: &Self| {
            this.tabs
                .get(this.active)
                .and_then(|t| t.view())
                .map(|v| v.entity_id())
        };
        let (old_tab, old_settings) = (tab(self), self.settings_open);
        let in_tab = self
            .tabs
            .get(self.active)
            .is_some_and(|t| t.has_focus(window, cx));
        let result = self.run_tool(call, window, cx);

        let (new_tab, moved) = (tab(self), window.focused(cx) != before);
        if !self.shown && (moved || new_tab != old_tab) {
            self.chat_on_show = true;
        }
        // What had the keyboard may be hidden now: a tab behind the new
        // one, or settings.
        let hidden =
            self.shown && ((in_tab && new_tab != old_tab) || (old_settings && !self.settings_open));
        match before {
            // The workspace itself holds it when nothing in it does.
            Some(f) if !hidden && !(self.shown && f == self.focus) => window.focus(&f, cx),
            None if !self.shown => window.blur(cx),
            _ if moved || hidden => {
                let composer = self.chat.read(cx).composer_focus(cx);
                window.focus(&composer, cx);
            }
            _ => {}
        }
        result
    }

    fn run_tool(
        &mut self,
        call: &sai_bridge::ToolCall,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> sai_bridge::ToolResult {
        use sai_bridge::ToolResult;
        let arg = |k: &str| {
            call.args
                .get(k)
                .and_then(|v| v.as_str())
                .map(str::to_string)
        };
        let embeds = sai_webview::can_embed();
        let shown = |what: &str| {
            if embeds {
                format!("{what} is showing in a sai-rs tab.")
            } else {
                format!(
                    "{what} is in a sai-rs tab; this session can't embed web content, so the tab offers to open it in the browser."
                )
            }
        };
        match call.name.as_str() {
            "render_html" => {
                let Some(html) = arg("html") else {
                    return ToolResult::err("missing `html`");
                };
                let title = arg("title").unwrap_or_else(|| "Preview".into());
                self.open_web(WebContent::Html(html), &title, window, cx);
                ToolResult::ok(shown(&format!("\"{title}\"")))
            }
            "render_mermaid" => {
                let Some(code) = arg("code") else {
                    return ToolResult::err("missing `code`");
                };
                let title = arg("title").unwrap_or_else(|| "Diagram".into());
                self.open_web(
                    WebContent::Html(mermaid_page(&code, cx.global::<Theme>())),
                    &title,
                    window,
                    cx,
                );
                ToolResult::ok(shown(&format!("The diagram \"{title}\"")))
            }
            "open_url" => {
                let Some(url) = arg("url") else {
                    return ToolResult::err("missing `url`");
                };
                if !(url.starts_with("http://") || url.starts_with("https://")) {
                    return ToolResult::err("only http(s) URLs are allowed");
                }
                let title = url_label(&url);
                self.open_web(WebContent::Url(url.clone()), &title, window, cx);
                ToolResult::ok(shown(&url))
            }
            "open_file" => {
                let Some(path) = arg("path") else {
                    return ToolResult::err("missing `path`");
                };
                let (path, suffix) = sai_ui::markdown::split_line_suffix(&path);
                let line = call.args.get("line").and_then(|v| v.as_u64()).or(suffix);
                // Relative to the folder the calling chat works in.
                let cwd = call.chat.as_deref().and_then(|id| self.chat_cwd(id, cx));
                let cwd = cwd.unwrap_or_else(|| self.active_root.clone());
                let Some(file) = crate::file_refs::direct(path, &[&cwd, &self.root]) else {
                    return ToolResult::err(format!(
                        "no file at `{path}` (looked from {}); give its absolute path",
                        cwd.display()
                    ));
                };
                self.open_file_at(&file, line, window, cx);
                ToolResult::ok(format!(
                    "{} is open in the editor{}.",
                    file.display(),
                    line.map(|l| format!(" at line {l}")).unwrap_or_default()
                ))
            }
            "canvas_write" => {
                let (Some(name), Some(content)) = (arg("name"), arg("content")) else {
                    return ToolResult::err("need `name` and `content`");
                };
                let dir = canvas_view::canvas_dir(&self.root);
                let path = dir.join(format!("{}.md", canvas_view::sanitize(&name)));
                if let Err(e) = sai_settings::write_atomic(&path, content.as_bytes()) {
                    return ToolResult::err(format!("couldn't write canvas: {e}"));
                }
                self.open_canvas(path.clone(), window, cx);
                ToolResult::ok(format!(
                    "Canvas saved to {} and open in a tab.",
                    path.display()
                ))
            }
            "canvas_read" => {
                let Some(name) = arg("name") else {
                    return ToolResult::err("missing `name`");
                };
                let path = canvas_view::canvas_dir(&self.root)
                    .join(format!("{}.md", canvas_view::sanitize(&name)));
                match std::fs::read_to_string(&path) {
                    Ok(text) => ToolResult::ok(text),
                    Err(e) => ToolResult::err(format!("no canvas `{name}`: {e}")),
                }
            }
            "canvas_list" => {
                let dir = canvas_view::canvas_dir(&self.root);
                let mut names: Vec<String> = std::fs::read_dir(&dir)
                    .map(|rd| {
                        rd.filter_map(Result::ok)
                            .filter_map(|e| {
                                let p = e.path();
                                (p.extension().is_some_and(|x| x == "md"))
                                    .then(|| {
                                        p.file_stem().map(|s| s.to_string_lossy().into_owned())
                                    })
                                    .flatten()
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                names.sort();
                ToolResult::ok(if names.is_empty() {
                    "No canvases yet.".into()
                } else {
                    names.join("\n")
                })
            }
            "watch_github_run" => {
                // The chat draws this call as a live card (see chat_view's
                // run watcher); just check there's enough to find the run.
                let by_url = arg("url")
                    .as_deref()
                    .and_then(sai_github::runs::parse_run_url)
                    .is_some();
                if !by_url && (arg("owner").is_none() || arg("repo").is_none()) {
                    return ToolResult::err(
                        "give `owner` and `repo` (with `run_id` or `branch`), or a run `url`",
                    );
                }
                ToolResult::ok(
                    "A live card for the run is showing in the chat and updates by itself until the run finishes. Don't poll the run yourself.",
                )
            }
            "notify" => {
                let msg = arg("message").unwrap_or_default();
                self.chat.update(cx, |c, cx| c.agent_notify(&msg, cx));
                self.set_notice(msg, cx);
                ToolResult::ok("Shown.")
            }
            other => ToolResult::err(format!("unknown tool `{other}`")),
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::{FocusHandle, Focusable, TestAppContext, VisualTestContext, WeakEntity};

    use super::*;

    /// What an agent opens never takes the keyboard from where the user had
    /// it; if the tab they were in is behind the new one, the chat gets it.
    #[gpui::test]
    fn agent_opens_leave_the_keyboard_alone(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        for f in ["a.md", "b.md", "c.md"] {
            std::fs::write(root.join(f), "# hi\n").unwrap();
        }
        cx.update(|cx| {
            cx.set_global(Theme::dark());
            cx.set_global(crate::app_settings::AppSettings {
                file: sai_settings::SettingsFile::load(root.join("settings.toml")),
                keymap_errors: Vec::new(),
            });
            cx.set_global(crate::project_model::Projects::default());
        });
        let (shell, cx) = {
            let root = root.clone();
            cx.add_window_view(move |window, cx| {
                Shell::new(root, WeakEntity::new_invalid(), window, cx)
            })
        };
        let call = |name: &str, args: serde_json::Value, cx: &mut VisualTestContext| {
            let call = sai_bridge::ToolCall {
                window: None,
                chat: None,
                name: name.into(),
                args,
                reply: async_channel::bounded(1).0,
            };
            let r = shell.update_in(cx, |s, window, cx| s.handle_tool(&call, window, cx));
            assert!(!r.is_error, "{}", r.text);
            cx.run_until_parked();
        };
        let open = |f: &str, cx: &mut VisualTestContext| {
            call("open_file", serde_json::json!({ "path": f }), cx)
        };
        let focus = |h: &FocusHandle, cx: &mut VisualTestContext| {
            cx.update(|window, cx| window.focus(h, cx));
        };
        let focused = |h: &FocusHandle, cx: &mut VisualTestContext| {
            cx.update(|window, _| h.is_focused(window))
        };
        let (composer, pane) = shell.read_with(cx, |s, cx| {
            let chat = s.chat.read(cx);
            (chat.composer_focus(cx), chat.pane_focus())
        });
        let editor = |cx: &mut VisualTestContext| {
            shell.read_with(cx, |s, cx| match &s.tabs[s.active] {
                super::super::Tab::Editor(e) => e.read(cx).focus_handle(cx),
                _ => panic!("no editor in front"),
            })
        };

        // Nothing had it.
        cx.update(|window, cx| window.blur(cx));
        open("a.md", cx);
        assert!(focused(&composer, cx));
        // The message box, then the transcript.
        for h in [&composer, &pane] {
            focus(h, cx);
            open("b.md", cx);
            open("a.md", cx);
            assert!(focused(h, cx));
        }
        // The file it opens again.
        let a = editor(cx);
        focus(&a, cx);
        open("a.md", cx);
        assert!(focused(&a, cx));
        // A file that's now behind the one it opened.
        open("c.md", cx);
        assert!(focused(&composer, cx));
        let c = editor(cx);
        focus(&c, cx);
        let page = serde_json::json!({ "name": "plan", "content": "- [ ] x" });
        call("canvas_write", page, cx);
        assert!(focused(&composer, cx));

        // In a workspace behind the shown one: focus stays where it is, and
        // is in the chat on coming back.
        let other = cx.update(|_, cx| cx.focus_handle());
        shell.update_in(cx, |s, window, cx| s.set_shown(false, window, cx));
        focus(&other, cx);
        open("a.md", cx);
        assert!(focused(&other, cx));
        shell.update_in(cx, |s, window, cx| s.set_shown(true, window, cx));
        assert!(focused(&composer, cx));
    }
}
