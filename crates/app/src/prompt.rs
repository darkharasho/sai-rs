//! Confirm dialogs drawn in the app's own style. GPUI's fallback (used on
//! Linux, which has no native prompt here) is a white rounded box; macOS and
//! Windows keep their native dialogs.

use std::cell::RefCell;

use gpui::{
    AnyWindowHandle, App, Context, EventEmitter, FocusHandle, Focusable, KeyDownEvent,
    PromptButton, PromptHandle, PromptLevel, PromptResponse, RenderablePromptHandle, WeakEntity,
    Window, div, prelude::*, px,
};
use sai_theme::{FONT_MONO, FONT_SANS, Theme};
use sai_ui::label;

pub fn init(cx: &mut App) {
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        return;
    }
    cx.set_prompt_builder(build);
}

thread_local! {
    /// The dialog last shown and the window it's in (GPUI shows one prompt
    /// per window; a new one replaces the old).
    static SHOWN: RefCell<Option<(AnyWindowHandle, WeakEntity<Dialog>)>> =
        const { RefCell::new(None) };
}

/// Answer the dialog showing in `window` with its cancel button, as Escape
/// does (for a dialog whose asker is gone, e.g. a closed web page's
/// confirm). False when there's none.
pub fn dismiss(window: &Window, cx: &mut App) -> bool {
    let shown = SHOWN.with_borrow_mut(|s| match s {
        Some((w, _)) if *w == window.window_handle() => s.take(),
        _ => None,
    });
    let Some(dialog) = shown.and_then(|(_, d)| d.upgrade()) else {
        return false;
    };
    dialog.update(cx, |d, cx| cx.emit(PromptResponse(d.cancel_ix())));
    true
}

fn build(
    level: PromptLevel,
    message: &str,
    detail: Option<&str>,
    actions: &[PromptButton],
    handle: PromptHandle,
    window: &mut Window,
    cx: &mut App,
) -> RenderablePromptHandle {
    let view = cx.new(|cx| Dialog {
        level,
        message: message.to_string(),
        detail: detail.map(str::to_string),
        actions: actions.to_vec(),
        focus: cx.focus_handle(),
    });
    SHOWN.with_borrow_mut(|s| *s = Some((window.window_handle(), view.downgrade())));
    handle.with_view(view, window, cx)
}

struct Dialog {
    level: PromptLevel,
    message: String,
    detail: Option<String>,
    actions: Vec<PromptButton>,
    focus: FocusHandle,
}

impl Dialog {
    /// The answer Escape gives: the cancel button, else the last one.
    fn cancel_ix(&self) -> usize {
        self.actions
            .iter()
            .position(|a| a.is_cancel())
            .unwrap_or(self.actions.len().saturating_sub(1))
    }
}

impl EventEmitter<PromptResponse> for Dialog {}

impl Focusable for Dialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Dialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        let (tag, tag_color) = match self.level {
            PromptLevel::Info => ("Confirm", t.muted),
            PromptLevel::Warning => ("Warning", t.yellow),
            PromptLevel::Critical => ("Error", t.red),
        };
        let cancel = self.cancel_ix();
        let buttons = self.actions.iter().enumerate().map(|(ix, a)| {
            let primary = ix == 0 && !a.is_cancel();
            div()
                .id(("prompt-button", ix))
                .h(px(24.))
                .px(px(10.))
                .flex()
                .items_center()
                .cursor_pointer()
                .when(primary, |d| d.bg(t.accent))
                .when(!primary, |d| {
                    d.border_1()
                        .border_color(t.line)
                        .hover(|d| d.bg(t.highlight))
                })
                .child(label(
                    &t,
                    a.label().clone(),
                    if primary { t.accent_ink } else { t.muted },
                ))
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(PromptResponse(ix));
                    cx.stop_propagation();
                }))
        });
        let dialog = div()
            .id("prompt")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(move |_, e: &KeyDownEvent, _, cx| {
                match e.keystroke.key.as_str() {
                    "enter" => cx.emit(PromptResponse(0)),
                    "escape" => cx.emit(PromptResponse(cancel)),
                    _ => {}
                }
            }))
            .occlude()
            .w(px(380.))
            .bg(t.surface)
            .border_1()
            .border_color(t.line_strong)
            .flex()
            .flex_col()
            .child(
                div()
                    .px(px(14.))
                    .py(px(8.))
                    .border_b_1()
                    .border_color(t.line)
                    .child(label(&t, tag, tag_color)),
            )
            .child(
                div()
                    .px(px(14.))
                    .pt(px(12.))
                    .pb(px(14.))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .font_family(FONT_SANS)
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(t.fg)
                            .child(self.message.clone()),
                    )
                    .children(
                        self.detail
                            .clone()
                            .map(|d| div().text_size(px(12.)).text_color(t.muted).child(d)),
                    ),
            )
            .child(
                div()
                    .px(px(14.))
                    .py(px(10.))
                    .border_t_1()
                    .border_color(t.line)
                    .flex()
                    .justify_end()
                    .gap(px(6.))
                    .font_family(FONT_MONO)
                    .children(buttons),
            );
        div()
            .size_full()
            .absolute()
            .top_0()
            .left_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(t.scrim)
            .child(dialog)
    }
}
