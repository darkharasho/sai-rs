//! User and assistant message bodies, with assistant markdown cached
//! per item.

use gpui::{AnyElement, Context, SharedString, div, prelude::*, px};
use sai_chat::Item;
use sai_theme::{FONT_MONO, FONT_SANS, Theme};
use sai_ui::{label, markdown, selection};

use super::{ChatView, ChatViewEvent};

/// An assistant message's parsed blocks (see `ChatView::blocks_for`).
pub(super) struct BlockCache {
    /// Length and hash of the text they were parsed from.
    len: usize,
    hash: u64,
    /// Hash of the text before the last block.
    stem: u64,
    blocks: std::rc::Rc<Vec<markdown::Block>>,
}

impl ChatView {
    /// The agent reply to the user message at `user_ix`.
    pub(super) fn reply_to(&self, user_ix: usize) -> Option<usize> {
        self.chat
            .transcript
            .items
            .iter()
            .enumerate()
            .skip(user_ix + 1)
            .find_map(|(i, it)| match it {
                Item::Assistant(_) => Some(i),
                Item::User(_) => Some(usize::MAX),
                _ => None,
            })
            .filter(|i| *i != usize::MAX)
    }

    pub(super) fn user_body(
        &self,
        ix: usize,
        text: &str,
        t: &Theme,
        font_size: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (sent, rest) = sai_chat::comments::split(text);
        let (rest, attached) = sai_chat::attachments::split(rest);
        div()
            .pl(px(10.))
            .border_l_2()
            .border_color(t.line_strong)
            .flex()
            .flex_col()
            .gap(px(6.))
            .font_family(FONT_SANS)
            .text_size(px(font_size))
            .text_color(t.fg)
            .when(!sent.is_empty(), |d| {
                d.child(label(
                    if sent.len() == 1 {
                        "1 comment".to_string()
                    } else {
                        format!("{} comments", sent.len())
                    },
                    t.accent,
                ))
                .children(sent.into_iter().map(|c| {
                    let first = c.quote.lines().next().unwrap_or("").trim_start();
                    // Drop list and heading markers: "- x", "2. x", "## x".
                    let first = first
                        .strip_prefix("- ")
                        .or_else(|| first.strip_prefix("* "))
                        .or_else(|| {
                            first
                                .split_once(". ")
                                .filter(|(n, _)| n.parse::<u32>().is_ok())
                                .map(|(_, r)| r)
                        })
                        .unwrap_or_else(|| first.trim_start_matches('#').trim_start());
                    let first = first.chars().take(90).collect::<String>();
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .font_family(FONT_MONO)
                                .text_size(px(11.))
                                .text_color(t.faint)
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .child(format!("› {first}")),
                        )
                        .child(c.text)
                }))
            })
            .when(!rest.trim().is_empty(), |d| {
                let text: SharedString = rest.to_string().into();
                let key = (ix, 0, 0);
                let range = self.sel.borrow().range_for(key, text.len());
                let styled = gpui::StyledText::new(text.clone()).with_highlights(range.map(|r| {
                    (
                        r,
                        gpui::HighlightStyle {
                            background_color: Some(markdown::selection_color(t)),
                            ..Default::default()
                        },
                    )
                }));
                let layout = styled.layout().clone();
                self.sel
                    .borrow_mut()
                    .register(key, text, Some(layout), "\n\n");
                d.child(selection::track(&self.sel, key, styled))
            })
            .when(!attached.is_empty(), |d| {
                d.child(self.sent_attachments(ix, attached, t, cx))
            })
            .into_any_element()
    }

    /// The commentable blocks of assistant item `ix`, parsed once per text:
    /// while a reply streams, only its last block is parsed again.
    fn blocks_for(&mut self, ix: usize, text: &str) -> std::rc::Rc<Vec<markdown::Block>> {
        use std::hash::{Hash, Hasher};
        let prefix_hash = |end: usize| {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            text.get(..end).hash(&mut h);
            h.finish()
        };
        if let Some(c) = self.md_blocks.get(&ix)
            && c.len == text.len()
            && c.hash == prefix_hash(c.len)
        {
            return c.blocks.clone();
        }
        let blocks = match self.md_blocks.get(&ix) {
            // Grew without changing what came before its last block.
            Some(c)
                if c.len < text.len()
                    && c.blocks
                        .last()
                        .is_some_and(|b| c.stem == prefix_hash(b.range.start)) =>
            {
                markdown::blocks_extend(text, &c.blocks)
            }
            _ => markdown::blocks(text),
        };
        let stem = prefix_hash(blocks.last().map_or(0, |b| b.range.start));
        let blocks = std::rc::Rc::new(blocks);
        self.md_blocks.insert(
            ix,
            BlockCache {
                len: text.len(),
                hash: prefix_hash(text.len()),
                stem,
                blocks: blocks.clone(),
            },
        );
        blocks
    }

    pub(super) fn assistant_body(
        &mut self,
        ix: usize,
        text: &str,
        t: &Theme,
        font_size: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let blocks = self.blocks_for(ix, text);
        let me = cx.entity().downgrade();
        let on_link: markdown::LinkHandler = {
            let me = me.clone();
            std::rc::Rc::new(move |target, _, cx| {
                let _ = me.update(cx, |this, cx| this.open_link(target, cx));
            })
        };
        let on_preview: markdown::PreviewHandler = {
            let me = me.clone();
            std::rc::Rc::new(move |lang, code, _, cx| {
                let _ = me.update(cx, |_, cx| {
                    cx.emit(ChatViewEvent::Preview {
                        lang: lang.to_string(),
                        code: code.to_string(),
                    })
                });
            })
        };
        let on_run: markdown::RunHandler = std::rc::Rc::new(move |command, _, cx| {
            let _ = me.update(cx, |_, cx| {
                cx.emit(ChatViewEvent::RunInTerminal {
                    command: command.to_string(),
                })
            });
        });
        let hooks = markdown::Hooks {
            on_link: Some(on_link),
            on_preview: Some(on_preview),
            base_dir: Some(self.chat.cwd.clone()),
            on_run: Some(on_run),
            select: None,
        };
        let mut col = div().w_full().flex().flex_col();
        for (bi, b) in blocks.iter().enumerate() {
            let src = text[b.range.clone()].to_string();
            let gap = match bi {
                0 => 0.,
                _ if b.list_item && blocks[bi - 1].list_item => 3.,
                _ => 10.,
            };
            let group: SharedString = format!("blk-{ix}-{bi}").into();
            let quote = src.clone();
            let has_comments = self
                .chat
                .comments
                .iter()
                .any(|c| c.item == ix && c.block == bi);
            col = col.child(
                div()
                    .group(group.clone())
                    .relative()
                    // Reach into the gutter so the + stays hovered.
                    .ml(px(-30.))
                    .pl(px(30.))
                    .mt(px(gap))
                    .child(markdown::render_linked(
                        &src,
                        format!("m{ix}-{bi}"),
                        font_size,
                        t,
                        markdown::Hooks {
                            select: Some(markdown::Select {
                                reg: self.sel.clone(),
                                item: ix,
                                block: bi,
                            }),
                            ..hooks.clone()
                        },
                    ))
                    .child(
                        div()
                            .id(SharedString::from(format!("add-cmt-{ix}-{bi}")))
                            .absolute()
                            .left(px(4.))
                            .top(px(1.))
                            .size(px(18.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .border_1()
                            .border_color(t.line_strong)
                            .bg(t.surface)
                            .font_family(FONT_MONO)
                            .text_size(px(12.))
                            .text_color(t.accent)
                            .cursor_pointer()
                            .opacity(if has_comments { 0.6 } else { 0. })
                            .group_hover(group, |s| s.opacity(1.))
                            .hover(|d| d.bg(t.highlight))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.start_comment(ix, bi, quote.clone(), window, cx)
                            }))
                            .child("+"),
                    ),
            );
            for (ci, c) in self
                .chat
                .comments
                .iter()
                .enumerate()
                .filter(|(_, c)| c.item == ix && c.block == bi)
            {
                col = col.child(self.comment_card(ci, c, t, font_size, cx));
            }
            if let Some(d) = self
                .chat
                .draft
                .as_ref()
                .filter(|d| d.item == ix && d.block == bi)
            {
                col = col.child(
                    div()
                        .mt(px(6.))
                        .px(px(10.))
                        .py(px(6.))
                        .border_l_2()
                        .border_color(t.accent)
                        .bg(t.surface)
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(label("Comment", t.accent))
                        .child(
                            div()
                                .font_family(FONT_SANS)
                                .text_size(px(font_size * 0.95))
                                .text_color(t.fg)
                                .child(d.input.clone()),
                        ),
                );
            }
        }
        col.into_any_element()
    }
}
