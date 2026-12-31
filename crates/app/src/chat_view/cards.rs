//! Transcript items: activity runs, tool calls, approvals, questions,
//! errors and notices.

use gpui::{AnyElement, App, Context, SharedString, Window, div, prelude::*, px};
use sai_chat::{ApprovalState, Item, Question, ToolStatus, peer, providers, restart};
use sai_theme::{Theme, space};
use sai_ui::TypeExt;
use sai_ui::{Icon, caret, icon};
use sai_ui::{keycap, label};

use super::{ChatView, footer::capitalize, watch::is_watch};

/// Width of the speaker column left of each message.
// Fits the longest speaker label, ANTIGRAVITY, on one line.
const GUTTER: f32 = 84.;

/// When a message was sent, for its left margin: the time, and the day when
/// that isn't today.
fn sent_label(at: u64, now: &jiff::Zoned) -> Option<(String, Option<String>)> {
    let at = jiff::Timestamp::from_second(at.try_into().ok()?)
        .ok()?
        .to_zoned(now.time_zone().clone());
    let day = if at.date() == now.date() {
        None
    } else if at.year() == now.year() {
        Some("%b %-d")
    } else {
        Some("%b %-d %Y")
    };
    Some((
        at.strftime("%-I:%M %p").to_string(),
        day.map(|f| at.strftime(f).to_string()),
    ))
}

pub(super) fn is_activity(item: &Item) -> bool {
    match item {
        // CI cards stand on their own instead of folding into a run.
        Item::Tool { name, .. } => !is_watch(name),
        Item::Thinking(_) => true,
        _ => false,
    }
}

/// First item of the activity run containing `ix`.
pub(super) fn run_start(items: &[Item], ix: usize) -> usize {
    let mut i = ix;
    while i > 0 && is_activity(&items[i - 1]) {
        i -= 1;
    }
    i
}

/// One past the last item of the activity run starting at `head`.
fn run_end(items: &[Item], head: usize) -> usize {
    let mut i = head;
    while i < items.len() && is_activity(&items[i]) {
        i += 1;
    }
    i
}

/// Lines of an injected message shown while it waits.
const INJECTED_LINES: usize = 6;

impl ChatView {
    /// Messages injected into the running turn that the agent hasn't read
    /// yet, under the transcript: dimmed, marked, in the order sent. Each
    /// moves into the transcript as a normal message where it's read.
    pub(super) fn injected_rows(&self, t: &Theme, cx: &App) -> Option<AnyElement> {
        let injected = &self.core(cx).transcript.injected;
        if injected.is_empty() {
            return None;
        }
        Some(
            div()
                .flex_none()
                .pb(px(space::S))
                .children(injected.iter().map(|text| {
                    if let Some(says) = restart::says(text) {
                        return waiting_note(t, says);
                    }
                    let (sent, rest) = sai_chat::comments::split(peer::body(text));
                    let (rest, attached) = sai_chat::attachments::split(rest);
                    let lines: Vec<&str> = rest.trim().lines().collect();
                    let mut shown = lines
                        .iter()
                        .take(INJECTED_LINES)
                        .copied()
                        .collect::<Vec<_>>()
                        .join("\n");
                    if lines.len() > INJECTED_LINES {
                        shown.push_str(" …");
                    }
                    let mut extras = Vec::new();
                    if !sent.is_empty() {
                        extras.push(plural(sent.len(), "comment"));
                    }
                    if !attached.is_empty() {
                        extras.push(plural(attached.len(), "file"));
                    }
                    let mut note = "read at the agent's next step".to_string();
                    for e in extras {
                        note.push_str(" · ");
                        note.push_str(&e);
                    }
                    div()
                        .w_full()
                        .px(px(space::XL))
                        .pt(px(space::M))
                        .flex()
                        .child(div().flex_none().w(px(GUTTER)).pt(px(space::XXS)).child(
                            match peer::parse(text) {
                                Some(_) => label(t, "Peer", t.blue),
                                None => label(t, "You", t.faint),
                            },
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .pl(px(space::M))
                                .border_l_2()
                                .border_color(t.line)
                                .flex()
                                .flex_col()
                                .gap(px(space::XS))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(space::S))
                                        .child(label(t, "Injected", t.accent))
                                        .child(div().caption(t).text_color(t.faint).child(note)),
                                )
                                .when(!shown.is_empty(), |d| {
                                    d.child(div().body(t).text_color(t.muted).child(shown))
                                }),
                        )
                }))
                .into_any_element(),
        )
    }
}

/// What sai-rs told the agent around a restart, not read yet: the card it
/// becomes (`restart_card`), with no speaker.
fn waiting_note(t: &Theme, says: &'static str) -> gpui::Div {
    div()
        .w_full()
        .px(px(space::XL))
        .pt(px(space::M))
        .flex()
        .child(div().flex_none().w(px(GUTTER)))
        .child(
            div()
                .min_w(px(0.))
                .px(px(space::S))
                .py(px(space::XS))
                .flex()
                .items_center()
                .gap(px(space::S))
                .border_1()
                .border_color(t.line)
                .caption(t)
                .text_color(t.muted)
                .child(icon(t, Icon::Reload).text_color(t.accent))
                .child(div().min_w(px(0.)).truncate().child(says))
                .child(div().flex_none().text_color(t.faint).child("not read yet")),
        )
}

fn plural(n: usize, what: &str) -> String {
    if n == 1 {
        format!("1 {what}")
    } else {
        format!("{n} {what}s")
    }
}

/// Output hanging off its item by delta's ⎿ connector, with a "+N lines"
/// note when it's cut short.
fn connector(t: &Theme, body: gpui::Div, more: Option<usize>) -> gpui::Div {
    div()
        .flex()
        .gap(px(space::S))
        .pl(px(space::XS))
        .child(div().flex_none().text_color(t.faint).child("⎿"))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .child(body)
                .when_some(more, |d, n| {
                    d.child(
                        div()
                            .text_color(t.faint)
                            .child(format!("… +{n} lines (click to expand)")),
                    )
                }),
        )
}

impl ChatView {
    fn toggle_run(&mut self, head: usize, cx: &mut Context<Self>) {
        if !self.chat.open_runs.remove(&head) {
            self.chat.open_runs.insert(head);
        }
        self.list.splice(head..head + 1, 1);
        cx.notify();
    }

    pub(super) fn toggle(&mut self, ix: usize, cx: &mut Context<Self>) {
        if !self.chat.expanded.remove(&ix) {
            self.chat.expanded.insert(ix);
        }
        // Items inside a run draw from the run's first item.
        let head = if self
            .core(cx)
            .transcript
            .items
            .get(ix)
            .is_some_and(is_activity)
        {
            run_start(&self.core(cx).transcript.items, ix)
        } else {
            ix
        };
        self.list.splice(head..head + 1, 1);
        cx.notify();
    }

    pub(super) fn render_item(
        &mut self,
        ix: usize,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = *cx.global::<Theme>();
        let Some(item) = self.core(cx).transcript.items.get(ix) else {
            return div().into_any_element();
        };
        let note = restart::label(item);
        if note.is_some() && restart::is_repeat(&self.core(cx).transcript.items, ix) {
            return div().into_any_element();
        }
        let user = matches!(item, Item::User(t) if peer::parse(t).is_none()) && note.is_none();
        let (speaker, body): (Option<(SharedString, gpui::Rgba)>, AnyElement) = if is_activity(item)
        {
            // A run of thinking and tool calls draws once, from its first item.
            if run_start(&self.core(cx).transcript.items, ix) != ix {
                return div().into_any_element();
            }
            (None, self.activity(ix, &t, cx))
        } else {
            match item {
                Item::Tool {
                    id, name, input, ..
                } if is_watch(name) => {
                    let (id, input) = (id.clone(), input.clone());
                    (None, self.watch_card(ix, &id, &input, &t, cx))
                }
                Item::User(text) if let Some(says) = note => {
                    let text = text.clone();
                    (None, self.restart_card(ix, says, text, &t, cx))
                }
                Item::User(text) if peer::parse(text).is_some() => {
                    let text = text.clone();
                    (
                        Some(("Peer".into(), t.blue)),
                        self.peer_message(ix, &text, &t, cx),
                    )
                }
                Item::User(_) => (Some(("You".into(), t.fg)), self.item_body(ix, cx)),
                Item::Assistant(_) => {
                    // Name the speaker once per turn: not again after another
                    // reply with only tool activity in between.
                    let again = self.core(cx).transcript.items[..ix]
                        .iter()
                        .rev()
                        .find(|i| !is_activity(i))
                        .is_some_and(|i| matches!(i, Item::Assistant(_)));
                    let speaker = (!again)
                        .then(|| (SharedString::from(self.core(cx).provider.label()), t.accent));
                    (speaker, self.item_body(ix, cx))
                }
                _ => (None, self.item_body(ix, cx)),
            }
        };
        // Hovering a message shows when it was sent, in place of the name.
        let sent = self
            .core(cx)
            .transcript
            .sent_at(ix)
            .and_then(|at| sent_label(at, &jiff::Zoned::now()));
        let group: SharedString = format!("sent-{ix}").into();
        let hides = sent.is_some();
        let row = div()
            .group(group.clone())
            .w_full()
            .px(px(space::XL))
            .when(user, |d| {
                // The band ends with the text (`user_body`'s width), not
                // the pane.
                d.max_w(px(GUTTER + 44. + t.ty.measure()))
                    .bg(t.raised)
                    .py(px(space::S))
                    .border_color(t.line)
                    .border_b_1()
                    .border_r_1()
                    .when(ix > 0, |d| d.border_t_1())
            })
            .when(!user, |d| d.pt(px(if ix == 0 { 18. } else { 12. })))
            .flex()
            .child(
                div()
                    .flex_none()
                    .w(px(GUTTER))
                    .pt(px(space::XXS))
                    .whitespace_nowrap()
                    .relative()
                    .children(speaker.map(|(name, color)| {
                        label(&t, name, color)
                            .when(hides, |d| d.group_hover(group.clone(), |s| s.opacity(0.)))
                    }))
                    .children(sent.map(|(time, day)| {
                        div()
                            .absolute()
                            .left_0()
                            .top(px(space::XXS))
                            .caption(&t)
                            .text_color(t.faint)
                            .opacity(0.)
                            .group_hover(group, |s| s.opacity(1.))
                            .child(time)
                            .children(day)
                    })),
            )
            .child(div().flex_1().min_w(px(0.)).child(body));
        // The gap above a band is padding on a wrapper: the list doesn't
        // count an item's own margin, which pulled the next row up under it.
        if user && ix > 0 {
            div()
                .w_full()
                .pt(px(space::M))
                .child(row)
                .into_any_element()
        } else {
            row.into_any_element()
        }
    }

    /// A message from another computer: which way it went and what it is,
    /// then its text beside a rule. A long one is cut short until opened.
    fn peer_message(&self, ix: usize, text: &str, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(m) = peer::parse(text) else {
            return div().into_any_element();
        };
        let open = self.chat.expanded.contains(&ix);
        let preview = peer::preview(m.body);
        let long = preview.is_some();
        let shown = match preview {
            Some(p) if !open => p,
            _ => m.body.to_string(),
        };
        let here = crate::link_host::meta_name(cx);
        div()
            .max_w(px(t.ty.measure()))
            .pl(px(space::M))
            .border_l_2()
            .border_color(t.blue)
            .flex()
            .flex_col()
            .gap(px(space::XS))
            .child(
                div()
                    .id(("peer", ix))
                    .flex()
                    .items_center()
                    .gap(px(space::S))
                    .caption(t)
                    .text_color(t.muted)
                    .when(long, |d| {
                        d.cursor_pointer()
                            .hover(|d| d.text_color(t.fg))
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle(ix, cx)))
                    })
                    .child(icon(t, Icon::Swap).text_color(t.blue))
                    .child(
                        div()
                            .min_w(px(0.))
                            .truncate()
                            .child(format!("{} → {here}", m.machine)),
                    )
                    .child(div().flex_none().text_color(t.faint).child(m.says))
                    .when(long, |d| d.child(caret(t, open).text_color(t.faint))),
            )
            .when(!shown.is_empty(), |d| {
                d.child(self.user_body(ix, &shown, t, t.ty.sm(), cx))
            })
            .into_any_element()
    }

    /// What sai-rs told the agent around a restart: one line (`says`), with
    /// the message (`text`) when open.
    fn restart_card(
        &self,
        ix: usize,
        says: &'static str,
        text: String,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.chat.expanded.contains(&ix);
        let card = div()
            .id(("resumed", ix))
            .min_w(px(0.))
            .max_w(px(t.ty.measure()))
            .px(px(space::S))
            .py(px(space::XS))
            .flex()
            .flex_col()
            .gap(px(space::XS))
            .border_1()
            .border_color(t.line)
            .cursor_pointer()
            .hover(|d| d.border_color(t.line_strong))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle(ix, cx)))
            .caption(t)
            .text_color(t.muted)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(space::S))
                    .child(icon(t, Icon::Reload).text_color(t.accent))
                    .child(says)
                    .child(caret(t, open).text_color(t.faint)),
            )
            .when(open, |d| d.child(div().text_color(t.faint).child(text)));
        // As wide as its text, not the column.
        div().flex().child(card).into_any_element()
    }

    /// The collapsed line for a run of thinking and tool calls, plus the
    /// items themselves when it's open.
    fn activity(&mut self, head: usize, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let items = &self.core(cx).transcript.items;
        let end = run_end(items, head);
        let open = self.chat.open_runs.contains(&head);
        let run = &items[head..end];
        let summary = capitalize(&sai_chat::comments::activity_summary(run));
        let failed = run
            .iter()
            .filter(|i| {
                matches!(
                    i,
                    Item::Tool {
                        status: ToolStatus::Failed,
                        ..
                    }
                )
            })
            .count();
        let background = run
            .iter()
            .filter(|i| {
                matches!(i, Item::Tool { id, .. } if self.core(cx).transcript.background_task(id).is_some())
            })
            .count();
        let line = div()
            .id(("activity", head))
            .min_h(px(22.))
            .flex()
            .items_center()
            .gap(px(space::S))
            .cursor_pointer()
            .caption(t)
            .text_color(t.muted)
            .hover(|d| d.text_color(t.fg))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_run(head, cx)))
            .child(div().text_color(t.faint).child(caret(t, open)))
            .child(if summary.is_empty() {
                "Working".to_string()
            } else {
                summary
            })
            .when(failed > 0, |d| {
                d.child(div().text_color(t.red).child(format!("· {failed} failed")))
            })
            .when(background > 0, |d| {
                d.child(
                    div()
                        .text_color(t.accent)
                        .child(format!("· {background} in background")),
                )
            });
        let mut col = div().flex().flex_col().gap(px(space::XS)).child(line);
        if open {
            for j in head..end {
                let body = self.item_body(j, cx);
                col = col.child(body);
            }
        }
        col.into_any_element()
    }

    /// An agent's multiple-choice question: options to click, or a reply
    /// typed in the composer.
    #[allow(clippy::too_many_arguments)]
    fn question_card(
        &self,
        ix: usize,
        id: &str,
        questions: &[Question],
        answers: Option<&[String]>,
        reply: Option<&str>,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pending = answers.is_none();
        let picks = self.chat.picks.get(id);
        let mut card = div()
            .border_1()
            .border_color(if pending { t.accent } else { t.line })
            .bg(t.surface)
            .p(px(space::S))
            .flex()
            .flex_col()
            .gap(px(space::S));
        for (qi, q) in questions.iter().enumerate() {
            let mut block = div().flex().flex_col().gap(px(space::XS)).child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(space::S))
                    .when(!q.header.is_empty(), |d| {
                        d.child(div().flex_none().child(label(
                            t,
                            q.header.clone(),
                            if pending { t.accent } else { t.muted },
                        )))
                    })
                    // flex_1 + min_w(0) let a long question wrap instead of
                    // running off the card.
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_color(if pending { t.fg } else { t.muted })
                            .child(q.question.clone()),
                    ),
            );
            if pending {
                let chosen = picks.and_then(|p| p.get(qi));
                for (oi, o) in q.options.iter().enumerate() {
                    let on = chosen.is_some_and(|c| c.contains(&oi));
                    let mark = match (q.multi_select, on) {
                        (true, true) => Icon::BoxChecked,
                        (true, false) => Icon::Box,
                        (false, true) => Icon::RadioOn,
                        (false, false) => Icon::Radio,
                    };
                    let qid = id.to_string();
                    block = block.child(
                        div()
                            .id(SharedString::from(format!("q-{ix}-{qi}-{oi}")))
                            .flex()
                            .items_start()
                            .gap(px(space::S))
                            .px(px(space::S))
                            .py(px(space::XS))
                            .cursor_pointer()
                            .when(on, |d| d.bg(t.highlight))
                            .hover(|d| d.bg(t.highlight))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.pick(&qid, qi, oi, cx)),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .h(px(t.ty.body_line()))
                                    .flex()
                                    .items_center()
                                    .text_color(if on { t.accent } else { t.faint })
                                    .child(icon(t, mark)),
                            )
                            // Label over its description, both wrapping.
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_color(if on { t.fg } else { t.muted })
                                            .child(o.label.clone()),
                                    )
                                    .when(!o.description.is_empty(), |d| {
                                        d.child(
                                            div().text_color(t.faint).child(o.description.clone()),
                                        )
                                    }),
                            ),
                    );
                }
            } else if let Some(a) = answers.and_then(|a| a.get(qi)).filter(|a| !a.is_empty()) {
                block = block.child(
                    div()
                        .body(t)
                        .min_w(px(0.))
                        .text_color(t.fg)
                        .child(format!("→ {a}")),
                );
            }
            card = card.child(block);
        }
        if pending {
            let lone = questions.len() == 1 && !questions[0].multi_select;
            let ready = questions
                .iter()
                .enumerate()
                .all(|(qi, _)| picks.and_then(|p| p.get(qi)).is_some_and(|c| !c.is_empty()));
            let (sid, kid) = (id.to_string(), id.to_string());
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(space::XS))
                    .when(!lone, |d| {
                        d.child(
                            div()
                                .id(("q-submit", ix))
                                .px(px(space::M))
                                .h(px(t.ty.row()))
                                .flex()
                                .items_center()
                                .when(ready, |d| {
                                    d.bg(t.accent).cursor_pointer().on_click(cx.listener(
                                        move |this, _, _, cx| this.submit_picks(sid.clone(), cx),
                                    ))
                                })
                                .when(!ready, |d| d.border_1().border_color(t.line))
                                .child(label(
                                    t,
                                    "Submit",
                                    if ready { t.accent_ink } else { t.faint },
                                )),
                        )
                    })
                    .child(
                        div()
                            .id(("q-skip", ix))
                            .px(px(space::M))
                            .h(px(t.ty.row()))
                            .flex()
                            .items_center()
                            .border_1()
                            .border_color(t.line_strong)
                            .cursor_pointer()
                            .hover(|d| d.bg(t.highlight))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.answer_question(kid.clone(), Vec::new(), None, cx)
                            }))
                            .child(label(t, "Skip", t.muted)),
                    )
                    .child(
                        div()
                            .caption(t)
                            .text_color(t.faint)
                            .child("or type a reply below"),
                    ),
            );
        } else if let Some(r) = reply {
            card = card.child(div().body(t).text_color(t.fg).child(format!("→ {r}")));
        } else if answers.is_some_and(|a| a.iter().all(String::is_empty)) {
            card = card.child(label(t, "Skipped", t.faint));
        }
        card.into_any_element()
    }

    fn item_body(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = *cx.global::<Theme>();
        let font_size = cx.global::<Theme>().ty.sm();
        let Some(item) = self.core(cx).transcript.items.get(ix) else {
            return div().into_any_element();
        };
        let expanded = self.chat.expanded.contains(&ix);
        match item {
            Item::User(text) => {
                let text = text.clone();
                self.user_body(ix, &text, &t, font_size, cx)
            }
            Item::Assistant(text) => {
                let text = text.clone();
                self.assistant_body(ix, &text, &t, font_size, cx)
            }
            Item::Thinking(text) if text.trim().is_empty() => div().into_any_element(),
            Item::Thinking(text) => {
                let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
                let shown: String = if expanded {
                    text.trim().to_string()
                } else {
                    lines.iter().take(2).copied().collect::<Vec<_>>().join("\n")
                };
                let more = (!expanded && lines.len() > 2).then(|| lines.len() - 2);
                div()
                    .id(("think", ix))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle(ix, cx)))
                    .body(&t)
                    .child(
                        div()
                            .flex()
                            .gap(px(space::S))
                            .text_color(t.faint)
                            .items_center()
                            .child(icon(&t, Icon::Brain))
                            .child(div().text_color(t.muted).child("Thought")),
                    )
                    .child(connector(
                        &t,
                        div().body(&t).text_color(t.muted).italic().child(shown),
                        more,
                    ))
                    .into_any_element()
            }
            Item::Tool {
                id,
                name,
                input,
                output,
                status,
            } => {
                let in_background = self.core(cx).transcript.background_task(id).is_some();
                let color = match status {
                    _ if in_background => t.accent,
                    ToolStatus::Running => t.accent,
                    ToolStatus::Done => t.green,
                    ToolStatus::Failed => t.red,
                };
                let summary = providers::summarize_input(name, input);
                // The file it reads or edits opens on click.
                let file = crate::file_refs::tool_file(name, input).map(|(p, line)| match line {
                    Some(n) => format!("{p}:{n}"),
                    None => p.to_string(),
                });
                // Output is capped (see `TOOL_OUTPUT_CAP`); take the last
                // lines from the end instead of splitting all of it.
                let out = output.trim_end();
                let line_count = if out.is_empty() {
                    0
                } else {
                    out.bytes().filter(|&b| b == b'\n').count() + 1
                };
                let show_output = !output.trim().is_empty()
                    && (expanded
                        || *status == ToolStatus::Running
                        || *status == ToolStatus::Failed);
                let tail: String = if expanded {
                    out.to_string()
                } else {
                    let start = out.rmatch_indices('\n').nth(5).map_or(0, |(i, _)| i + 1);
                    out[start..].to_string()
                };
                let more = (!expanded && line_count > 6).then(|| line_count - 6);
                div()
                    .body(&t)
                    .child(
                        div()
                            .id(("tool", ix))
                            .min_h(px(20.))
                            .flex()
                            .items_center()
                            .gap(px(space::S))
                            .cursor_pointer()
                            .hover(|d| d.bg(t.highlight))
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle(ix, cx)))
                            .child(div().flex_none().text_color(color).child("●"))
                            .child(icon(&t, sai_ui::icon::tool_icon(name)).text_color(t.muted))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_color(t.muted)
                                    .child(
                                        div()
                                            .flex()
                                            .child(
                                                div().text_color(t.fg).strong().child(name.clone()),
                                            )
                                            .child("(")
                                            .child(match file {
                                                Some(f) => div()
                                                    .id(("tool-file", ix))
                                                    .hover(|d| d.text_color(t.accent).underline())
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.open_link(&f, cx);
                                                    }))
                                                    .child(summary)
                                                    .into_any_element(),
                                                None => summary.into_any_element(),
                                            })
                                            .child(")"),
                                    ),
                            )
                            .when(in_background, |d| {
                                d.child(div().flex_none().text_color(t.accent).child("background"))
                            })
                            .when(!in_background && !show_output && line_count > 1, |d| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .text_color(t.faint)
                                        .child(format!("{line_count} lines")),
                                )
                            }),
                    )
                    .when(show_output, |d| {
                        d.child(connector(
                            &t,
                            div()
                                .text_color(if *status == ToolStatus::Failed {
                                    t.red
                                } else {
                                    t.muted
                                })
                                .child(tail),
                            more,
                        ))
                    })
                    .into_any_element()
            }
            Item::Approval {
                id,
                title,
                detail,
                state,
            } => {
                let pending = *state == ApprovalState::Pending;
                // The newest open card answers to the keyboard.
                let keys = (pending && self.newest_pending_approval(cx) == Some(ix))
                    .then(|| self.approval_keys.clone());
                let id_allow = id.clone();
                let id_deny = id.clone();
                div()
                    .border_1()
                    .border_color(if pending { t.accent } else { t.line })
                    .bg(t.surface)
                    .p(px(space::S))
                    .flex()
                    .flex_col()
                    .gap(px(space::S))
                    .child(label(
                        &t,
                        title.clone(),
                        if pending { t.accent } else { t.muted },
                    ))
                    .when(!detail.is_empty(), |d| {
                        d.child(div().body(&t).text_color(t.fg).child(detail.clone()))
                    })
                    .child(if pending {
                        div()
                            .flex()
                            .gap(px(space::XS))
                            .child(
                                div()
                                    .id(("allow", ix))
                                    .px(px(space::M))
                                    .h(px(t.ty.row()))
                                    .flex()
                                    .items_center()
                                    .bg(t.accent)
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.answer(id_allow.clone(), true, cx)
                                    }))
                                    .gap(px(space::XS))
                                    .child(label(&t, "Allow", t.accent_ink))
                                    .children(keys.as_ref().map(|k| {
                                        keycap(&t, k.0.clone())
                                            .text_color(t.accent_ink)
                                            .border_color(t.accent_ink)
                                    })),
                            )
                            .child(
                                div()
                                    .id(("deny", ix))
                                    .px(px(space::M))
                                    .h(px(t.ty.row()))
                                    .flex()
                                    .items_center()
                                    .border_1()
                                    .border_color(t.line_strong)
                                    .cursor_pointer()
                                    .hover(|d| d.bg(t.highlight))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.answer(id_deny.clone(), false, cx)
                                    }))
                                    .gap(px(space::XS))
                                    .child(label(&t, "Deny", t.muted))
                                    .children(keys.as_ref().map(|k| keycap(&t, k.1.clone()))),
                            )
                    } else {
                        div().child(label(
                            &t,
                            match state {
                                ApprovalState::Allowed => "Allowed",
                                ApprovalState::Denied => "Denied",
                                _ => "Expired",
                            },
                            t.faint,
                        ))
                    })
                    .into_any_element()
            }
            Item::Question {
                id,
                questions,
                answers,
                reply,
            } => {
                // Owned: the card's handlers need `cx`, which the chat's
                // items are read through.
                let (id, questions) = (id.clone(), questions.clone());
                let (answers, reply) = (answers.clone(), reply.clone());
                self.question_card(
                    ix,
                    &id,
                    &questions,
                    answers.as_deref(),
                    reply.as_deref(),
                    &t,
                    cx,
                )
            }
            Item::Notice(text) => div()
                .caption(&t)
                .text_color(t.faint)
                .child(format!("— {text}"))
                .into_any_element(),
            Item::Error(text) => {
                // Retry resends the last message, for an error in the
                // latest turn.
                let last_user = self
                    .core(cx)
                    .transcript
                    .items
                    .iter()
                    .rposition(|i| matches!(i, Item::User(_)));
                let retry = !self.core(cx).transcript.busy && last_user.is_some_and(|u| u < ix);
                // Models to use instead, on the error they answer.
                let last_error = self
                    .core(cx)
                    .transcript
                    .items
                    .iter()
                    .rposition(|i| matches!(i, Item::Error(_)));
                let models = if retry && last_error == Some(ix) {
                    self.core(cx).transcript.model_choices.clone()
                } else {
                    Vec::new()
                };
                let provider = self.core(cx).provider.label();
                let copy = text.clone();
                let button = |id: &'static str, text: &'static str| {
                    div()
                        .id((id, ix))
                        .h(px(t.ty.row() - 4.))
                        .px(px(space::S))
                        .flex()
                        .items_center()
                        .border_1()
                        .border_color(t.line_strong)
                        .cursor_pointer()
                        .hover(|d| d.bg(t.highlight))
                        .child(label(&t, text, t.muted))
                };
                div()
                    .p(px(space::S))
                    .border_1()
                    .border_color(t.red)
                    .flex()
                    .flex_col()
                    .gap(px(space::S))
                    .child(div().text_color(t.red).body(&t).child(text.clone()))
                    .when(!models.is_empty(), |d| {
                        d.child(div().caption(&t).text_color(t.muted).child(format!(
                            "Pick a model your account can use. It's saved as the \
                             {provider} model in settings, and your message is sent again."
                        )))
                        .child(div().flex().flex_col().children(
                            models.into_iter().enumerate().map(|(i, m)| {
                                let id = m.id;
                                div()
                                    .id(("err-model", i))
                                    .h(px(t.ty.row()))
                                    .px(px(space::S))
                                    .flex()
                                    .items_center()
                                    .gap(px(space::S))
                                    .cursor_pointer()
                                    .hover(|d| d.bg(t.highlight))
                                    .child(div().flex_none().child(label(&t, m.name, t.fg)))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .caption(&t)
                                            .text_color(t.faint)
                                            .child(m.description),
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.use_model(id.clone(), cx)
                                    }))
                            }),
                        ))
                    })
                    .child(
                        div()
                            .flex()
                            .gap(px(space::XS))
                            .when(retry, |d| {
                                d.child(
                                    button("err-retry", "Retry")
                                        .on_click(cx.listener(|this, _, _, cx| this.retry(cx))),
                                )
                            })
                            .child(button("err-copy", "Copy").on_click(move |_, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy.clone()))
                            })),
                    )
                    .into_any_element()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::sent_label;

    #[test]
    fn sent_label_names_the_day_unless_its_today() {
        let now: jiff::Zoned = "2026-12-29T09:00[America/Los_Angeles]".parse().unwrap();
        let label = |at: &str| {
            let at: jiff::Zoned = format!("{at}[America/Los_Angeles]").parse().unwrap();
            let (time, day) = sent_label(at.timestamp().as_second() as u64, &now).unwrap();
            format!("{time}/{}", day.unwrap_or_default())
        };
        assert_eq!(label("2026-12-29T00:05"), "12:05 AM/");
        assert_eq!(label("2026-12-28T14:05"), "2:05 PM/Dec 28");
        assert_eq!(label("2025-12-29T14:05"), "2:05 PM/Dec 29 2025");
    }
}
