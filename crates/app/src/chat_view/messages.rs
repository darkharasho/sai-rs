//! User and assistant message bodies, with assistant markdown cached
//! per item.

use gpui::{AnyElement, Context, SharedString, div, prelude::*, px};
use sai_chat::Item;
use sai_theme::{FONT_MONO, FONT_SANS, Theme};
use sai_ui::{label, markdown};

use super::{ChatView, ChatViewEvent};
use crate::reply_layout;

/// What every block of one assistant reply renders with.
struct ReplyCtx<'a> {
    ix: usize,
    text: &'a str,
    blocks: &'a [markdown::Block],
    t: &'a Theme,
    body_t: Theme,
    font_size: f32,
    hooks: markdown::Hooks,
}

/// An assistant message's parsed blocks (see `ChatView::blocks_for`).
pub(super) struct BlockCache {
    /// Length and hash of the text they were parsed from.
    len: usize,
    hash: u64,
    /// Hash of the text before `markdown::extend_from` (the block before
    /// the last), which a reparse keeps.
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
            .max_w(px(font_size * 34.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .font_family(FONT_SANS)
            .text_size(px(font_size))
            .text_color(t.fg)
            .when(!sent.is_empty(), |d| {
                d.child(label(
                    t,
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
            // Markdown like the replies: links (bare URLs too) and file
            // paths open on click, the text stays selectable.
            .when(!rest.trim().is_empty(), |d| {
                let me = cx.entity().downgrade();
                let on_link: markdown::LinkHandler = std::rc::Rc::new(move |target, _, cx| {
                    let _ = me.update(cx, |this, cx| this.open_link(target, cx));
                });
                d.child(markdown::render_linked(
                    rest.trim(),
                    format!("u{ix}"),
                    font_size,
                    t,
                    markdown::Hooks {
                        on_link: Some(on_link),
                        base_dir: Some(self.chat.cwd.clone()),
                        select: Some(markdown::Select {
                            reg: self.sel.clone(),
                            item: ix,
                            block: 0,
                        }),
                        ..Default::default()
                    },
                ))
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
                    && !c.blocks.is_empty()
                    && c.stem == prefix_hash(markdown::extend_from(&c.blocks)) =>
            {
                markdown::blocks_extend(text, &c.blocks)
            }
            _ => markdown::blocks(text),
        };
        let stem = prefix_hash(markdown::extend_from(&blocks));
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
        let layout = reply_layout::layout(text, &blocks);
        let rc = ReplyCtx {
            ix,
            text,
            blocks: &blocks,
            t,
            body_t: Theme { fg: t.body, ..*t },
            font_size,
            hooks,
        };
        let mut col = div().w_full().flex().flex_col();
        // Lead and body: everything before the first section.
        for bi in layout.lead.into_iter().chain(layout.body.clone()) {
            col = col.children(self.reply_block(&rc, bi, 0, 0., layout.lead == Some(bi), cx));
        }
        if !layout.sections.is_empty() {
            let flow = layout.lead.is_some() || !layout.body.is_empty();
            col = col.child(
                div()
                    .when(flow, |d| d.mt(px(10.)))
                    .ml(px(3.))
                    .border_l_1()
                    .border_color(t.line_strong)
                    .flex()
                    .flex_col()
                    .children(
                        layout
                            .sections
                            .iter()
                            .enumerate()
                            .map(|(si, sec)| self.reply_section(&rc, si, sec, cx)),
                    ),
            );
        }
        col.into_any_element()
    }

    /// A section on the reply's spine: a tick, its label, then its blocks.
    fn reply_section(
        &self,
        rc: &ReplyCtx,
        si: usize,
        sec: &reply_layout::Section,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = rc.t;
        let tone = match reply_layout::tone(&sec.label) {
            reply_layout::Tone::Plain => t.faint,
            reply_layout::Tone::Good => t.green,
            reply_layout::Tone::Warn => t.accent,
            reply_layout::Tone::Bad => t.red,
        };
        let mut el = div()
            .relative()
            .pl(px(16.))
            .mt(px(if si == 0 { 0. } else { 12. }))
            .flex()
            .flex_col()
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top(px(9.))
                    .w(px(9.))
                    .border_t_1()
                    .border_color(t.line_strong),
            )
            .child(label(t, sec.label.clone(), tone));
        for bi in sec.blocks.clone() {
            el = el.children(self.reply_block(rc, bi, sec.blocks.start, 1., false, cx));
        }
        el.into_any_element()
    }

    /// One reply block with its `+` comment button, then its comment cards
    /// and any open draft. A block that opens its run (`first`) sits `top`
    /// below what precedes it. `lead` bolds the first sentence in the
    /// normal theme (the comment quote stays the source); other blocks use
    /// the dimmer body theme. Cards always use the normal theme.
    fn reply_block(
        &self,
        rc: &ReplyCtx,
        bi: usize,
        first: usize,
        top: f32,
        lead: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let (ix, t, font_size, hooks) = (rc.ix, rc.t, rc.font_size, &rc.hooks);
        let prose = if lead { t } else { &rc.body_t };
        let src = rc.text[rc.blocks[bi].range.clone()].to_string();
        let gap = match bi {
            _ if bi == first => top,
            _ if rc.blocks[bi].list_item && rc.blocks[bi - 1].list_item => 3.,
            _ => 12.,
        };
        let mut out = Vec::new();
        let group: SharedString = format!("blk-{ix}-{bi}").into();
        let shown = if lead {
            reply_layout::bold_lead(&src)
        } else {
            src.clone()
        };
        let quote = src;
        let has_comments = self
            .chat
            .comments
            .iter()
            .any(|c| c.item == ix && c.block == bi);
        out.push(
            div()
                .group(group.clone())
                .relative()
                // Reach into the gutter so the + stays hovered.
                .ml(px(-30.))
                .pl(px(30.))
                .mt(px(gap))
                .child(
                    div()
                        .when(!reply_layout::is_wide(&shown), |d| {
                            d.max_w(px(font_size * 34.))
                        })
                        .child(markdown::render_linked(
                            &shown,
                            format!("m{ix}-{bi}"),
                            font_size,
                            prose,
                            markdown::Hooks {
                                select: Some(markdown::Select {
                                    reg: self.sel.clone(),
                                    item: ix,
                                    block: bi,
                                }),
                                ..hooks.clone()
                            },
                        )),
                )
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
                )
                .into_any_element(),
        );
        for (ci, c) in self
            .chat
            .comments
            .iter()
            .enumerate()
            .filter(|(_, c)| c.item == ix && c.block == bi)
        {
            out.push(self.comment_card(ci, c, t, font_size, cx));
        }
        if let Some(d) = self
            .chat
            .draft
            .as_ref()
            .filter(|d| d.item == ix && d.block == bi)
        {
            out.push(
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
                    .child(label(t, "Comment", t.accent))
                    .child(
                        div()
                            .font_family(FONT_SANS)
                            .text_size(px(font_size * 0.95))
                            .text_color(t.fg)
                            .child(d.input.clone()),
                    )
                    .into_any_element(),
            );
        }
        out
    }
}
