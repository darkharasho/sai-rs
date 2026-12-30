//! The question rail: a short dash per user message down the transcript's
//! right edge. The dashes sit in a tight stack; while the transcript
//! scrolls (or the pointer is on the rail) the ones around the reading
//! position spread out and lengthen, then settle back. Hover a dash for its
//! question, click it to jump there.
//!
//! The rail is a view of its own, so its animation frames don't rebuild
//! the transcript.

use std::time::{Duration, Instant};

use gpui::{Context, Entity, ListOffset, ListState, Rgba, Window, div, prelude::*, px};
use sai_chat::Item;
use sai_theme::{Theme, space};
use sai_ui::TypeExt;

use super::{ChatView, TranscriptPane};

/// The rail's width; the transcript keeps this much clear on its right.
pub(super) const RAIL_W: f32 = 26.;
/// Dash pitch at rest and at the centre of the open part.
const REST_GAP: f32 = 4.;
const OPEN_GAP: f32 = 16.;
/// How many dashes either side of the reading position open up (the
/// spread of the bell curve, in dashes).
const REACH: f32 = 2.5;
/// How long after the last scroll the rail starts settling.
const SETTLE_AFTER: Duration = Duration::from_millis(900);
/// Dash length at rest, the extra at full open, and the current one's extra.
const DASH: f32 = 5.;
const DASH_OPEN: f32 = 9.;
const DASH_HERE: f32 = 3.;
/// Space kept clear at the rail's top and bottom.
const EDGE: f32 = 12.;

pub(super) struct QuestionRail {
    pub(super) chat: gpui::WeakEntity<ChatView>,
    pub(super) pane: gpui::WeakEntity<TranscriptPane>,
    pub(super) list: ListState,
    /// User messages as (item index, first line), for one chat and item count.
    users: Vec<(usize, String)>,
    users_key: (String, usize),
    /// Reading position in questions (2.5 = halfway from the 3rd to the 4th).
    focus: Option<f32>,
    /// 0 at rest, 1 fully open.
    energy: f32,
    widths: Vec<f32>,
    last_scroll: Option<Instant>,
    last_frame: Option<Instant>,
    hover_rail: bool,
    hover_tick: Option<usize>,
}

impl QuestionRail {
    pub(super) fn new(
        chat: gpui::WeakEntity<ChatView>,
        pane: gpui::WeakEntity<TranscriptPane>,
        list: ListState,
    ) -> Self {
        Self {
            chat,
            pane,
            list,
            users: Vec::new(),
            users_key: (String::new(), usize::MAX),
            focus: None,
            energy: 0.,
            widths: Vec::new(),
            last_scroll: None,
            last_frame: None,
            hover_rail: false,
            hover_tick: None,
        }
    }

    /// The transcript scrolled.
    pub(super) fn scrolled(&mut self, cx: &mut Context<Self>) {
        self.last_scroll = Some(Instant::now());
        cx.notify();
    }

    fn refresh_users(&mut self, cx: &mut Context<Self>) {
        let Some(chat) = self.chat.upgrade() else {
            self.users.clear();
            return;
        };
        let chat = chat.read(cx);
        let key = (
            chat.chat.chat_id.clone(),
            chat.core(cx).transcript.items.len(),
        );
        if key == self.users_key {
            return;
        }
        let switched = key.0 != self.users_key.0;
        self.users = chat
            .core(cx)
            .transcript
            .items
            .iter()
            .enumerate()
            .filter_map(|(ix, item)| match item {
                // Not a question of the user's.
                _ if sai_chat::restart::label(item).is_some() => None,
                Item::User(text) if sai_chat::peer::parse(text).is_some() => None,
                Item::User(text) => Some((ix, first_line(text))),
                _ => None,
            })
            .collect();
        self.users_key = key;
        if switched {
            self.focus = None;
            self.energy = 0.;
            self.hover_tick = None;
        }
        self.widths.resize(self.users.len(), DASH);
    }

    /// Where the top of the transcript is, in questions; the last one
    /// once the transcript is scrolled to its end.
    fn read_position(&self) -> f32 {
        if self.list.is_scrolled_to_end() == Some(true) {
            return self.users.len().saturating_sub(1) as f32;
        }
        self.top_position()
    }

    /// Where the top of the transcript is, in questions.
    fn top_position(&self) -> f32 {
        let ixs: Vec<usize> = self.users.iter().map(|(ix, _)| *ix).collect();
        let top = self.list.logical_scroll_top();
        let frac = self
            .list
            .bounds_for_item(top.item_ix)
            .map(|b| f32::from(top.offset_in_item) / f32::from(b.size.height).max(1.))
            .unwrap_or(0.)
            .clamp(0., 1.);
        read_position(&ixs, top.item_ix as f32 + frac)
    }

    /// Jump to the previous (`back`) or next question from the top of the
    /// transcript. Called from the chat view's own action handler, so it
    /// can't read the chat view: it uses the questions from the last draw.
    pub(super) fn step(&mut self, back: bool, cx: &mut Context<Self>) {
        if let Some(i) = step_target(self.top_position(), self.users.len(), back) {
            self.jump(i, cx);
        }
    }

    fn jump(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(&(ix, _)) = self.users.get(i) else {
            return;
        };
        self.list.scroll_to(ListOffset {
            item_ix: ix,
            offset_in_item: px(0.),
        });
        if let Some(pane) = self.pane.upgrade() {
            pane.update(cx, |_, cx| cx.notify());
        }
        self.scrolled(cx);
    }
}

/// The first line of a user message, without sent comments and
/// attachments, cut to fit a tooltip.
fn first_line(text: &str) -> String {
    let (_, rest) = sai_chat::comments::split(text);
    let (rest, _) = sai_chat::attachments::split(rest);
    let line = rest
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let mut out: String = line.chars().take(72).collect();
    if line.chars().count() > 72 {
        out.push('…');
    }
    out
}

/// The reading position in questions, for a transcript scrolled to item
/// `at` (fractional: 7.5 is halfway through item 7): the index of the last
/// question at or above it, plus how far it is towards the next one.
fn read_position(user_ixs: &[usize], at: f32) -> f32 {
    let Some(k) = user_ixs.iter().rposition(|&ix| ix as f32 <= at) else {
        return 0.;
    };
    let Some(&next) = user_ixs.get(k + 1) else {
        return k as f32;
    };
    let from = user_ixs[k] as f32;
    k as f32 + ((at - from) / (next as f32 - from)).clamp(0., 1.)
}

/// The question to step to from reading position `pos` among `n`: back
/// goes to the top of the current question if it's scrolled past, else the
/// one before; forward goes to the next.
fn step_target(pos: f32, n: usize, back: bool) -> Option<usize> {
    if n == 0 {
        return None;
    }
    let k = (pos + 0.001).floor().max(0.) as usize;
    let to = if back {
        if pos - k as f32 > 0.001 {
            k
        } else {
            k.checked_sub(1)?
        }
    } else {
        k + 1
    };
    (to < n).then_some(to)
}

/// How open dash `i` is (0..1) for a reading position and rail energy.
fn openness(i: f32, focus: f32, energy: f32) -> f32 {
    let d = i - focus;
    energy * (-(d * d) / (2. * REACH * REACH)).exp()
}

/// Each dash's top, for `n` dashes on a rail `height` tall: the stack is
/// centred and kept inside the rail.
fn layout(n: usize, focus: f32, energy: f32, height: f32) -> Vec<f32> {
    let mut gaps: Vec<f32> = (0..n.saturating_sub(1))
        .map(|i| REST_GAP + (OPEN_GAP - REST_GAP) * openness(i as f32 + 0.5, focus, energy))
        .collect();
    // A long chat squeezes the whole stack to fit the rail.
    let room = (height - 2. * EDGE).max(0.);
    let mut total: f32 = gaps.iter().sum();
    if total > room && total > 0. {
        let k = room / total;
        gaps.iter_mut().for_each(|g| *g *= k);
        total = room;
    }
    let top = (height / 2. - total / 2.)
        .min(height - EDGE - total)
        .max(EDGE);
    let mut y = top;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        out.push(y);
        if let Some(g) = gaps.get(i) {
            y += g;
        }
    }
    out
}

/// Ease `from` towards `to` by `rate` per 60th of a second.
fn ease(from: f32, to: f32, rate: f32, dt: f32) -> f32 {
    from + (to - from) * (1. - (1. - rate).powf(dt * 60.))
}

impl Render for QuestionRail {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh_users(cx);
        let n = self.users.len();
        let rail = div()
            .id("question-rail")
            .absolute()
            .top_0()
            .bottom_0()
            .right_0()
            .w(px(RAIL_W));
        if n < 2 {
            self.last_frame = None;
            return rail;
        }
        let t = *cx.global::<Theme>();
        let now = Instant::now();
        let dt = self
            .last_frame
            .map(|f| (now - f).min(Duration::from_millis(50)).as_secs_f32())
            .unwrap_or(1. / 60.);

        let target = self.read_position();
        // Under the pointer the stack holds still, so the dash you aim at
        // stays put through clicks; it catches up when the pointer leaves.
        let focus = match self.focus {
            Some(f) if self.hover_rail => f,
            Some(f) => ease(f, target, 0.25, dt),
            None => target,
        };
        self.focus = Some(focus);
        let scrolling = self
            .last_scroll
            .is_some_and(|s| now.duration_since(s) < SETTLE_AFTER);
        let goal_energy = if self.hover_rail || scrolling { 1. } else { 0. };
        self.energy = ease(
            self.energy,
            goal_energy,
            if goal_energy > 0. { 0.18 } else { 0.06 },
            dt,
        );
        let height = f32::from(self.list.viewport_bounds().size.height);
        let ys = layout(n, focus, self.energy, height);
        let here = ((target + 0.02).floor() as usize).min(n - 1);

        // Keep drawing until everything settles (and through the settle
        // delay after a scroll), not while the pointer just rests here.
        let mut moving = scrolling
            || (self.energy - goal_energy).abs() > 0.002
            || (!self.hover_rail && (focus - target).abs() > 0.002);
        for i in 0..n {
            let open = openness(i as f32, focus, self.energy);
            let goal = DASH + DASH_OPEN * open + if i == here { DASH_HERE } else { 0. };
            let w = ease(self.widths[i], goal, 0.3, dt);
            moving |= (w - goal).abs() > 0.05;
            self.widths[i] = w;
        }
        if moving {
            self.last_frame = Some(now);
            window.request_animation_frame();
        } else {
            self.last_frame = None;
        }

        let ticks = (0..n).map(|i| {
            let open = openness(i as f32, focus, self.energy);
            let color = if i == here {
                t.accent
            } else {
                Rgba {
                    a: 0.16 + 0.42 * open,
                    ..t.fg
                }
            };
            div()
                .id(("question-tick", i))
                .absolute()
                .top(px(ys[i] - 3.))
                .right(px(5.))
                .h(px(7.))
                .w(px(20.))
                .flex()
                .items_center()
                .justify_end()
                .cursor_pointer()
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    if *hovered {
                        this.hover_tick = Some(i);
                    } else if this.hover_tick == Some(i) {
                        this.hover_tick = None;
                    }
                    cx.notify();
                }))
                .on_click(cx.listener(move |this, _, _, cx| this.jump(i, cx)))
                .child(div().h(px(1.)).w(px(self.widths[i])).bg(color))
        });
        let tip = self.hover_tick.filter(|&i| i < n).map(|i| {
            div()
                .absolute()
                .top(px(ys[i] - 12.))
                .right(px(RAIL_W + 4.))
                .px(px(space::S))
                .py(px(space::XS))
                .flex()
                .items_center()
                .gap(px(space::XS))
                .bg(t.raised)
                .border_1()
                .border_color(t.line_strong)
                .whitespace_nowrap()
                .child(
                    div()
                        .caption(&t)
                        .text_color(t.faint)
                        .child(format!("{}/{n}", i + 1)),
                )
                .child(
                    div()
                        .body(&t)
                        .text_color(t.fg)
                        .child(self.users[i].1.clone()),
                )
        });
        rail.on_hover(cx.listener(|this, hovered: &bool, _, cx| {
            this.hover_rail = *hovered;
            if !*hovered {
                // Settle from now, not from the last scroll.
                this.last_scroll = Some(Instant::now());
            }
            cx.notify();
        }))
        .children(ticks)
        .children(tip)
    }
}

/// Wire a rail to the transcript list's scrolling.
pub(super) fn follow_scroll(list: &ListState, rail: &Entity<QuestionRail>) {
    let rail = rail.downgrade();
    list.set_scroll_handler(move |_, _, cx| {
        if let Some(rail) = rail.upgrade() {
            rail.update(cx, |r, cx| r.scrolled(cx));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_position_between_questions() {
        let ixs = [0, 4, 10];
        assert_eq!(read_position(&ixs, 0.), 0.);
        assert_eq!(read_position(&ixs, 2.), 0.5);
        assert_eq!(read_position(&ixs, 4.), 1.);
        assert_eq!(read_position(&ixs, 7.), 1.5);
        // Past the last question stays on it.
        assert_eq!(read_position(&ixs, 30.), 2.);
        // Above the first question (a transcript starting with a reply).
        assert_eq!(read_position(&[3, 5], 1.), 0.);
    }

    #[test]
    fn stack_is_tight_at_rest_and_opens_around_focus() {
        let rest = layout(10, 4., 0., 400.);
        assert!(
            rest.windows(2)
                .all(|w| (w[1] - w[0] - REST_GAP).abs() < 1e-4)
        );
        // Centred.
        let mid = (rest[0] + rest[9]) / 2.;
        assert!((mid - 200.).abs() < 1e-3);

        let open = layout(10, 4., 1., 400.);
        let gap = |ys: &[f32], i: usize| ys[i + 1] - ys[i];
        assert!(gap(&open, 4) > gap(&open, 0));
        assert!(gap(&open, 4) > OPEN_GAP * 0.9);
    }

    #[test]
    fn long_stack_stays_inside_the_rail() {
        let ys = layout(200, 100., 1., 300.);
        assert!(ys[0] >= EDGE - 1e-3);
        assert!(ys[199] <= 300. - EDGE + 1e-3);
    }

    #[test]
    fn steps_between_questions() {
        // At the top of question 2.
        assert_eq!(step_target(2., 5, true), Some(1));
        assert_eq!(step_target(2., 5, false), Some(3));
        // Partway through question 2: back returns to its top.
        assert_eq!(step_target(2.4, 5, true), Some(2));
        assert_eq!(step_target(2.4, 5, false), Some(3));
        // Ends.
        assert_eq!(step_target(0., 5, true), None);
        assert_eq!(step_target(4., 5, false), None);
        assert_eq!(step_target(0., 0, false), None);
    }

    #[test]
    fn first_line_skips_blank_lines_and_cuts() {
        assert_eq!(first_line("\n\n  hello there\nmore"), "hello there");
        let long = "x".repeat(100);
        assert_eq!(first_line(&long).chars().count(), 73);
    }
}
