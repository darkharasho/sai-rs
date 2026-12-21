//! Fuzzy picker overlay, used for the command palette and quick open.

use gpui::{
    Action, App, Context, Entity, EventEmitter, FocusHandle, Focusable, MouseButton,
    ScrollStrategy, SharedString, Subscription, UniformListScrollHandle, Window, div, prelude::*,
    px, uniform_list,
};
use sai_theme::{Theme, space};
use sai_ui::TypeExt;
use sai_ui::{InputEvent, TextInput, fuzzy, keycap, label};

use crate::actions::{Dismiss, SelectNext, SelectPrev, humanize};

pub struct Command {
    pub action: Box<dyn Action>,
    pub title: SharedString,
    pub id: SharedString,
    pub keys: Option<SharedString>,
}

pub enum PaletteEvent {
    /// Index into the items the picker was created with.
    Confirm(usize),
    Dismiss,
}

pub struct CommandPalette {
    input: Entity<TextInput>,
    commands: Vec<Command>,
    max_results: usize,
    /// (index into commands, matched char positions in title)
    matches: Vec<(usize, Vec<usize>)>,
    selected: usize,
    scroll: UniformListScrollHandle,
    _sub: Subscription,
}

impl EventEmitter<PaletteEvent> for CommandPalette {}

/// Actions that only make sense inside a specific widget.
fn hidden(name: &str) -> bool {
    name.starts_with("input::")
        || name.starts_with("palette::")
        || name == "zed::NoAction"
        || name.ends_with("::NoAction")
        || name.ends_with("::Unbind")
        || name == "workspace::CommandPalette"
}

impl CommandPalette {
    /// Collect commands while focus is still where the user was, so key hints
    /// and availability match that context.
    pub fn action(&self, ix: usize) -> Option<Box<dyn Action>> {
        self.commands.get(ix).map(|c| c.action.boxed_clone())
    }

    pub fn collect(window: &Window, cx: &App) -> Vec<Command> {
        let os = cx.platform_info().os;
        let mut out: Vec<Command> = window
            .available_actions(cx)
            .into_iter()
            .filter(|a| !hidden(a.name()))
            .map(|action| {
                let keys = window
                    .highest_precedence_binding_for_action(action.as_ref())
                    .map(|b| {
                        b.keystrokes()
                            .iter()
                            .map(|k| k.display(os).to_string())
                            .collect::<Vec<_>>()
                            .join(" ")
                            .into()
                    });
                Command {
                    title: humanize(action.name()).into(),
                    id: action.name().into(),
                    keys,
                    action,
                }
            })
            .collect();
        out.sort_by(|a, b| a.title.cmp(&b.title));
        out
    }

    /// Generic picker: `items` reuse [`Command`] with a placeholder action.
    pub fn with_placeholder(
        commands: Vec<Command>,
        placeholder: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| TextInput::new(placeholder.to_string(), cx));
        let sub = cx.subscribe_in(&input, window, |this, _, ev, window, cx| match ev {
            InputEvent::Changed => this.refilter(cx),
            InputEvent::Submit | InputEvent::SubmitAlt => this.confirm(window, cx),
        });
        let mut this = Self {
            input,
            commands,
            max_results: 2000,
            matches: Vec::new(),
            selected: 0,
            scroll: UniformListScrollHandle::new(),
            _sub: sub,
        };
        this.refilter(cx);
        this
    }

    /// Replace the items (they finished loading), keeping what's typed.
    pub fn set_items(&mut self, commands: Vec<Command>, cx: &mut Context<Self>) {
        let keep = self.matches.get(self.selected).map(|(i, _)| *i);
        let title = keep
            .and_then(|i| self.commands.get(i))
            .map(|c| c.title.clone());
        self.commands = commands;
        self.refilter(cx);
        // Don't move the selection out from under the user.
        if let Some(title) = title
            && let Some(pos) = self
                .matches
                .iter()
                .position(|(i, _)| self.commands[*i].title == title)
        {
            self.selected = pos;
        }
    }

    pub fn set_placeholder(&mut self, text: &str, cx: &mut Context<Self>) {
        self.input
            .update(cx, |i, cx| i.set_placeholder(text.to_string(), cx));
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        let q = self.input.read(cx).text().to_string();
        let mut scored: Vec<(i32, usize, Vec<usize>)> = self
            .commands
            .iter()
            .enumerate()
            .filter_map(|(i, c)| {
                let by_title = fuzzy::score(&q, &c.title);
                let by_id = fuzzy::score(&q, &c.id).map(|(s, _)| (s - 2, Vec::new()));
                match (by_title, by_id) {
                    (Some(a), Some(b)) => Some(if a.0 >= b.0 { a } else { b }),
                    (a, b) => a.or(b),
                }
                .map(|(s, pos)| (s, i, pos))
            })
            .collect();
        if !q.is_empty() {
            scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        }
        scored.truncate(self.max_results);
        self.matches = scored.into_iter().map(|(_, i, p)| (i, p)).collect();
        self.selected = 0;
        cx.notify();
    }

    fn select_prev(&mut self, _: &SelectPrev, _: &mut Window, cx: &mut Context<Self>) {
        if !self.matches.is_empty() {
            self.selected = (self.selected + self.matches.len() - 1) % self.matches.len();
            self.scroll
                .scroll_to_item(self.selected, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        if !self.matches.is_empty() {
            self.selected = (self.selected + 1) % self.matches.len();
            self.scroll
                .scroll_to_item(self.selected, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn dismiss(&mut self, _: &Dismiss, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(PaletteEvent::Dismiss);
    }

    fn confirm(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        match self.matches.get(self.selected) {
            Some((i, _)) => cx.emit(PaletteEvent::Confirm(*i)),
            None => cx.emit(PaletteEvent::Dismiss),
        }
    }
}

impl Focusable for CommandPalette {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

/// Title with matched characters in the accent colour.
fn highlighted(title: &str, positions: &[usize], t: &Theme, selected: bool) -> impl IntoElement {
    let base = if selected { t.fg } else { t.muted };
    let mut row = div().flex();
    let mut run = String::new();
    let mut run_hit = false;
    let flush = |row: gpui::Div, run: &mut String, hit: bool| {
        if run.is_empty() {
            return row;
        }
        let text = std::mem::take(run);
        row.child(
            div()
                .text_color(if hit { t.accent } else { base })
                .child(text),
        )
    };
    for (i, c) in title.chars().enumerate() {
        let hit = positions.contains(&i);
        if hit != run_hit {
            row = flush(row, &mut run, run_hit);
            run_hit = hit;
        }
        run.push(c);
    }
    flush(row, &mut run, run_hit)
}

impl Render for CommandPalette {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        let count = self.matches.len();
        let selected = self.selected;
        div()
            .key_context("CommandPalette")
            .on_action(cx.listener(Self::select_prev))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::dismiss))
            .w(px(560.))
            .max_h(px(420.))
            .flex()
            .flex_col()
            .bg(t.surface)
            .border_1()
            .border_color(t.line_strong)
            .body(&t)
            .child(
                div()
                    .flex_none()
                    .h(px(t.ty.control() + 8.))
                    .px(px(space::M))
                    .flex()
                    .items_center()
                    .gap(px(space::S))
                    .border_b_1()
                    .border_color(t.line)
                    .child(label(&t, ">", t.accent))
                    .child(
                        div()
                            .flex_1()
                            .line_height(px(t.ty.prose_line()))
                            .text_color(t.fg)
                            .child(self.input.clone()),
                    )
                    .child(label(&t, format!("{count}"), t.faint)),
            )
            .child(
                uniform_list(
                    "palette-items",
                    count,
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        range
                            .map(|ix| {
                                let (ci, pos) = &this.matches[ix];
                                let c = &this.commands[*ci];
                                let on = ix == selected;
                                div()
                                    .id(ix)
                                    .w_full()
                                    .h(px(t.ty.row()))
                                    .px(px(space::M))
                                    .flex()
                                    .items_center()
                                    .gap(px(space::S))
                                    .when(on, |d| {
                                        d.bg(t.highlight).border_l_2().border_color(t.accent)
                                    })
                                    // The pointer moves the one highlight (keyboard input
                                    // suppresses hover until the mouse moves again).
                                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                        if *hovered && this.selected != ix {
                                            this.selected = ix;
                                            cx.notify();
                                        }
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, window, cx| {
                                            this.selected = ix;
                                            this.confirm(window, cx);
                                        }),
                                    )
                                    .child(div().flex_1().child(highlighted(&c.title, pos, &t, on)))
                                    .child(
                                        div().caption(&t).text_color(t.faint).child(c.id.clone()),
                                    )
                                    .children(c.keys.clone().map(|k| keycap(&t, k)))
                            })
                            .collect()
                    }),
                )
                .track_scroll(&self.scroll)
                .h(px((count.min(12) as f32) * 28.))
                .when(count == 0, |d| d.h(px(0.))),
            )
            .when(count == 0, |d| {
                d.child(
                    div()
                        .p(px(space::M))
                        .text_color(t.faint)
                        .child("No matches"),
                )
            })
    }
}
