//! Attachments in the composer: pasting images, dropping files, the
//! attach button's file picker, the pending chips, and the attachments
//! shown on sent messages.

use std::path::PathBuf;

use gpui::{
    AnyElement, ClipboardEntry, Context, ExternalPaths, ImageFormat, ObjectFit, PathPromptOptions,
    Window, div, img, prelude::*, px,
};
use sai_chat::{
    ChatEvent, ProviderKind,
    attachments::{self, Attachment},
};
use sai_theme::{Theme, space};
use sai_ui::TypeExt;
use sai_ui::label;
use sai_ui::{Icon, icon};

use super::{ChatView, ChatViewEvent};

impl ChatView {
    /// Attach dropped or picked files. Images are checked (and scaled
    /// down if too big) off the UI thread; other files go as paths.
    pub(super) fn attach_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        for path in paths {
            if self.chat.attachments.iter().any(|a| a.path == path) {
                continue;
            }
            if attachments::media_type(&path).is_some() || attachments::is_convertible_image(&path)
            {
                self.prepare_image(path, false, cx);
            } else {
                self.chat.attachments.push(Attachment::new(path));
            }
        }
        cx.notify();
    }

    /// Make `path` sendable in the background, then add it. `pasted`
    /// images live in the attachments folder already: a converted copy
    /// replaces the original.
    fn prepare_image(&mut self, path: PathBuf, pasted: bool, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let src = path.clone();
            let result = cx
                .background_executor()
                .spawn(async move { attachments::prepare_image(&src) })
                .await;
            if pasted && result.as_ref().is_ok_and(|p| *p != path) {
                let _ = std::fs::remove_file(&path);
            }
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(p) => {
                        if !this.chat.attachments.iter().any(|a| a.path == p) {
                            this.chat.attachments.push(Attachment {
                                path: p,
                                kind: attachments::Kind::Image,
                            });
                        }
                    }
                    Err(text) => this.push_local(ChatEvent::Notice { text }, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Paste into the composer: an image (or copied files) becomes an
    /// attachment; anything else is left to the text field.
    pub(super) fn paste_attachments(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(item) = cx.read_from_clipboard() else {
            return false;
        };
        let mut images = Vec::new();
        let mut paths = Vec::new();
        let mut has_text = false;
        for entry in item.entries() {
            match entry {
                ClipboardEntry::Image(image) => images.push(image.clone()),
                ClipboardEntry::ExternalPaths(p) => paths.extend(p.paths().iter().cloned()),
                ClipboardEntry::String(_) => has_text = true,
            }
        }
        if images.is_empty() && (paths.is_empty() || has_text) {
            return false;
        }
        for image in images {
            let ext = match image.format {
                ImageFormat::Png => "png",
                ImageFormat::Jpeg => "jpg",
                ImageFormat::Webp => "webp",
                ImageFormat::Gif => "gif",
                ImageFormat::Bmp => "bmp",
                ImageFormat::Tiff => "tiff",
                ImageFormat::Ico => "ico",
                _ => {
                    self.push_local(
                        ChatEvent::Notice {
                            text: "Can't attach that kind of image; paste a PNG or JPEG".into(),
                        },
                        cx,
                    );
                    continue;
                }
            };
            match attachments::save_pasted(&image.bytes, ext) {
                Ok(path) => self.prepare_image(path, true, cx),
                Err(e) => self.push_local(
                    ChatEvent::Notice {
                        text: format!("Couldn't save the pasted image: {e}"),
                    },
                    cx,
                ),
            }
        }
        self.attach_paths(paths, cx);
        true
    }

    /// The attach button: pick files with the system dialog.
    pub(super) fn pick_attachments(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await {
                let _ = this.update(cx, |this, cx| this.attach_paths(paths, cx));
            }
        })
        .detach();
    }

    pub(super) fn on_drop_paths(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.attach_paths(paths.paths().to_vec(), cx);
        let handle = self.composer_focus(cx);
        window.focus(&handle, cx);
    }

    /// Backspace in an empty composer takes off the last chip.
    pub(super) fn pop_attachment(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.composer.read(cx).text().is_empty() || self.chat.attachments.pop().is_none() {
            return false;
        }
        cx.notify();
        true
    }

    /// Put the pending attachments into the message `text`, with a notice
    /// when the provider can't take images.
    pub(super) fn take_attachments(&mut self, text: String, cx: &mut Context<Self>) -> String {
        if self.chat.attachments.is_empty() {
            return text;
        }
        let atts = std::mem::take(&mut self.chat.attachments);
        if self.core(cx).provider == ProviderKind::Antigravity
            && atts.iter().any(Attachment::is_image)
        {
            self.push_local(
                ChatEvent::Notice {
                    text: "Antigravity can't take images: sent their file paths instead".into(),
                },
                cx,
            );
        }
        attachments::compose(&text, &atts)
    }

    /// The pending attachments above the composer.
    pub(super) fn attachment_chips(&self, t: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.chat.attachments.is_empty() {
            return None;
        }
        let chips = self.chat.attachments.iter().enumerate().map(|(i, a)| {
            chip(t, a)
                .child(
                    div()
                        .id(("unattach", i))
                        .px(px(space::XS))
                        .text_color(t.faint)
                        .cursor_pointer()
                        .hover(|d| d.text_color(t.red))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if i < this.chat.attachments.len() {
                                this.chat.attachments.remove(i);
                            }
                            cx.notify();
                        }))
                        .child(icon(t, Icon::Close)),
                )
                .into_any_element()
        });
        Some(
            div()
                .px(px(space::M))
                .pt(px(space::S))
                .flex()
                .flex_wrap()
                .gap(px(space::XS))
                .children(chips)
                .into_any_element(),
        )
    }

    /// Attachments sent with a message: image thumbnails and file chips,
    /// each opening the file.
    pub(super) fn sent_attachments(
        &self,
        ix: usize,
        atts: Vec<Attachment>,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let faint = t.faint;
        div()
            .flex()
            .flex_wrap()
            .gap(px(space::XS))
            .children(atts.into_iter().enumerate().map(|(n, a)| {
                let open = a.path.clone();
                let is_image = a.is_image();
                let body = if is_image && a.path.is_file() {
                    // An exact size: with only max_w/max_h, gpui lays a tall
                    // image out 140 px high but paints it full height.
                    let (w, h) = a
                        .image_size()
                        .map(|s| sai_chat::attachments::fit_within(s, THUMB))
                        .unwrap_or(THUMB);
                    div()
                        .border_1()
                        .border_color(t.line)
                        .bg(t.bg)
                        .hover(|d| d.border_color(t.accent))
                        .child(
                            img(a.path.clone())
                                .w(px(w))
                                .h(px(h))
                                .object_fit(ObjectFit::Contain)
                                .with_fallback({
                                    let t = *t;
                                    move || {
                                        div()
                                            .p(px(space::XS))
                                            .caption(&t)
                                            .text_color(faint)
                                            .child("can't load image")
                                            .into_any_element()
                                    }
                                }),
                        )
                } else {
                    chip(t, &a).hover(|d| d.border_color(t.accent))
                };
                body.id(("sent-attachment", ix * 64 + n))
                    .cursor_pointer()
                    .on_click(cx.listener(move |_, _, _, cx| {
                        if is_image && open.is_file() {
                            cx.emit(ChatViewEvent::OpenImage {
                                src: open.to_string_lossy().into_owned(),
                            });
                        } else if open.is_file() {
                            cx.emit(ChatViewEvent::OpenFile {
                                path: open.clone(),
                                line: None,
                            });
                        }
                    }))
            }))
            .into_any_element()
    }
}

/// Largest sent-image thumbnail, in px.
const THUMB: (f32, f32) = (220., 140.);

/// A compact chip: thumbnail or file mark, then the name.
fn chip(t: &Theme, a: &Attachment) -> gpui::Div {
    let mark = if a.is_image() && a.path.is_file() {
        img(a.path.clone())
            .size(px(16.))
            .object_fit(ObjectFit::Cover)
            .into_any_element()
    } else {
        label(t, if a.is_image() { "img" } else { "file" }, t.faint).into_any_element()
    };
    div()
        .h(px(t.ty.row()))
        .pl(px(space::XS))
        .pr(px(space::XS))
        .flex()
        .items_center()
        .gap(px(space::XS))
        .border_1()
        .border_color(t.line)
        .bg(t.bg)
        .caption(t)
        .text_color(t.muted)
        .child(mark)
        .child(
            div()
                .max_w(px(200.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(a.name()),
        )
}
