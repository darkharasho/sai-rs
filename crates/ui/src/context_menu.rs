//! Right-click menus: one look for every surface (text fields, the editor,
//! the terminal, the chat transcript).
//!
//! The owner keeps where the menu is open (`Option<Point<Pixels>>`), builds
//! its entries each render, and passes a `dismiss` that clears that state.

use std::rc::Rc;

use gpui::{
    AnyElement, App, Context, InteractiveElement, IntoElement, ParentElement, Pixels, Point,
    SharedString, StatefulInteractiveElement, Styled, WeakEntity, Window, anchored, deferred, div,
    prelude::FluentBuilder, px,
};
use sai_theme::{Theme, space};

use crate::TypeExt;

/// What a menu row does when clicked. The menu closes first.
pub type Handler = Rc<dyn Fn(&mut Window, &mut App)>;

/// A handler that runs `f` on the view behind `this`, if it still exists.
pub fn on<V: 'static>(
    this: &WeakEntity<V>,
    f: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
) -> Handler {
    let this = this.clone();
    Rc::new(move |window, cx| {
        let _ = this.update(cx, |v, cx| f(v, window, cx));
    })
}

pub struct Item {
    pub label: SharedString,
    /// Shortcut hint shown on the right, e.g. `Ctrl+C`.
    pub keys: Option<SharedString>,
    /// `None` draws the row disabled.
    pub on_click: Option<Handler>,
}

impl Item {
    pub fn new(label: impl Into<SharedString>, on_click: Option<Handler>) -> Self {
        Self {
            label: label.into(),
            keys: None,
            on_click,
        }
    }

    pub fn keys(mut self, keys: impl Into<SharedString>) -> Self {
        self.keys = Some(keys.into());
        self
    }

    pub fn enabled(&self) -> bool {
        self.on_click.is_some()
    }
}

pub enum Entry {
    Item(Item),
    Separator,
}

/// Whether a right-click at `ix` acts on the current selection rather than
/// moving the cursor there first.
pub fn keeps_selection(sel: &std::ops::Range<usize>, ix: usize) -> bool {
    !sel.is_empty() && (sel.start..=sel.end).contains(&ix)
}

/// `Ctrl+X` here, `⌘X` on macOS.
pub fn primary(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("⌘{key}")
    } else {
        format!("Ctrl+{key}")
    }
}

/// What an editable (or read-only) text surface can do right now.
#[derive(Clone, Copy)]
pub struct EditState {
    pub has_selection: bool,
    /// The clipboard holds text.
    pub can_paste: bool,
    /// Cut makes sense: the text is the user's to change. The terminal isn't.
    pub editable: bool,
}

pub struct EditHandlers {
    pub cut: Handler,
    pub copy: Handler,
    pub paste: Handler,
    pub select_all: Handler,
}

/// Cut / Copy / Paste / Select all, enabled by `state`.
pub fn edit_entries(state: EditState, h: EditHandlers) -> Vec<Entry> {
    let when = |on: bool, f: Handler| on.then_some(f);
    let mut out = Vec::new();
    if state.editable {
        out.push(Entry::Item(
            Item::new("Cut", when(state.has_selection, h.cut)).keys(primary("X")),
        ));
    }
    out.push(Entry::Item(
        Item::new("Copy", when(state.has_selection, h.copy)).keys(primary("C")),
    ));
    out.push(Entry::Item(
        Item::new("Paste", when(state.can_paste, h.paste)).keys(primary("V")),
    ));
    out.push(Entry::Separator);
    out.push(Entry::Item(
        Item::new("Select all", Some(h.select_all)).keys(primary("A")),
    ));
    out
}

/// The menu at `pos` (window coordinates), drawn above everything. Clicking
/// a row or anywhere outside calls `dismiss`.
pub fn render(t: &Theme, pos: Point<Pixels>, entries: Vec<Entry>, dismiss: Handler) -> AnyElement {
    let rows: Vec<AnyElement> = entries
        .into_iter()
        .enumerate()
        .map(|(ix, e)| match e {
            Entry::Separator => div()
                .my(px(space::XS))
                .h(px(1.))
                .bg(t.line)
                .into_any_element(),
            Entry::Item(item) => {
                let on = item.enabled();
                let dismiss = dismiss.clone();
                div()
                    .id(("context-menu-row", ix))
                    .h(px(t.ty.row()))
                    .px(px(space::M))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(space::XL))
                    .text_color(if on { t.fg } else { t.faint })
                    .when(on, |d| d.cursor_pointer().hover(|d| d.bg(t.highlight)))
                    .child(item.label)
                    .children(
                        item.keys
                            .map(|k| div().caption(t).text_color(t.faint).child(k)),
                    )
                    .when_some(item.on_click, move |d, f| {
                        d.on_click(move |_, window, cx| {
                            dismiss(window, cx);
                            f(window, cx);
                        })
                    })
                    .into_any_element()
            }
        })
        .collect();
    let menu = div()
        .occlude()
        .min_w(px(200.))
        .py(px(space::XS))
        .bg(t.surface)
        .border_1()
        .border_color(t.line_strong)
        .body(t)
        .flex()
        .flex_col()
        .on_mouse_down_out(move |_, window, cx| dismiss(window, cx))
        .children(rows);
    deferred(anchored().position(pos).snap_to_window().child(menu))
        .with_priority(1)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(entries: &[Entry]) -> Vec<(&str, bool)> {
        entries
            .iter()
            .map(|e| match e {
                Entry::Item(i) => (i.label.as_ref(), i.enabled()),
                Entry::Separator => ("-", false),
            })
            .collect()
    }

    fn noop() -> Handler {
        std::rc::Rc::new(|_, _| {})
    }

    fn edit(sel: bool, paste: bool, editable: bool) -> Vec<Entry> {
        edit_entries(
            EditState {
                has_selection: sel,
                can_paste: paste,
                editable,
            },
            EditHandlers {
                cut: noop(),
                copy: noop(),
                paste: noop(),
                select_all: noop(),
            },
        )
    }

    #[test]
    fn edit_menu_enables_by_state() {
        assert_eq!(
            shape(&edit(true, true, true)),
            vec![
                ("Cut", true),
                ("Copy", true),
                ("Paste", true),
                ("-", false),
                ("Select all", true)
            ]
        );
        assert_eq!(
            shape(&edit(false, false, true)),
            vec![
                ("Cut", false),
                ("Copy", false),
                ("Paste", false),
                ("-", false),
                ("Select all", true)
            ]
        );
    }

    #[test]
    fn read_only_surfaces_have_no_cut() {
        // The terminal: copy what's selected, paste sends to the program.
        assert_eq!(
            shape(&edit(true, true, false)),
            vec![
                ("Copy", true),
                ("Paste", true),
                ("-", false),
                ("Select all", true)
            ]
        );
    }

    #[test]
    fn shortcut_hints_use_the_platform_modifier() {
        let e = edit(true, true, true);
        let Entry::Item(copy) = &e[1] else { panic!() };
        let want = if cfg!(target_os = "macos") {
            "⌘C"
        } else {
            "Ctrl+C"
        };
        assert_eq!(copy.keys.as_deref(), Some(want));
    }

    #[test]
    fn right_click_inside_the_selection_keeps_it() {
        assert!(keeps_selection(&(2..8), 2));
        assert!(keeps_selection(&(2..8), 5));
        assert!(keeps_selection(&(2..8), 8));
    }

    #[test]
    fn right_click_elsewhere_moves_the_cursor() {
        assert!(!keeps_selection(&(2..8), 9));
        assert!(!keeps_selection(&(2..8), 0));
        // No selection: always move the cursor to the click.
        assert!(!keeps_selection(&(4..4), 4));
    }
}
