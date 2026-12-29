//! The app's icons: Lucide, the set the phone app uses (its
//! `mobile/lib/kit/icons.dart` picks the same icon for the same thing).
//!
//! They come from a font, so an icon takes the text colour around it,
//! hover included. `assets/fonts/lucide/lucide.ttf` holds only the icons
//! listed here: run `scripts/icon-font.py` after adding one.

use gpui::{Div, FontWeight, ParentElement, SharedString, Styled, div, px};
use sai_theme::{FONT_ICONS, Theme};

macro_rules! icons {
    ($($name:ident = $c:literal,)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Icon { $($name),* }

        impl Icon {
            pub const ALL: &[Icon] = &[$(Icon::$name),*];

            pub fn glyph(self) -> char {
                match self { $(Icon::$name => $c),* }
            }
        }
    };
}

// Name, code point, and the icon's name in Lucide (read by the script).
#[rustfmt::skip]
icons! {
    Close = '\u{e1b2}', // x
    Plus = '\u{e13d}', // plus
    Minus = '\u{e11c}', // minus
    Check = '\u{e06c}', // check
    ChevronRight = '\u{e06f}', // chevron-right
    ChevronDown = '\u{e06d}', // chevron-down
    ChevronLeft = '\u{e06e}', // chevron-left
    ChevronsLeft = '\u{e072}', // chevrons-left
    ChevronsRight = '\u{e073}', // chevrons-right
    ArrowUp = '\u{e04a}', // arrow-up
    ArrowDown = '\u{e042}', // arrow-down
    Swap = '\u{e24a}', // arrow-left-right
    Reload = '\u{e149}', // rotate-cw
    Undo = '\u{e2a1}', // undo-2
    Branch = '\u{e0e2}', // git-branch
    Settings = '\u{e154}', // settings
    Attach = '\u{e12d}', // paperclip
    Play = '\u{e13c}', // play
    External = '\u{e0b9}', // external-link
    Folder = '\u{e0d7}', // folder
    FolderOpen = '\u{e247}', // folder-open
    File = '\u{e0c0}', // file
    Box = '\u{e167}', // square
    BoxChecked = '\u{e559}', // square-check
    Radio = '\u{e076}', // circle
    RadioOn = '\u{e345}', // circle-dot
    Restore = '\u{e09e}', // copy
    Terminal = '\u{e181}', // terminal
    FileText = '\u{e0cc}', // file-text
    Pencil = '\u{e1f9}', // pencil
    Search = '\u{e151}', // search
    Globe = '\u{e0e8}', // globe
    Wrench = '\u{e1b1}', // wrench
    Agent = '\u{e1bb}', // bot
    Brain = '\u{e3c6}', // brain
}

/// An icon sized for a row or button, in the colour of the text around it.
pub fn icon(t: &Theme, i: Icon) -> Div {
    icon_sized(i, t.ty.icon())
}

/// An icon `size` px square.
pub fn icon_sized(i: Icon, size: f32) -> Div {
    div()
        .flex_none()
        .w(px(size))
        .h(px(size))
        .font_family(FONT_ICONS)
        .font_weight(FontWeight::NORMAL)
        .text_size(px(size))
        .line_height(px(size))
        .child(SharedString::from(i.glyph().to_string()))
}

/// The caret of something that opens and closes.
pub fn caret(t: &Theme, open: bool) -> Div {
    icon(
        t,
        if open {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        },
    )
}

/// The icon for a tool call, by the tool's name (Claude's and Codex's).
pub fn tool_icon(name: &str) -> Icon {
    match name {
        "Bash" | "bash" | "shell" | "exec_command" | "run_command" => Icon::Terminal,
        "Read" | "read_file" | "view" => Icon::FileText,
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" | "edit_file" | "write_file"
        | "apply_patch" => Icon::Pencil,
        "Grep" | "Glob" | "search" | "grep" | "find" | "LS" => Icon::Search,
        "WebFetch" | "WebSearch" | "web_search" | "fetch" => Icon::Globe,
        "Task" | "Agent" => Icon::Agent,
        _ => Icon::Wrench,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The code points `cmap` format 4 subtables of a TrueType font map.
    fn covered(font: &[u8]) -> Vec<u32> {
        let u16_at = |o: usize| u16::from_be_bytes([font[o], font[o + 1]]) as usize;
        let u32_at = |o: usize| (u16_at(o) << 16) | u16_at(o + 2);
        let cmap = (0..u16_at(4))
            .map(|i| 12 + i * 16)
            .find(|&r| &font[r..r + 4] == b"cmap")
            .map(|r| u32_at(r + 8))
            .unwrap();
        let mut out = Vec::new();
        for i in 0..u16_at(cmap + 2) {
            let sub = cmap + u32_at(cmap + 4 + i * 8 + 4);
            if u16_at(sub) != 4 {
                continue;
            }
            let segs = u16_at(sub + 6) / 2;
            for s in 0..segs {
                let end = u16_at(sub + 14 + s * 2);
                let start = u16_at(sub + 16 + segs * 2 + s * 2);
                out.extend((start..=end).map(|c| c as u32));
            }
        }
        out
    }

    #[test]
    fn the_bundled_font_has_every_icon() {
        let have = covered(sai_theme::ICON_FONT);
        // Without an "m", GPUI skips the font.
        assert!(have.contains(&('m' as u32)));
        for i in Icon::ALL {
            assert!(
                have.contains(&(i.glyph() as u32)),
                "{i:?} is missing: run scripts/icon-font.py"
            );
        }
    }

    /// Every icon gets a glyph with pixels from the platform's own text
    /// system (DirectWrite or cosmic-text).
    #[test]
    #[cfg_attr(target_os = "macos", ignore = "GPUI needs the main thread there")]
    fn every_icon_is_drawn() {
        // Headless, GPUI has no real text system on Windows.
        let text = gpui_platform::current_platform(!cfg!(windows)).text_system();
        text.add_fonts(
            sai_theme::FONTS
                .iter()
                .map(|f| std::borrow::Cow::Borrowed(*f))
                .collect(),
        )
        .unwrap();
        let font_id = text.font_id(&gpui::font(FONT_ICONS)).unwrap();
        for i in Icon::ALL {
            let s = i.glyph().to_string();
            let run = gpui::FontRun {
                len: s.len(),
                font_id,
            };
            let line = text.layout_line(&s, px(16.), &[run]);
            assert_eq!(line.width, px(16.), "{i:?} isn't laid out");
            assert_eq!(line.runs.len(), 1, "{i:?}");
            assert_eq!(line.runs[0].font_id, font_id, "{i:?} is from another font");
            let params = gpui::RenderGlyphParams {
                font_id,
                glyph_id: line.runs[0].glyphs.iter().next().unwrap().id,
                font_size: px(16.),
                subpixel_variant: Default::default(),
                scale_factor: 1.,
                is_emoji: false,
                subpixel_rendering: false,
                dilation: 0,
            };
            let bounds = text.glyph_raster_bounds(&params).unwrap();
            let (_, pixels) = text.rasterize_glyph(&params, bounds).unwrap();
            assert!(pixels.iter().any(|p| *p > 0), "{i:?} is blank");
            if i == &Icon::Plus {
                // Side bearings of zero drew every icon too far left.
                let mid = bounds.origin.x.0 as f32 + bounds.size.width.0 as f32 / 2.;
                assert!((7. ..=9.).contains(&mid), "off center: {bounds:?}");
            }
        }
    }

    #[test]
    fn tools_have_their_icon() {
        assert_eq!(tool_icon("Bash"), Icon::Terminal);
        assert_eq!(tool_icon("apply_patch"), Icon::Pencil);
        assert_eq!(tool_icon("mcp__x__y"), Icon::Wrench);
    }
}
