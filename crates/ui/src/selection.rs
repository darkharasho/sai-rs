//! Mouse text selection across many separately laid-out paragraphs (a chat
//! transcript). Each paragraph registers its text and layout under a
//! [`Key`] in document order; the view owning the [`Registry`] turns mouse
//! positions into `(Key, byte)` points and reads the selected text back.

use std::{cell::RefCell, collections::BTreeMap, ops::Range, rc::Rc};

use gpui::{
    AnyElement, Bounds, Hsla, IntoElement, ParentElement, Pixels, Point, SharedString, Styled,
    TextLayout, TextRun, canvas, div,
};

/// `(item, block, paragraph)`; ordering is document order.
pub type Key = (usize, usize, usize);

/// A point in the selectable text: paragraph and byte offset into it.
pub type Pos = (Key, usize);

pub type Shared = Rc<RefCell<Registry>>;

struct Entry {
    text: SharedString,
    /// `None` for text that copies but can't be hit (drawn cell by cell).
    layout: Option<TextLayout>,
    /// Put before this paragraph when it follows another in copied text.
    joiner: &'static str,
    /// Where it was drawn (clipped to what's visible), and in which frame.
    visible: Option<(Bounds<Pixels>, u64)>,
}

#[derive(Default)]
pub struct Registry {
    entries: BTreeMap<Key, Entry>,
    frame: u64,
    anchor: Option<Pos>,
    head: Option<Pos>,
    /// A drag is extending the selection.
    pub dragging: bool,
}

impl Registry {
    pub fn shared() -> Shared {
        Rc::new(RefCell::new(Self::default()))
    }

    /// Call at the start of each render, before paragraphs register.
    pub fn begin_frame(&mut self) {
        self.frame += 1;
    }

    /// Forget everything (the transcript was replaced).
    pub fn reset(&mut self) {
        self.entries.clear();
        self.clear();
    }

    pub fn register(
        &mut self,
        key: Key,
        text: SharedString,
        layout: Option<TextLayout>,
        joiner: &'static str,
    ) {
        let visible = self.entries.get(&key).and_then(|e| e.visible);
        self.entries.insert(
            key,
            Entry {
                text,
                layout,
                joiner,
                visible,
            },
        );
    }

    fn place(&mut self, key: Key, bounds: Bounds<Pixels>) {
        let frame = self.frame;
        if let Some(e) = self.entries.get_mut(&key) {
            e.visible = Some((bounds, frame));
        }
    }

    /// The paragraph and byte under (or nearest to) `pos`, among those drawn
    /// this frame.
    pub fn hit(&self, pos: Point<Pixels>) -> Option<Pos> {
        let drawn = || {
            self.entries.iter().filter_map(|(k, e)| {
                let (b, f) = e.visible?;
                (f == self.frame).then_some((k, e, b, e.layout.as_ref()?))
            })
        };
        let index = |layout: &TextLayout| {
            let i = layout.index_for_position(pos).unwrap_or_else(|i| i);
            i.min(layout.len())
        };
        if let Some((k, _, _, l)) = drawn().find(|(_, _, b, _)| b.contains(&pos)) {
            return Some((*k, index(l)));
        }
        // Beside a paragraph: the nearest point on its line.
        if let Some((k, _, _, l)) =
            drawn().find(|(_, _, b, _)| b.top() <= pos.y && pos.y < b.bottom())
        {
            return Some((*k, index(l)));
        }
        // Between paragraphs: the end of the one above.
        match drawn().rfind(|(_, _, b, _)| b.top() <= pos.y) {
            Some((k, e, _, _)) => Some((*k, e.text.len())),
            None => drawn().next().map(|(k, _, _, _)| (*k, 0)),
        }
    }

    pub fn start(&mut self, at: Pos) {
        self.anchor = Some(at);
        self.head = Some(at);
        self.dragging = true;
    }

    pub fn extend(&mut self, to: Pos) {
        if self.anchor.is_some() {
            self.head = Some(to);
        }
    }

    pub fn clear(&mut self) {
        self.anchor = None;
        self.head = None;
        self.dragging = false;
    }

    /// Select the word around `at` (double-click).
    pub fn select_word(&mut self, at: Pos) {
        let Some(e) = self.entries.get(&at.0) else {
            return;
        };
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let text = e.text.as_ref();
        let i = floor_char(text, at.1);
        let start = text[..i]
            .char_indices()
            .rev()
            .take_while(|(_, c)| is_word(*c))
            .last()
            .map_or(i, |(j, _)| j);
        let end = text[i..]
            .char_indices()
            .find(|(_, c)| !is_word(*c))
            .map_or(text.len(), |(j, _)| i + j);
        self.anchor = Some((at.0, start));
        self.head = Some((at.0, end));
    }

    /// Select the whole paragraph at `at` (triple-click).
    pub fn select_paragraph(&mut self, at: Pos) {
        if let Some(e) = self.entries.get(&at.0) {
            self.anchor = Some((at.0, 0));
            self.head = Some((at.0, e.text.len()));
        }
    }

    /// Select every registered paragraph whose key starts with `item`, or
    /// everything with `None`.
    pub fn select_all(&mut self, item: Option<usize>) {
        let mut keys = self
            .entries
            .iter()
            .filter(|(k, _)| item.is_none_or(|i| k.0 == i))
            .map(|(k, e)| (*k, e.text.len()));
        let (Some(first), last) = (keys.next(), keys.next_back()) else {
            return;
        };
        self.anchor = Some((first.0, 0));
        self.head = Some(last.unwrap_or(first));
    }

    fn ordered(&self) -> Option<(Pos, Pos)> {
        let (a, h) = (self.anchor?, self.head?);
        let (s, e) = if a <= h { (a, h) } else { (h, a) };
        (s != e).then_some((s, e))
    }

    pub fn has_selection(&self) -> bool {
        self.ordered().is_some()
    }

    /// The selected bytes of paragraph `key` (of length `len`).
    pub fn range_for(&self, key: Key, len: usize) -> Option<Range<usize>> {
        let (s, e) = self.ordered()?;
        if key < s.0 || key > e.0 {
            return None;
        }
        let from = if key == s.0 { s.1.min(len) } else { 0 };
        let to = if key == e.0 { e.1.min(len) } else { len };
        (from < to).then_some(from..to)
    }

    pub fn selected_text(&self) -> Option<String> {
        let (s, e) = self.ordered()?;
        let mut out = String::new();
        for (k, entry) in self.entries.range(s.0..=e.0) {
            let text = entry.text.as_ref();
            let Some(r) = self.range_for(*k, text.len()) else {
                continue;
            };
            let r = floor_char(text, r.start)..floor_char(text, r.end);
            if !out.is_empty() {
                out.push_str(entry.joiner);
            }
            out.push_str(&text[r]);
        }
        (!out.is_empty()).then_some(out)
    }
}

fn floor_char(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Wrap a laid-out paragraph so it records where it was drawn.
pub fn track(reg: &Shared, key: Key, el: impl IntoElement) -> AnyElement {
    let reg = reg.clone();
    div()
        .relative()
        .child(el)
        .child(
            canvas(
                move |bounds, window, _| {
                    let mask = window.content_mask().bounds;
                    reg.borrow_mut().place(key, bounds.intersect(&mask));
                },
                |_, _, _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
        .into_any_element()
}

/// Give `runs` the selection background over `sel`, splitting runs at its
/// edges.
pub fn highlight_runs(runs: Vec<TextRun>, sel: Option<Range<usize>>, color: Hsla) -> Vec<TextRun> {
    let Some(sel) = sel else {
        return runs;
    };
    let mut out = Vec::with_capacity(runs.len() + 2);
    let mut at = 0;
    for run in runs {
        let (start, end) = (at, at + run.len);
        at = end;
        let cuts = [
            start,
            sel.start.clamp(start, end),
            sel.end.clamp(start, end),
            end,
        ];
        for w in cuts.windows(2) {
            if w[1] > w[0] {
                let mut part = run.clone();
                part.len = w[1] - w[0];
                if w[0] >= sel.start && w[1] <= sel.end {
                    part.background_color = Some(color);
                }
                out.push(part);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reg(texts: &[(Key, &'static str)]) -> Registry {
        let mut r = Registry::default();
        for (k, t) in texts {
            r.register(*k, (*t).into(), None, "\n\n");
        }
        r
    }

    #[test]
    fn copies_across_paragraphs_either_direction() {
        let mut r = reg(&[
            ((0, 0, 0), "hello world"),
            ((0, 1, 0), "second"),
            ((2, 0, 0), "third"),
        ]);
        r.start(((2, 0, 0), 3));
        r.extend(((0, 0, 0), 6));
        assert_eq!(r.selected_text().unwrap(), "world\n\nsecond\n\nthi");
        assert_eq!(r.range_for((0, 1, 0), 6), Some(0..6));
        assert_eq!(r.range_for((0, 0, 0), 11), Some(6..11));
        assert_eq!(r.range_for((3, 0, 0), 5), None);
    }

    #[test]
    fn empty_selection_is_none() {
        let mut r = reg(&[((0, 0, 0), "abc")]);
        r.start(((0, 0, 0), 1));
        assert!(!r.has_selection());
        assert!(r.selected_text().is_none());
    }

    #[test]
    fn word_and_all() {
        let mut r = reg(&[
            ((1, 0, 0), "run cargo_test now"),
            ((1, 0, 1), "x"),
            ((2, 0, 0), "y"),
        ]);
        r.select_word(((1, 0, 0), 7));
        assert_eq!(r.selected_text().unwrap(), "cargo_test");
        r.select_all(Some(1));
        assert_eq!(r.selected_text().unwrap(), "run cargo_test now\n\nx");
    }
}
