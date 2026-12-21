//! Plugins sidebar: Claude Code plugins installed here (enable, disable,
//! update, uninstall) and what the marketplaces offer (install). Everything
//! goes through the `claude plugin` CLI, off the UI thread.

use std::{io, path::PathBuf, rc::Rc};

use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, PromptLevel, SharedString, Window,
    div, prelude::*, px, uniform_list,
};
use sai_chat::plugins::{self, Available, Catalog, Installed};
use sai_theme::{FONT_MONO, Theme};
use sai_ui::{InputEvent, TextInput, Tone, label, small_button};

pub struct PluginsPanel {
    project: PathBuf,
    filter: Entity<TextInput>,
    catalog: Option<Catalog>,
    loading: bool,
    /// The plugin an operation is running for, and what it's doing.
    busy: Option<(String, SharedString)>,
    /// The last failure; stays until the next operation or a good reload.
    error: Option<SharedString>,
    _subs: Vec<gpui::Subscription>,
}

/// A confirmation for the status bar ("Enabled x").
pub struct PluginsNotice(pub SharedString);

impl EventEmitter<PluginsNotice> for PluginsPanel {}

#[derive(Clone)]
enum Row {
    Header(&'static str, usize),
    Installed(usize),
    Available(usize),
    Note(&'static str),
}

fn matches(q: &str, fields: &[&str]) -> bool {
    q.is_empty() || fields.iter().any(|f| f.to_lowercase().contains(q))
}

impl PluginsPanel {
    pub fn new(project: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| TextInput::new("Filter plugins", cx));
        let subs =
            vec![cx.subscribe_in(&filter, window, |_, _, _: &InputEvent, _, cx| cx.notify())];
        Self {
            project,
            filter,
            catalog: None,
            loading: false,
            busy: None,
            error: None,
            _subs: subs,
        }
    }

    /// Load the catalog the first time the panel shows.
    pub fn shown(&mut self, cx: &mut Context<Self>) {
        if self.catalog.is_none() && !self.loading {
            self.reload(cx);
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self.loading = true;
        cx.notify();
        let project = self.project.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { plugins::load(&project) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                match res {
                    Ok(c) => {
                        this.catalog = Some(c);
                        if this
                            .error
                            .as_ref()
                            .is_some_and(|e| e.starts_with("Can't list"))
                        {
                            this.error = None;
                        }
                    }
                    Err(e) => this.error = Some(format!("Can't list plugins: {e}").into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Run a CLI operation for plugin `id`, then reload.
    fn run(
        &mut self,
        id: String,
        doing: &str,
        done: String,
        op: impl FnOnce(PathBuf) -> io::Result<String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() {
            return;
        }
        self.busy = Some((id, doing.to_string().into()));
        self.error = None;
        cx.notify();
        let project = self.project.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { op(project) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                match res {
                    Ok(_) => cx.emit(PluginsNotice(
                        format!("{done}. New chats pick it up.").into(),
                    )),
                    Err(e) => this.error = Some(e.to_string().into()),
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    fn installed(&self, ix: usize) -> Option<Installed> {
        self.catalog.as_ref()?.installed.get(ix).cloned()
    }

    fn toggle(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(p) = self.installed(ix) else { return };
        let on = !p.enabled;
        let done = format!("{} {}", if on { "Enabled" } else { "Disabled" }, p.name);
        let doing = if on { "enabling" } else { "disabling" };
        self.run(
            p.id.clone(),
            doing,
            done,
            move |dir| plugins::set_enabled(&dir, &p, on),
            cx,
        );
    }

    fn update(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(p) = self.installed(ix) else { return };
        let done = format!("Updated {}", p.name);
        self.run(
            p.id.clone(),
            "updating",
            done,
            move |dir| plugins::update(&dir, &p),
            cx,
        );
    }

    fn uninstall(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.installed(ix) else { return };
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Uninstall {}?", p.name),
            Some(&format!("Removes it from: {}", p.scopes.join(", "))),
            &["Uninstall", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                let done = format!("Uninstalled {}", p.name);
                this.run(
                    p.id.clone(),
                    "uninstalling",
                    done,
                    move |dir| plugins::uninstall(&dir, &p),
                    cx,
                );
            });
        })
        .detach();
    }

    fn install(&mut self, a: Available, cx: &mut Context<Self>) {
        let done = format!("Installed {}", a.name);
        self.run(
            a.id.clone(),
            "installing",
            done,
            move |dir| plugins::install(&dir, &a.id),
            cx,
        );
    }

    /// Visible rows for the current filter.
    fn rows(&self, q: &str) -> Vec<Row> {
        let Some(c) = &self.catalog else {
            return Vec::new();
        };
        let inst: Vec<usize> = (0..c.installed.len())
            .filter(|&i| {
                let p = &c.installed[i];
                matches(q, &[&p.name, &p.marketplace])
            })
            .collect();
        let mut avail: Vec<usize> = (0..c.available.len())
            .filter(|&i| {
                let a = &c.available[i];
                matches(q, &[&a.name, &a.description, &a.marketplace])
            })
            .collect();
        // Name matches first; the sort is stable, so each group keeps its order.
        avail.sort_by_key(|&i| !matches(q, &[&c.available[i].name]));
        let mut rows = vec![Row::Header("Installed", inst.len())];
        if inst.is_empty() {
            rows.push(Row::Note(if q.is_empty() {
                "No plugins installed."
            } else {
                "No match."
            }));
        }
        rows.extend(inst.into_iter().map(Row::Installed));
        rows.push(Row::Header("Available", avail.len()));
        if avail.is_empty() {
            rows.push(Row::Note(if q.is_empty() {
                "Nothing offered. Add a marketplace with `claude plugin marketplace add`."
            } else {
                "No match."
            }));
        }
        rows.extend(avail.into_iter().map(Row::Available));
        rows
    }
}

impl Focusable for PluginsPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.filter.focus_handle(cx)
    }
}

impl Render for PluginsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        let q = self.filter.read(cx).text().trim().to_lowercase();
        let rows = Rc::new(self.rows(&q));
        let catalog = Rc::new(self.catalog.clone().unwrap_or_default());
        let busy = self.busy.clone();
        let entity = cx.entity().downgrade();
        let status: Option<(SharedString, bool)> = if self.loading && self.catalog.is_none() {
            Some(("Loading plugins…".into(), false))
        } else if let Some((_, doing)) = &self.busy {
            Some((format!("{doing}…").into(), false))
        } else {
            self.error.clone().map(|e| (e, true))
        };
        let count = rows.len();
        div()
            .size_full()
            .flex()
            .flex_col()
            .font_family(FONT_MONO)
            .child(
                div()
                    .p(px(10.))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .border_b_1()
                    .border_color(t.line)
                    .child(
                        div()
                            .flex()
                            .gap(px(4.))
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .px(px(6.))
                                    .py(px(2.))
                                    .border_1()
                                    .border_color(t.line)
                                    .bg(t.bg)
                                    .text_color(t.fg)
                                    .child(self.filter.clone()),
                            )
                            .child(
                                div()
                                    .id("plugins-reload")
                                    .px(px(4.))
                                    .border_1()
                                    .border_color(t.line)
                                    .text_color(if self.loading { t.accent } else { t.faint })
                                    .cursor_pointer()
                                    .hover(|d| d.text_color(t.fg))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if !this.loading {
                                            this.reload(cx);
                                        }
                                    }))
                                    .child("↻"),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(t.faint)
                            .child("Claude Code plugins"),
                    )
                    .children(status.map(|(text, err)| {
                        div()
                            .text_size(px(11.))
                            .text_color(if err { t.red } else { t.muted })
                            .child(text)
                    })),
            )
            .child(
                uniform_list(
                    "plugins",
                    count,
                    move |range: std::ops::Range<usize>, _, _| {
                        range
                            .map(|ix| {
                                let base = div()
                                    .id(("plugin-row", ix))
                                    .relative()
                                    .w_full()
                                    .h(px(40.))
                                    .px(px(10.))
                                    .flex()
                                    .flex_col()
                                    .justify_center();
                                match rows[ix].clone() {
                                    Row::Header(title, n) => base
                                        .justify_end()
                                        .pb(px(4.))
                                        .child(label(&t, format!("{title} · {n}"), t.faint))
                                        .into_any_element(),
                                    Row::Note(text) => base
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(t.faint)
                                                .child(text),
                                        )
                                        .into_any_element(),
                                    Row::Installed(i) => {
                                        let p = &catalog.installed[i];
                                        let working =
                                            busy.as_ref().is_some_and(|(id, _)| *id == p.id);
                                        let (e1, e2, e3) =
                                            (entity.clone(), entity.clone(), entity.clone());
                                        let mut meta = format!(
                                            "{} · v{} · {}",
                                            p.marketplace, p.version, p.active_scope
                                        );
                                        if !p.mcp_servers.is_empty() {
                                            meta.push_str(&format!(
                                                " · {} MCP",
                                                p.mcp_servers.len()
                                            ));
                                        }
                                        base.group("plugin-row")
                                            .hover(|d| d.bg(t.raised))
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(6.))
                                                    .child(
                                                        div()
                                                            .flex_none()
                                                            .size(px(6.))
                                                            .rounded_full()
                                                            .bg(if p.enabled {
                                                                t.green
                                                            } else {
                                                                t.faint
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .overflow_hidden()
                                                            .whitespace_nowrap()
                                                            .text_color(if p.enabled {
                                                                t.fg
                                                            } else {
                                                                t.muted
                                                            })
                                                            .child(p.name.clone()),
                                                    )
                                                    .when(!working && !p.managed(), |d| {
                                                        // Over the row's text on hover, left of the toggle.
                                                        d.child(
                                                            div()
                                                                .absolute()
                                                                .top_0()
                                                                .bottom_0()
                                                                .right(px(44.))
                                                                .pl(px(6.))
                                                                .flex()
                                                                .items_center()
                                                                .gap(px(4.))
                                                                .bg(t.raised)
                                                                .invisible()
                                                                .group_hover("plugin-row", |d| {
                                                                    d.visible()
                                                                })
                                                                .child(
                                                                    small_button(
                                                                        &t,
                                                                        ("plugin-update", ix),
                                                                        "Update",
                                                                        Tone::Normal,
                                                                    )
                                                                    .on_click(move |_, _, cx| {
                                                                        let _ = e2.update(
                                                                            cx,
                                                                            |this, cx| {
                                                                                this.update(i, cx)
                                                                            },
                                                                        );
                                                                    }),
                                                                )
                                                                .child(
                                                                    small_button(
                                                                        &t,
                                                                        ("plugin-remove", ix),
                                                                        "×",
                                                                        Tone::Normal,
                                                                    )
                                                                    .on_click(
                                                                        move |_, window, cx| {
                                                                            let _ = e3.update(
                                                                                cx,
                                                                                |this, cx| {
                                                                                    this.uninstall(
                                                                                        i, window,
                                                                                        cx,
                                                                                    )
                                                                                },
                                                                            );
                                                                        },
                                                                    ),
                                                                ),
                                                        )
                                                        .child(
                                                            small_button(
                                                                &t,
                                                                ("plugin-toggle", ix),
                                                                if p.enabled {
                                                                    "On"
                                                                } else {
                                                                    "Off"
                                                                },
                                                                if p.enabled {
                                                                    Tone::Primary
                                                                } else {
                                                                    Tone::Normal
                                                                },
                                                            )
                                                            .on_click(move |_, _, cx| {
                                                                let _ = e1
                                                                    .update(cx, |this, cx| {
                                                                        this.toggle(i, cx)
                                                                    });
                                                            }),
                                                        )
                                                    })
                                                    .when(working, |d| {
                                                        d.child(label(&t, "…", t.accent))
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .pl(px(12.))
                                                    .text_size(px(11.))
                                                    .text_color(t.faint)
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .child(meta),
                                            )
                                            .into_any_element()
                                    }
                                    Row::Available(i) => {
                                        let a = catalog.available[i].clone();
                                        let working =
                                            busy.as_ref().is_some_and(|(id, _)| *id == a.id);
                                        let e = entity.clone();
                                        let desc = if a.description.is_empty() {
                                            a.marketplace.clone()
                                        } else {
                                            format!("{} · {}", a.marketplace, a.description)
                                        };
                                        let installs = match a.installs {
                                            0 => String::new(),
                                            n if n >= 1000 => format!("{:.1}k", n as f64 / 1000.),
                                            n => n.to_string(),
                                        };
                                        base.group("plugin-row")
                                            .hover(|d| d.bg(t.raised))
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(6.))
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .overflow_hidden()
                                                            .whitespace_nowrap()
                                                            .text_color(t.fg)
                                                            .child(a.name.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(11.))
                                                            .text_color(t.faint)
                                                            .child(installs),
                                                    )
                                                    .when(!working, |d| {
                                                        d.child(
                                                            div()
                                                                .absolute()
                                                                .top_0()
                                                                .bottom_0()
                                                                .right(px(10.))
                                                                .pl(px(6.))
                                                                .flex()
                                                                .items_center()
                                                                .bg(t.raised)
                                                                .invisible()
                                                                .group_hover("plugin-row", |d| {
                                                                    d.visible()
                                                                })
                                                                .child(
                                                                    small_button(
                                                                        &t,
                                                                        ("plugin-install", ix),
                                                                        "Install",
                                                                        Tone::Primary,
                                                                    )
                                                                    .on_click(move |_, _, cx| {
                                                                        let a = a.clone();
                                                                        let _ = e.update(
                                                                            cx,
                                                                            |this, cx| {
                                                                                this.install(a, cx)
                                                                            },
                                                                        );
                                                                    }),
                                                                ),
                                                        )
                                                    })
                                                    .when(working, |d| {
                                                        d.child(label(&t, "…", t.accent))
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.))
                                                    .text_color(t.faint)
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .child(desc),
                                            )
                                            .into_any_element()
                                    }
                                }
                            })
                            .collect()
                    },
                )
                .flex_1(),
            )
    }
}
