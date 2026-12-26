//! Comments on assistant replies and canvas task ticks, sent along with
//! the next message.

use gpui::{
    AnyElement, App, Context, Entity, Focusable, Subscription, Window, div, prelude::*, px,
};
use sai_theme::{Theme, space};
use sai_ui::TypeExt;
use sai_ui::{Icon, icon};
use sai_ui::{InputEvent, TextInput, label};

use super::ChatView;

pub(super) struct Comment {
    /// Transcript item and block (see `markdown::blocks`) it's about.
    pub(super) item: usize,
    pub(super) block: usize,
    quote: String,
    text: String,
    /// Index of the user message that carried it, once sent.
    pub(super) sent_in: Option<usize>,
}

#[cfg(test)]
impl Comment {
    pub(super) fn sent(quote: &str, text: &str, sent_in: Option<usize>) -> Self {
        Self {
            item: 0,
            block: 0,
            quote: quote.into(),
            text: text.into(),
            sent_in,
        }
    }
}

pub(super) struct Draft {
    pub(super) item: usize,
    pub(super) block: usize,
    quote: String,
    pub(super) input: Entity<TextInput>,
    _sub: Subscription,
}

impl ChatView {
    /// Comments, or canvas ticks (the project's), wait for a message.
    pub(super) fn has_pending_comments(&self, cx: &App) -> bool {
        self.chat.comments.iter().any(|c| c.sent_in.is_none())
            || self.project.read(cx).canvas_ticks() > 0
    }

    /// Remember a canvas task the user ticked; it goes out with the next
    /// message to any chat of this project. Ticking it back cancels it.
    pub fn note_canvas_task(
        &mut self,
        canvas: String,
        task: String,
        done: bool,
        cx: &mut Context<Self>,
    ) {
        self.project
            .update(cx, |m, _| m.note_canvas_task(canvas, task, done));
        cx.notify();
    }

    /// Put pending comments ahead of `text` and mark them sent with the
    /// user message about to be added.
    pub(super) fn attach_comments(&mut self, text: String, cx: &mut Context<Self>) -> String {
        let at = self.core(cx).transcript.items.len();
        self.attach_comments_at(text, at, cx)
    }

    /// [`Self::attach_comments`] for a message that becomes item `at`.
    pub(super) fn attach_comments_at(
        &mut self,
        text: String,
        at: usize,
        cx: &mut Context<Self>,
    ) -> String {
        let mut sent = Vec::new();
        let mut touched = Vec::new();
        for c in self
            .chat
            .comments
            .iter_mut()
            .filter(|c| c.sent_in.is_none())
        {
            sent.push(sai_chat::comments::Sent {
                quote: c.quote.clone(),
                text: c.text.clone(),
            });
            c.sent_in = Some(at);
            touched.push(c.item);
        }
        for ix in touched {
            self.list.splice(ix..ix + 1, 1);
        }
        cx.notify();
        let body = sai_chat::comments::compose(&sent, &text);
        self.project.update(cx, |m, _| m.with_canvas_ticks(body))
    }

    pub(super) fn start_comment(
        &mut self,
        item: usize,
        block: usize,
        quote: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| {
            TextInput::new("Comment…  (Enter to add, Esc to cancel)", cx)
                .multiline()
                .max_lines(10)
        });
        let sub = cx.subscribe_in(&input, window, |this, _, ev, window, cx| {
            if let InputEvent::Submit | InputEvent::SubmitAlt = ev {
                this.save_draft(window, cx);
            }
        });
        let old = self.chat.draft.take().map(|d| d.item);
        self.chat.draft = Some(Draft {
            item,
            block,
            quote,
            input: input.clone(),
            _sub: sub,
        });
        for ix in old.into_iter().chain([item]) {
            self.list.splice(ix..ix + 1, 1);
        }
        let handle = input.focus_handle(cx);
        window.focus(&handle, cx);
        cx.notify();
    }

    fn save_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = self.chat.draft.take() else {
            return;
        };
        let text = d.input.read(cx).text().trim().to_string();
        if !text.is_empty() {
            self.chat.comments.push(Comment {
                item: d.item,
                block: d.block,
                quote: d.quote,
                text,
                sent_in: None,
            });
        }
        self.list.splice(d.item..d.item + 1, 1);
        let handle = self.composer_focus(cx);
        window.focus(&handle, cx);
        cx.notify();
    }

    pub(super) fn cancel_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(d) = self.chat.draft.take() {
            self.list.splice(d.item..d.item + 1, 1);
        }
        let handle = self.composer_focus(cx);
        window.focus(&handle, cx);
        cx.notify();
    }

    fn delete_comment(&mut self, i: usize, cx: &mut Context<Self>) {
        if i < self.chat.comments.len() && self.chat.comments[i].sent_in.is_none() {
            let c = self.chat.comments.remove(i);
            self.list.splice(c.item..c.item + 1, 1);
            cx.notify();
        }
    }

    /// Send pending comments now, without a message.
    fn send_comments(&mut self, cx: &mut Context<Self>) {
        if !self.has_pending_comments(cx) || self.closing.contains(&self.chat.chat_id) {
            return;
        }
        if self.core(cx).transcript.busy {
            self.with_model(cx, |m, id, cx| m.queue(id, String::new(), cx));
            cx.notify();
            return;
        }
        self.send_text(String::new(), cx);
    }

    pub(super) fn comment_card(
        &self,
        ci: usize,
        c: &Comment,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let reply = c.sent_in.and_then(|u| self.reply_to(u, cx));
        div()
            .mt(px(space::XS))
            .px(px(space::M))
            .py(px(space::XS))
            .border_l_2()
            .border_color(if c.sent_in.is_some() {
                t.line_strong
            } else {
                t.accent
            })
            .bg(t.surface)
            .flex()
            .flex_col()
            .gap(px(space::XS))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(space::S))
                    .caption(t)
                    .child(label(
                        t,
                        "Comment",
                        if c.sent_in.is_some() {
                            t.muted
                        } else {
                            t.accent
                        },
                    ))
                    .child(div().text_color(t.faint).child(match (c.sent_in, reply) {
                        (None, _) => "pending · goes with your next message",
                        (Some(_), None) => "sent",
                        (Some(_), Some(_)) => "sent ·",
                    }))
                    .when_some(reply, |d, r| {
                        d.child(
                            div()
                                .id(("cmt-reply", ci))
                                .text_color(t.accent)
                                .cursor_pointer()
                                .hover(|d| d.underline())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.list.scroll_to_reveal_item(r);
                                    cx.notify();
                                }))
                                .flex()
                                .items_center()
                                .child("reply")
                                .child(icon(t, Icon::ArrowDown)),
                        )
                    })
                    .child(div().flex_1())
                    .when(c.sent_in.is_none(), |d| {
                        d.child(
                            div()
                                .id(("cmt-del", ci))
                                .px(px(space::XS))
                                .text_color(t.faint)
                                .cursor_pointer()
                                .hover(|d| d.text_color(t.red))
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.delete_comment(ci, cx)),
                                )
                                .child(icon(t, Icon::Close)),
                        )
                    }),
            )
            .child(div().body(t).text_color(t.fg).child(c.text.clone()))
            .into_any_element()
    }

    /// "2 comments pending · Send now" above the composer.
    pub(super) fn comments_bar(&self, t: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let n = self
            .chat
            .comments
            .iter()
            .filter(|c| c.sent_in.is_none())
            .count();
        let u = self.project.read(cx).canvas_ticks();
        let mut parts = Vec::new();
        match n {
            0 => {}
            1 => parts.push("1 comment".to_string()),
            n => parts.push(format!("{n} comments")),
        }
        match u {
            0 => {}
            1 => parts.push("1 canvas update".to_string()),
            u => parts.push(format!("{u} canvas updates")),
        }
        let what = parts.join(" · ");
        (n + u > 0).then(|| {
            div()
                .px(px(space::M))
                .h(px(t.ty.control()))
                .flex()
                .items_center()
                .gap(px(space::S))
                .border_b_1()
                .border_color(t.line)
                .caption(t)
                .child(div().text_color(t.accent).child("●"))
                .child(
                    div()
                        .flex_1()
                        .text_color(t.muted)
                        .child(format!("{what} pending · sent with your next message")),
                )
                .child(
                    div()
                        .id("send-comments")
                        .h(px(t.ty.row() - 4.))
                        .px(px(space::S))
                        .flex()
                        .items_center()
                        .border_1()
                        .border_color(t.line)
                        .cursor_pointer()
                        .hover(|d| d.bg(t.highlight))
                        .on_click(cx.listener(|this, _, _, cx| this.send_comments(cx)))
                        .child(label(t, "Send now", t.muted)),
                )
                .into_any_element()
        })
    }
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext, TestAppContext};

    use crate::{
        app_settings::AppSettings,
        chat_view::ChatView,
        project_model::{ProjectModel, test_support::ScriptedSession},
    };

    /// A tick on the desktop canvas still goes with the next message typed
    /// here (it waits in the project model now).
    #[gpui::test]
    fn desktop_composer_still_sends_ticks(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let session = ScriptedSession::default();
        let s = session.clone();
        let model = cx.new(|_| {
            let mut m = ProjectModel::new(root.clone());
            m.chats_dir = root.join("chats");
            m.start_override = Some(Box::new(move || {
                let (_tx, rx) = async_channel::unbounded();
                (Box::new(s.clone()) as Box<dyn sai_chat::Session>, rx)
            }));
            m
        });
        cx.update(|cx| {
            cx.set_global(sai_theme::Theme::dark());
            cx.set_global(AppSettings {
                file: sai_settings::SettingsFile::load(root.join("settings.toml")),
                keymap_errors: Vec::new(),
            });
        });
        let window =
            cx.add_window(|window, cx| ChatView::new(model.clone(), root.clone(), window, cx));
        window
            .update(cx, |v, _, cx| {
                v.note_canvas_task("Plan".into(), "two".into(), true, cx);
                assert!(v.has_pending_comments(cx));
                v.send_now("hi".into(), cx);
            })
            .unwrap();
        assert_eq!(
            session.calls(),
            ["send hi\n\n[Canvas update] Plan: checked \"two\""]
        );
        assert_eq!(model.read_with(cx, |m, _| m.canvas_ticks()), 0);
    }

    /// An empty queued "Send now" whose ticks another chat already took
    /// is skipped at the turn's end, so the rest of the queue still goes.
    #[gpui::test]
    fn empty_queued_send_now_does_not_stall_the_queue(cx: &mut TestAppContext) {
        use std::sync::{Arc, Mutex};
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let session = ScriptedSession::default();
        let s = session.clone();
        type Events = Arc<Mutex<Option<async_channel::Sender<sai_chat::ChatEvent>>>>;
        let events: Events = Arc::default();
        let e = events.clone();
        let model = cx.new(|_| {
            let mut m = ProjectModel::new(root.clone());
            m.chats_dir = root.join("chats");
            m.start_override = Some(Box::new(move || {
                let (tx, rx) = async_channel::unbounded();
                *e.lock().unwrap() = Some(tx);
                (Box::new(s.clone()) as Box<dyn sai_chat::Session>, rx)
            }));
            m
        });
        let settings = root.join("settings.toml");
        std::fs::write(&settings, "[chat]\nworktrees = false\nauto_title = false\n").unwrap();
        cx.update(|cx| {
            cx.set_global(sai_theme::Theme::dark());
            cx.set_global(AppSettings {
                file: sai_settings::SettingsFile::load(settings),
                keymap_errors: Vec::new(),
            });
        });
        let window =
            cx.add_window(|window, cx| ChatView::new(model.clone(), root.clone(), window, cx));
        let id = window
            .update(cx, |v, _, cx| {
                v.send_now("go".into(), cx);
                v.chat.chat_id.clone()
            })
            .unwrap();
        cx.run_until_parked();
        model.update(cx, |m, cx| {
            m.queue(&id, String::new(), cx);
            m.queue(&id, "next".into(), cx);
        });
        let tx = events.lock().unwrap().clone().unwrap();
        tx.try_send(sai_chat::ChatEvent::TurnDone {
            usage: None,
            stop_reason: None,
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(session.calls(), ["send go", "send next"]);
        assert!(model.read_with(cx, |m, _| m.core(&id).unwrap().queued.is_empty()));
    }
}
