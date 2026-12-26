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

    /// Run a tool call from an agent (via the MCP bridge).
    pub fn handle_tool(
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
                // The user may be typing the next message.
                let composer = self.chat.read(cx).composer_focus(cx);
                let typing = composer.is_focused(window);
                self.open_file_at(&file, line, window, cx);
                if typing {
                    window.focus(&composer, cx);
                }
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
