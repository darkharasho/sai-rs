//! The option menu of a `<select>` in an offscreen page, drawn by GPUI.
//!
//! WebKitGTK would open its own GTK popup menu, which on Wayland can't be
//! placed relative to an offscreen window (it maps nowhere near the select,
//! or not at all). `OffscreenView` takes WebKit's `show-option-menu` signal
//! instead, keeps the items here, and `WebPane` draws the list. Keys and
//! placement are pure functions so they can be tested.
use gpui::{Bounds, Pixels, Point, point, px};

/// An open option menu: its items as (label, enabled), the item the select
/// had chosen, and the select's bounds (the menu opens under them).
#[derive(Clone, Debug, PartialEq)]
pub struct OptionMenuState {
    pub items: Vec<(String, bool /*enabled*/)>,
    pub selected: Option<usize>,
    pub anchor: Bounds<Pixels>,
}

impl OptionMenuState {
    /// The item highlighted when the menu opens: the chosen one, else the
    /// first enabled one, else 0.
    pub fn first_highlight(&self) -> usize {
        self.selected
            .filter(|&i| self.enabled(i))
            .or_else(|| (0..self.items.len()).find(|&i| self.enabled(i)))
            .unwrap_or(0)
    }

    pub fn enabled(&self, i: usize) -> bool {
        self.items.get(i).is_some_and(|(_, e)| *e)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuAction {
    /// Highlight this item.
    Move(usize),
    /// Pick this item and close.
    Choose(usize),
    /// Close without picking.
    Close,
    None,
}

/// What a key (GPUI key name) does in an open menu with `highlighted` lit.
/// Moves skip disabled items and stop at either end.
pub fn menu_key(state: &OptionMenuState, highlighted: usize, key: &str) -> MenuAction {
    let n = state.items.len();
    let enabled = |i: &usize| state.enabled(*i);
    match key {
        "down" => MenuAction::Move(
            (highlighted + 1..n)
                .find(enabled)
                .unwrap_or(highlighted.min(n.saturating_sub(1))),
        ),
        "up" => MenuAction::Move(
            (0..highlighted.min(n))
                .rev()
                .find(enabled)
                .unwrap_or(highlighted),
        ),
        "home" | "pageup" => MenuAction::Move((0..n).find(enabled).unwrap_or(highlighted)),
        "end" | "pagedown" => MenuAction::Move((0..n).rev().find(enabled).unwrap_or(highlighted)),
        "enter" | "space" if state.enabled(highlighted) => MenuAction::Choose(highlighted),
        "escape" | "tab" => MenuAction::Close,
        _ => MenuAction::None,
    }
}

/// Height of one menu row, in logical pixels.
pub const ROW_H: f32 = 22.;
/// Rows shown before the menu scrolls.
pub const MAX_ROWS: usize = 16;

/// The menu's height for `n` items.
pub fn menu_height(n: usize) -> Pixels {
    px(ROW_H * n.clamp(1, MAX_ROWS) as f32 + 2.) // + the 1 px borders
}

/// Where the menu's top-left goes, in window coordinates: under the anchor,
/// or above it when there's no room below in a window `window_h` tall and
/// there is room above. Without room either way it stays under the anchor
/// (GPUI's `anchored` then keeps it inside the window).
pub fn menu_origin(anchor: Bounds<Pixels>, height: Pixels, window_h: Pixels) -> Point<Pixels> {
    let below = anchor.origin.y + anchor.size.height;
    let y = if below + height > window_h && anchor.origin.y - height >= px(0.) {
        anchor.origin.y - height
    } else {
        below
    };
    point(anchor.origin.x, y)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::size;

    fn st() -> OptionMenuState {
        OptionMenuState {
            items: vec![("a".into(), true), ("b".into(), false), ("c".into(), true)],
            selected: Some(0),
            anchor: Bounds::default(),
        }
    }
    #[test]
    fn down_skips_disabled() {
        assert_eq!(menu_key(&st(), 0, "down"), MenuAction::Move(2));
    }
    #[test]
    fn up_stops_at_top() {
        assert_eq!(menu_key(&st(), 0, "up"), MenuAction::Move(0));
    }
    #[test]
    fn enter_chooses() {
        assert_eq!(menu_key(&st(), 2, "enter"), MenuAction::Choose(2));
    }
    #[test]
    fn escape_closes() {
        assert_eq!(menu_key(&st(), 0, "escape"), MenuAction::Close);
    }
    #[test]
    fn down_stops_at_bottom_and_up_skips_disabled() {
        assert_eq!(menu_key(&st(), 2, "down"), MenuAction::Move(2));
        assert_eq!(menu_key(&st(), 2, "up"), MenuAction::Move(0));
    }
    #[test]
    fn disabled_item_isnt_chosen() {
        assert_eq!(menu_key(&st(), 1, "enter"), MenuAction::None);
    }
    #[test]
    fn first_highlight_skips_disabled_selection() {
        let mut s = st();
        s.selected = Some(1);
        assert_eq!(s.first_highlight(), 0);
        s.selected = None;
        s.items[0].1 = false;
        assert_eq!(s.first_highlight(), 2);
    }
    #[test]
    fn menu_flips_above_without_room_below() {
        let anchor = Bounds::new(point(px(10.), px(500.)), size(px(100.), px(30.)));
        assert_eq!(
            menu_origin(anchor, px(68.), px(1000.)),
            point(px(10.), px(530.))
        );
        assert_eq!(
            menu_origin(anchor, px(68.), px(560.)),
            point(px(10.), px(432.))
        );
        // No room above either: stay below.
        assert_eq!(
            menu_origin(anchor, px(600.), px(560.)),
            point(px(10.), px(530.))
        );
    }
}
