//! Settings pane: a full-screen view of every setting, writing each change
//! straight to settings.toml (one key at a time, comments kept).

pub mod fields;

use gpui::{
    App, Context, Entity, FocusHandle, Focusable, ScrollHandle, SharedString, Stateful, Window,
    actions, div, prelude::*, px,
};
use sai_settings::SettingValue;
use sai_theme::{FONT_MONO, Theme};
use sai_ui::{InputEvent, TextInput, label};

use crate::{actions::OpenSettingsFile, app_settings::AppSettings};
use fields::{Field, Kind, SECTIONS, current, join_args, parse_args, step};

actions!(
    settings_pane,
    [
        /// Leave the settings pane.
        CloseSettings
    ]
);

pub const CONTEXT: &str = "SettingsPane";

pub struct SettingsPane {
    focus: FocusHandle,
    scroll: ScrollHandle,
    /// Highlighted entry in the section list; `SECTIONS.len()` is Account.
    active: usize,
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
        for f in SECTIONS.iter().flat_map(|s| s.fields.iter()) {
            let placeholder = match f.kind {
                Kind::Text { placeholder } => placeholder,
                Kind::Args => "none",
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
        let mut this = Self {
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            active: 0,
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
            _ => SettingValue::Str(text.trim().to_string()),
        };
        if v != current(f, AppSettings::get(cx)) {
            self.write(f, v, cx);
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

    fn jump(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.active = ix;
        self.scroll.scroll_to_top_of_item(ix);
        cx.notify();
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
                    seg(
                        t,
                        id(if dir > 0 { "up" } else { "down" }),
                        if dir > 0 { "+" } else { "−" },
                        false,
                    )
                    .w(px(24.))
                    .justify_center()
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
                            .w(px(56.))
                            .h(px(22.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .border_y_1()
                            .border_color(t.line)
                            .text_color(t.fg)
                            .child(n.to_string()),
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
                let input = self
                    .inputs
                    .iter()
                    .find(|(g, _)| std::ptr::eq(*g, f))
                    .map(|(_, i)| i.clone());
                div()
                    .w(px(320.))
                    .px(px(6.))
                    .py(px(2.))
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
            .py(px(8.))
            .flex()
            .items_center()
            .gap(px(12.))
            .border_b_1()
            .border_color(t.line)
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .text_color(t.fg)
                            .child(f.label)
                            .when(f.restart, |d| {
                                d.child(
                                    div()
                                        .px(px(4.))
                                        .border_1()
                                        .border_color(t.line_strong)
                                        .rounded(px(2.))
                                        .child(label("restart", t.yellow)),
                                )
                            }),
                    )
                    .children(
                        f.hint
                            .map(|h| div().text_size(px(11.)).text_color(t.faint).child(h)),
                    ),
            )
            .child(self.control(f, t, cx))
    }

    fn account(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let gh = cx.try_global::<crate::account::GithubState>();
        let login = gh.and_then(|g| g.account.as_ref().map(|a| a.login.clone()));
        let code = gh.and_then(|g| g.pending.as_ref().map(|p| p.user_code.clone()));
        let status = gh.and_then(|g| g.status.clone());
        let button = |id: &'static str, text: &'static str, action: Box<dyn gpui::Action>| {
            seg(t, id.into(), text, false)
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
            .py(px(10.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(div().text_color(t.fg).child(line))
            .child(
                div()
                    .flex()
                    .gap(px(6.))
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
            .children(status.map(|s| div().text_size(px(11.)).text_color(t.faint).child(s)))
    }
}

/// One cell of a segmented control; `on` is drawn inverted.
fn seg(t: &Theme, id: SharedString, text: &str, on: bool) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(22.))
        .px(px(8.))
        .flex()
        .items_center()
        .border_1()
        .border_color(t.line)
        .cursor_pointer()
        .when(on, |d| d.bg(t.fg))
        .when(!on, |d| d.hover(|d| d.bg(t.highlight)))
        .child(label(text.to_string(), if on { t.bg } else { t.muted }))
}

/// Like [`seg`], but "on" uses the accent (toggle ON).
fn seg_accent(t: &Theme, id: SharedString, text: &str, on: bool) -> Stateful<gpui::Div> {
    if !on {
        return seg(t, id, text, false);
    }
    div()
        .id(id)
        .h(px(22.))
        .px(px(8.))
        .flex()
        .items_center()
        .border_1()
        .border_color(t.accent)
        .bg(t.accent)
        .child(label(text.to_string(), t.accent_ink))
}

impl Focusable for SettingsPane {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for SettingsPane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        let mono = AppSettings::get(cx).ui.mono_size;
        let problem: Option<SharedString> = self
            .error
            .clone()
            .or_else(|| AppSettings::problem(cx).map(Into::into));
        let titles = SECTIONS
            .iter()
            .map(|s| s.title)
            .chain(std::iter::once("ACCOUNT"))
            .enumerate()
            .collect::<Vec<_>>();
        let edit_link = |id: &'static str| {
            div()
                .id(id)
                .cursor_pointer()
                .text_color(t.accent)
                .hover(|d| d.text_color(t.fg))
                .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenSettingsFile), cx))
                .child(label("edit settings.toml", t.accent))
        };
        let mut sections: Vec<gpui::AnyElement> = Vec::new();
        for (i, sec) in SECTIONS.iter().enumerate() {
            let rows: Vec<_> = sec
                .fields
                .iter()
                .map(|f| self.row(f, &t, cx).into_any_element())
                .collect();
            sections.push(
                div()
                    .id(("settings-section", i))
                    .pt(px(if i == 0 { 0. } else { 28. }))
                    .child(section_head(&t, i + 1, sec.title, sec.hint))
                    .children(rows)
                    .into_any_element(),
            );
        }
        sections.push(
            div()
                .id("settings-account")
                .pt(px(28.))
                .pb(px(48.))
                .child(section_head(&t, SECTIONS.len() + 1, "ACCOUNT", None))
                .child(self.account(&t, cx))
                .into_any_element(),
        );
        div()
            .id("settings-pane")
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .bg(t.bg)
            .font_family(FONT_MONO)
            .text_size(px(mono))
            .child(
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
                            .h(px(30.))
                            .px(px(12.))
                            .flex()
                            .items_center()
                            .border_b_1()
                            .border_color(t.line)
                            .child(label("settings", t.muted)),
                    )
                    .children(titles.into_iter().map(|(i, title)| {
                        let on = i == self.active;
                        div()
                            .id(("settings-nav", i))
                            .h(px(28.))
                            .px(px(12.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .cursor_pointer()
                            .when(on, |d| d.bg(t.fg))
                            .when(!on, |d| d.hover(|d| d.bg(t.highlight)))
                            .on_click(cx.listener(move |this, _, _, cx| this.jump(i, cx)))
                            .child(label(
                                format!("{:02}", i + 1),
                                if on { t.bg } else { t.faint },
                            ))
                            .child(label(title, if on { t.bg } else { t.muted }))
                    }))
                    .child(div().flex_1())
                    .child(
                        div()
                            .p(px(12.))
                            .border_t_1()
                            .border_color(t.line)
                            .child(edit_link("settings-edit-file")),
                    ),
            )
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
                            .px(px(24.))
                            .py(px(8.))
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .border_b_1()
                            .border_color(t.red)
                            .text_color(t.red)
                            .child(div().flex_1().child(p))
                            .child(edit_link("settings-edit-file-banner"))
                    }))
                    .child(
                        div()
                            .id("settings-form")
                            .flex_1()
                            .min_h(px(0.))
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .px(px(24.))
                            .pt(px(20.))
                            .children(sections.into_iter().map(|s| div().max_w(px(760.)).child(s))),
                    ),
            )
    }
}

fn section_head(t: &Theme, n: usize, title: &str, hint: Option<&'static str>) -> impl IntoElement {
    div()
        .pb(px(6.))
        .border_b_1()
        .border_color(t.line_strong)
        .flex()
        .items_baseline()
        .gap(px(8.))
        .child(label(format!("{n:02}/"), t.accent))
        .child(label(title.to_string(), t.fg))
        .children(hint.map(|h| div().text_size(px(11.)).text_color(t.faint).child(h)))
}
