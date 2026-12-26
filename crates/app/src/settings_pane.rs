//! Settings pane: one page per section, picked from the list on the left,
//! writing each change straight to settings.toml (one key at a time,
//! comments kept). Typing filters across every section.

pub mod devices;
pub mod fields;

use gpui::{
    App, Context, Entity, FocusHandle, Focusable, KeyDownEvent, ScrollHandle, SharedString,
    Stateful, Window, actions, div, point, prelude::*, px,
};
use sai_settings::SettingValue;
use sai_theme::{Theme, space};
use sai_ui::TypeExt;
use sai_ui::{Icon, icon};
use sai_ui::{InputEvent, TextInput, Tone, button, keycap, label, segment};

use crate::{actions::OpenSettingsFile, app_settings::AppSettings};
use fields::{Field, Kind, SECTIONS, Section, current, join_args, parse_args, parse_number, step};

actions!(
    settings_pane,
    [
        /// Leave the settings pane.
        CloseSettings,
        /// Show the next settings section.
        NextSection,
        /// Show the previous settings section.
        PrevSection
    ]
);

/// Key bindings inside the pane.
pub fn key_bindings() -> Vec<(&'static str, Box<dyn gpui::Action>)> {
    vec![
        ("escape", Box::new(CloseSettings)),
        ("down", Box::new(NextSection)),
        ("up", Box::new(PrevSection)),
        ("ctrl-pagedown", Box::new(NextSection)),
        ("ctrl-pageup", Box::new(PrevSection)),
    ]
}

pub const CONTEXT: &str = "SettingsPane";

/// Pages past the sections.
const ACCOUNT: usize = SECTIONS.len();
const DEVICES: usize = SECTIONS.len() + 1;

pub struct SettingsPane {
    focus: FocusHandle,
    scroll: ScrollHandle,
    /// The page shown: an index into `SECTIONS`, then [`ACCOUNT`], then
    /// [`DEVICES`].
    page: usize,
    /// Settings › Devices below its two settings rows.
    devices: Entity<devices::Devices>,
    /// Typing here shows matching settings from every section.
    filter: Entity<TextInput>,
    inputs: Vec<(&'static Field, Entity<TextInput>)>,
    /// Last failed write.
    error: Option<SharedString>,
    _subs: Vec<gpui::Subscription>,
}

/// What a text field shows for a value.
fn display(v: &SettingValue) -> String {
    match v {
        SettingValue::Str(s) => s.clone(),
        SettingValue::List(l) => join_args(l),
        SettingValue::Float(f) => f.to_string(),
        SettingValue::Int(i) => i.to_string(),
        SettingValue::Bool(b) => b.to_string(),
    }
}

impl SettingsPane {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut inputs = Vec::new();
        let mut subs = Vec::new();
        let link_fields: &'static [Field] = &devices::FIELDS;
        for f in SECTIONS
            .iter()
            .flat_map(|s| s.fields.iter())
            .chain(link_fields)
        {
            let placeholder = match f.kind {
                Kind::Text { placeholder } => placeholder,
                Kind::Args => "none",
                Kind::Number { .. } => "",
                _ => continue,
            };
            let input = cx.new(|cx| TextInput::new(placeholder, cx));
            let ix = inputs.len();
            subs.push(
                cx.subscribe_in(&input, window, move |this, _, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Submit | InputEvent::SubmitAlt) {
                        this.commit(ix, cx);
                    }
                }),
            );
            let handle = input.focus_handle(cx);
            subs.push(cx.on_blur(&handle, window, move |this, _, cx| this.commit(ix, cx)));
            inputs.push((f, input));
        }
        subs.push(
            cx.observe_global_in::<AppSettings>(window, |this, window, cx| {
                this.sync_inputs(window, cx)
            }),
        );
        let filter = cx.new(|cx| TextInput::new("Filter settings", cx));
        subs.push(
            cx.subscribe_in(&filter, window, |this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Changed) {
                    this.scroll.set_offset(point(px(0.), px(0.)));
                }
                cx.notify();
            }),
        );
        let mut this = Self {
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            page: 0,
            devices: cx.new(devices::Devices::new),
            filter,
            inputs,
            error: None,
            _subs: subs,
        };
        this.sync_inputs(window, cx);
        this
    }

    /// Called when the pane opens: refresh the text fields from settings.
    pub fn shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        self.sync_inputs(window, cx);
        self.devices.update(cx, |d, cx| d.shown(cx));
    }

    /// Copy settings into the text fields, skipping the one being typed in so
    /// a reload never clobbers it.
    fn sync_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let s = AppSettings::get(cx).clone();
        for (f, input) in &self.inputs {
            if input.focus_handle(cx).is_focused(window) {
                continue;
            }
            let want = display(&current(f, &s));
            if input.read(cx).text() != want {
                input.update(cx, |i, cx| i.set_text(want, cx));
            }
        }
    }

    /// Save text field `ix` if it differs from the setting.
    fn commit(&mut self, ix: usize, cx: &mut Context<Self>) {
        let (f, input) = &self.inputs[ix];
        let f: &'static Field = f;
        let text = input.read(cx).text().to_string();
        if text == display(&current(f, AppSettings::get(cx))) {
            return; // Focused but not edited.
        }
        let v = match f.kind {
            Kind::Args => SettingValue::List(parse_args(&text)),
            Kind::Number { int, .. } => match parse_number(&text, &f.kind) {
                Some(n) if int => SettingValue::Int(n as i64),
                Some(n) => SettingValue::Float(n),
                None => {
                    self.error = Some(format!("{} needs a number", f.label).into());
                    let back = display(&current(f, AppSettings::get(cx)));
                    input.update(cx, |i, cx| i.set_text(back, cx));
                    cx.notify();
                    return;
                }
            },
            _ => SettingValue::Str(text.trim().to_string()),
        };
        if v != current(f, AppSettings::get(cx)) {
            self.write(f, v, cx);
        }
        // Show what was saved (a clamped or reformatted number).
        let saved = display(&current(f, AppSettings::get(cx)));
        if self.inputs[ix].1.read(cx).text() != saved {
            self.inputs[ix].1.update(cx, |i, cx| i.set_text(saved, cx));
        }
    }

    fn write(&mut self, f: &'static Field, v: SettingValue, cx: &mut Context<Self>) {
        let r = cx.update_global::<AppSettings, _>(|s, _| s.file.set(f.section, f.key, v));
        match r {
            Ok(()) => {
                self.error = None;
                crate::app_settings::reapply(cx);
            }
            Err(e) => {
                self.error = Some(format!("Couldn't save {}.{}: {e}", f.section, f.key).into())
            }
        }
        cx.notify();
    }

    /// Number of pages: every section, then Account and Devices.
    const PAGES: usize = SECTIONS.len() + 2;

    /// Show Settings › Devices.
    pub fn show_devices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.select(DEVICES, window, cx);
        self.devices.update(cx, |d, cx| d.shown(cx));
    }

    fn query(&self, cx: &App) -> String {
        self.filter.read(cx).text().trim().to_lowercase()
    }

    /// Show page `ix`, clearing any filter.
    fn select(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.page = ix.min(Self::PAGES - 1);
        self.scroll.set_offset(point(px(0.), px(0.)));
        if !self.filter.read(cx).text().is_empty() {
            self.filter.update(cx, |f, cx| f.set_text("", cx));
        }
        // A field on the old page may hold focus; it's gone now.
        if !self.focus.is_focused(window) {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    /// Up/down step through sections from the list or the filter field;
    /// in a value field they stay with the field. Ctrl+PageUp/Down always do.
    fn step_page(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let from_list =
            self.focus.is_focused(window) || self.filter.focus_handle(cx).is_focused(window);
        if !from_list && !window.modifiers().control {
            cx.propagate();
            return;
        }
        let next = (self.page as isize + delta).rem_euclid(Self::PAGES as isize) as usize;
        self.select(next, window, cx);
    }

    fn next_section(&mut self, _: &NextSection, window: &mut Window, cx: &mut Context<Self>) {
        self.step_page(1, window, cx);
    }

    fn prev_section(&mut self, _: &PrevSection, window: &mut Window, cx: &mut Context<Self>) {
        self.step_page(-1, window, cx);
    }

    /// Escape clears the filter, then leaves a field, then closes the pane.
    fn close(&mut self, _: &CloseSettings, window: &mut Window, cx: &mut Context<Self>) {
        if !self.filter.read(cx).text().is_empty() {
            self.filter.update(cx, |f, cx| f.set_text("", cx));
            window.focus(&self.focus, cx);
            cx.notify();
        } else if !self.focus.is_focused(window) {
            window.focus(&self.focus, cx);
        } else {
            cx.propagate();
        }
    }

    /// Typing with the list focused starts a filter.
    fn type_to_filter(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus.is_focused(window) {
            return;
        }
        let k = &ev.keystroke;
        if k.modifiers.control || k.modifiers.alt || k.modifiers.platform || k.modifiers.function {
            return;
        }
        let Some(text) = k.key_char.as_deref() else {
            return;
        };
        if text.is_empty() || text.chars().any(char::is_control) {
            return;
        }
        let text = text.to_string();
        self.filter.update(cx, |f, cx| f.insert(&text, cx));
        let h = self.filter.focus_handle(cx);
        window.focus(&h, cx);
        cx.stop_propagation();
    }

    fn input_for(&self, f: &'static Field) -> Option<Entity<TextInput>> {
        self.inputs
            .iter()
            .find(|(g, _)| std::ptr::eq(*g, f))
            .map(|(_, i)| i.clone())
    }

    fn control(&self, f: &'static Field, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let id = |part: &str| SharedString::from(format!("{}.{}:{part}", f.section, f.key));
        let value = current(f, AppSettings::get(cx));
        match &f.kind {
            Kind::Number { int, .. } => {
                let n = match value {
                    SettingValue::Int(i) => i as f64,
                    SettingValue::Float(x) => x,
                    _ => 0.,
                };
                let int = *int;
                let button = |dir: i32, cx: &mut Context<Self>| {
                    seg(t, id(if dir > 0 { "up" } else { "down" }), "", false)
                        .w(px(24.))
                        .px_0()
                        .justify_center()
                        .text_color(t.muted)
                        .child(icon(t, if dir > 0 { Icon::Plus } else { Icon::Minus }))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let next = step(n, &f.kind, dir);
                            let v = if int {
                                SettingValue::Int(next as i64)
                            } else {
                                SettingValue::Float(next)
                            };
                            this.write(f, v, cx);
                        }))
                };
                div()
                    .flex()
                    .child(button(-1, cx))
                    .child(
                        div()
                            .w(px(64.))
                            .h(px(t.ty.row()))
                            .px(px(space::S))
                            .flex()
                            .items_center()
                            .border_y_1()
                            .border_color(t.line)
                            .bg(t.bg)
                            .text_color(t.fg)
                            .children(self.input_for(f)),
                    )
                    .child(button(1, cx))
                    .into_any_element()
            }
            Kind::Toggle => {
                let on = value == SettingValue::Bool(true);
                div()
                    .flex()
                    .child(seg(t, id("off"), "OFF", !on).on_click(cx.listener(
                        move |this, _, _, cx| this.write(f, SettingValue::Bool(false), cx),
                    )))
                    .child(seg_accent(t, id("on"), "ON", on).on_click(cx.listener(
                        move |this, _, _, cx| this.write(f, SettingValue::Bool(true), cx),
                    )))
                    .into_any_element()
            }
            Kind::Choice(opts) => div()
                .flex()
                .children(opts.iter().map(|(v, text)| {
                    let on = value == SettingValue::Str((*v).into());
                    seg(t, id(v), text, on).on_click(cx.listener(move |this, _, _, cx| {
                        this.write(f, SettingValue::Str((*v).into()), cx)
                    }))
                }))
                .into_any_element(),
            Kind::Text { .. } | Kind::Args => {
                let input = self.input_for(f);
                div()
                    .w(px(320.))
                    .px(px(space::S))
                    .py(px(space::XXS))
                    .border_1()
                    .border_color(t.line)
                    .bg(t.bg)
                    .text_color(t.fg)
                    .children(input)
                    .into_any_element()
            }
        }
    }

    fn row(&self, f: &'static Field, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .min_h(px(44.))
            .py(px(space::S))
            .flex()
            .items_center()
            .gap(px(space::M))
            .border_b_1()
            .border_color(t.line)
            .child(
                div()
                    .flex_1()
                    // Without this a long hint keeps its one-line width and
                    // pushes the control out of the row; with it, it wraps.
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(space::XXS))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(space::S))
                            .text_color(t.fg)
                            .child(f.label)
                            .when(f.restart, |d| {
                                d.child(
                                    div()
                                        .px(px(space::XS))
                                        .border_1()
                                        .border_color(t.line_strong)
                                        .rounded(px(space::RADIUS))
                                        .child(label(t, "restart", t.yellow)),
                                )
                            }),
                    )
                    .children(f.hint.map(|h| div().prose(t).text_color(t.faint).child(h))),
            )
            .child(div().flex_none().child(self.control(f, t, cx)))
    }

    fn account(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let gh = cx.try_global::<crate::account::GithubState>();
        let login = gh.and_then(|g| g.account.as_ref().map(|a| a.login.clone()));
        let code = gh.and_then(|g| g.pending.as_ref().map(|p| p.user_code.clone()));
        let status = gh.and_then(|g| g.status.clone());
        let button = |id: &'static str, text: &'static str, action: Box<dyn gpui::Action>| {
            button(t, id, text, Tone::Normal)
                .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
        };
        let line = match (&login, &code) {
            (Some(l), _) => {
                format!("Signed in as @{l}. Settings sync to your private sai-rs-config repo.")
            }
            (None, Some(c)) => format!("Enter code {c} on GitHub to finish signing in."),
            (None, None) => "Sign in to sync settings across machines.".into(),
        };
        div()
            .py(px(space::S))
            .flex()
            .flex_col()
            .gap(px(space::S))
            .child(div().text_color(t.fg).child(line))
            .child(
                div()
                    .flex()
                    .gap(px(space::XS))
                    .when(login.is_some(), |d| {
                        d.child(button(
                            "acct-sync",
                            "SYNC NOW",
                            Box::new(crate::account::SyncSettings),
                        ))
                        .child(button(
                            "acct-out",
                            "SIGN OUT",
                            Box::new(crate::account::SignOut),
                        ))
                    })
                    .when(login.is_none() && code.is_none(), |d| {
                        d.child(button(
                            "acct-in",
                            "SIGN IN",
                            Box::new(crate::account::SignIn),
                        ))
                    }),
            )
            .children(status.map(|s| div().caption(t).text_color(t.faint).child(s)))
    }
}

fn seg(t: &Theme, id: SharedString, text: &str, on: bool) -> Stateful<gpui::Div> {
    segment(t, id, text.to_string(), on)
}

/// Like [`seg`], but "on" uses the accent (toggle ON).
fn seg_accent(t: &Theme, id: SharedString, text: &str, on: bool) -> Stateful<gpui::Div> {
    if on {
        button(t, id, text.to_string(), Tone::Primary)
    } else {
        seg(t, id, text, false)
    }
}

impl Focusable for SettingsPane {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl SettingsPane {
    /// The section list on the left.
    fn nav(&self, t: &Theme, q: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let filtering = !q.is_empty();
        let entries: Vec<(usize, &'static str, Option<usize>)> = SECTIONS
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let hits = filtering.then(|| s.fields.iter().filter(|f| f.matches(s, q)).count());
                (i, s.title, hits)
            })
            .chain([
                (ACCOUNT, "ACCOUNT", filtering.then_some(0)),
                (DEVICES, "DEVICES", filtering.then_some(0)),
            ])
            .collect();
        div()
            .flex_none()
            .w(px(180.))
            .h_full()
            .flex()
            .flex_col()
            .bg(t.surface)
            .border_r_1()
            .border_color(t.line)
            .child(
                div()
                    .h(px(t.ty.row()))
                    .px(px(space::M))
                    .flex()
                    .items_center()
                    .border_b_1()
                    .border_color(t.line)
                    .child(label(t, "settings", t.muted))
                    .child(div().flex_1())
                    .child(keycap(t, "↑↓")),
            )
            .child(
                div()
                    .h(px(t.ty.row()))
                    .px(px(space::M))
                    .flex()
                    .items_center()
                    .border_b_1()
                    .border_color(t.line)
                    .bg(t.bg)
                    .text_color(t.fg)
                    .child(self.filter.clone()),
            )
            .children(entries.into_iter().map(|(i, title, hits)| {
                let on = !filtering && i == self.page;
                let dim = hits == Some(0);
                div()
                    .id(("settings-nav", i))
                    .h(px(t.ty.row()))
                    .px(px(space::M))
                    .flex()
                    .items_center()
                    .gap(px(space::XS))
                    .cursor_pointer()
                    .when(on, |d| d.bg(t.fg))
                    .when(!on, |d| d.hover(|d| d.bg(t.highlight)))
                    .on_click(cx.listener(move |this, _, window, cx| this.select(i, window, cx)))
                    .child(label(
                        t,
                        format!("{:02}", i + 1),
                        if on { t.bg } else { t.faint },
                    ))
                    .child(label(
                        t,
                        title,
                        if on {
                            t.bg
                        } else if dim {
                            t.faint
                        } else {
                            t.muted
                        },
                    ))
                    .child(div().flex_1())
                    .children(
                        hits.filter(|n| *n > 0)
                            .map(|n| label(t, n.to_string(), t.accent)),
                    )
            }))
            .child(div().flex_1())
            .child(
                div()
                    .p(px(space::M))
                    .border_t_1()
                    .border_color(t.line)
                    .child(edit_link(t, "settings-edit-file")),
            )
    }

    /// One section: its heading and rows.
    fn section(
        &self,
        t: &Theme,
        i: usize,
        sec: &'static Section,
        q: &str,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let rows: Vec<_> = sec
            .fields
            .iter()
            .filter(|f| q.is_empty() || f.matches(sec, q))
            .map(|f| self.row(f, t, cx).into_any_element())
            .collect();
        if rows.is_empty() {
            return None;
        }
        Some(
            div()
                .pb(px(space::XL))
                .child(section_head(t, i + 1, sec.title, sec.hint))
                .children(rows)
                .into_any_element(),
        )
    }
}

fn edit_link(t: &Theme, id: &'static str) -> impl IntoElement {
    div()
        .id(id)
        .cursor_pointer()
        .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenSettingsFile), cx))
        .child(label(t, "edit settings.toml", t.accent))
}

impl Render for SettingsPane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        let problem: Option<SharedString> = self
            .error
            .clone()
            .or_else(|| AppSettings::problem(cx).map(Into::into));
        let q = self.query(cx);
        let body: Vec<gpui::AnyElement> = if !q.is_empty() {
            let found: Vec<_> = SECTIONS
                .iter()
                .enumerate()
                .filter_map(|(i, sec)| self.section(&t, i, sec, &q, cx))
                .collect();
            if found.is_empty() {
                vec![
                    div()
                        .text_color(t.faint)
                        .child(format!("No setting matches \"{q}\"."))
                        .into_any_element(),
                ]
            } else {
                found
            }
        } else if let Some(sec) = SECTIONS.get(self.page) {
            self.section(&t, self.page, sec, "", cx)
                .into_iter()
                .collect()
        } else if self.page == ACCOUNT {
            vec![
                div()
                    .child(section_head(&t, ACCOUNT + 1, "ACCOUNT", None))
                    .child(self.account(&t, cx))
                    .into_any_element(),
            ]
        } else {
            vec![
                div()
                    .pb(px(space::XL))
                    .child(section_head(
                        &t,
                        DEVICES + 1,
                        "DEVICES",
                        Some("Phones, tablets and computers that can use sai here."),
                    ))
                    .children({
                        let rows: Vec<_> = devices::FIELDS
                            .iter()
                            .map(|f| self.row(f, &t, cx).into_any_element())
                            .collect();
                        rows
                    })
                    .child(self.devices.clone())
                    .into_any_element(),
            ]
        };
        div()
            .id("settings-pane")
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::next_section))
            .on_action(cx.listener(Self::prev_section))
            .on_action(cx.listener(Self::close))
            .on_key_down(cx.listener(Self::type_to_filter))
            .size_full()
            .flex()
            .bg(t.bg)
            .body(&t)
            .child(self.nav(&t, &q, cx))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .flex()
                    .flex_col()
                    .children(problem.map(|p| {
                        div()
                            .flex_none()
                            .px(px(space::XL))
                            .py(px(space::S))
                            .flex()
                            .items_center()
                            .gap(px(space::M))
                            .border_b_1()
                            .border_color(t.red)
                            .text_color(t.red)
                            .child(div().flex_1().child(p))
                            .child(edit_link(&t, "settings-edit-file-banner"))
                    }))
                    .child(
                        div()
                            .id("settings-form")
                            .flex_1()
                            .min_h(px(0.))
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .px(px(space::XL))
                            .pt(px(20.))
                            .children(body.into_iter().map(|s| div().max_w(px(760.)).child(s))),
                    ),
            )
    }
}

fn section_head(t: &Theme, n: usize, title: &str, hint: Option<&'static str>) -> impl IntoElement {
    div()
        .pb(px(space::XS))
        .border_b_1()
        .border_color(t.line_strong)
        .flex()
        .items_baseline()
        .gap(px(space::S))
        .child(label(t, format!("{n:02}/"), t.accent))
        .child(label(t, title.to_string(), t.fg))
        .children(hint.map(|h| div().prose(t).text_color(t.faint).child(h)))
}
