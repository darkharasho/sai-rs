//! The workspace window: title bar, rail, sidebar, chat, right pane, status
//! bar, plus the command palette overlay and pane resizing.

use std::path::PathBuf;

use gpui::{
    BorrowAppContext,
    AnyView, App, Context, Entity, FocusHandle, Focusable, FontWeight, MouseButton,
    MouseMoveEvent, SharedString, Subscription, Window, div, prelude::*, px, relative,
};
use sai_theme::{FONT_MONO, FONT_SANS, Theme};
use sai_ui::{InputEvent, TextInput, crosshair, keycap, label, panel_header};
use sai_webview::{WebContent, WebPane};

use crate::{
    actions::*,
    app_settings::AppSettings,
    titlebar,
    palette::{CommandPalette, PaletteEvent},
};

const RAIL_W: f32 = 48.;
const HANDLE_W: f32 = 5.;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SidebarView {
    Chats,
    Files,
    Git,
    Search,
    Terminal,
}

impl SidebarView {
    const ALL: [SidebarView; 5] =
        [Self::Chats, Self::Files, Self::Git, Self::Search, Self::Terminal];

    fn number(self) -> &'static str {
        match self {
            Self::Chats => "01",
            Self::Files => "02",
            Self::Git => "03",
            Self::Search => "04",
            Self::Terminal => "05",
        }
    }

    fn short(self) -> &'static str {
        match self {
            Self::Chats => "CHT",
            Self::Files => "FIL",
            Self::Git => "GIT",
            Self::Search => "SRC",
            Self::Terminal => "TRM",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Chats => "Chats",
            Self::Files => "Files",
            Self::Git => "Git",
            Self::Search => "Search",
            Self::Terminal => "Terminal",
        }
    }

    fn action(self) -> Box<dyn gpui::Action> {
        match self {
            Self::Chats => Box::new(ShowChats),
            Self::Files => Box::new(ShowFiles),
            Self::Git => Box::new(ShowGit),
            Self::Search => Box::new(ShowSearch),
            Self::Terminal => Box::new(ShowTerminal),
        }
    }
}

#[derive(Clone, Copy)]
enum Drag {
    Sidebar,
    Split,
}

struct Message {
    from_user: bool,
    text: SharedString,
}

pub struct Shell {
    focus: FocusHandle,
    pub right: Option<AnyView>,
    pub right_title: SharedString,
    pub backend: SharedString,
    root: PathBuf,
    sidebar: SidebarView,
    sidebar_visible: bool,
    sidebar_width: f32,
    chat_share: f32,
    drag: Option<Drag>,
    composer: Entity<TextInput>,
    messages: Vec<Message>,
    palette: Option<(Entity<CommandPalette>, Subscription)>,
    prev_focus: Option<FocusHandle>,
    _subs: Vec<Subscription>,
}

impl Shell {
    pub fn new(
        right: Option<AnyView>,
        right_title: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let composer = cx.new(|cx| TextInput::new("Ask anything…  (Enter to send)", cx));
        let mut subs = vec![cx.subscribe_in(&composer, window, |this, input, ev, _, cx| {
            if let InputEvent::Submit = ev {
                let text = input.read(cx).text().trim().to_string();
                if text.is_empty() {
                    return;
                }
                this.messages.push(Message { from_user: true, text: text.into() });
                this.messages.push(Message {
                    from_user: false,
                    text: "Providers aren't connected yet (phase 2).".into(),
                });
                input.update(cx, |i, cx| i.set_text("", cx));
                cx.notify();
            }
        })];
        subs.push(cx.observe_global_in::<AppSettings>(window, |this, _, cx| {
            this.load_layout(cx);
            cx.notify();
        }));
        let mut this = Self {
            focus: cx.focus_handle(),
            right,
            right_title: right_title.into(),
            backend: "".into(),
            root: std::env::current_dir().unwrap_or_default(),
            sidebar: SidebarView::Files,
            sidebar_visible: true,
            sidebar_width: 220.,
            chat_share: 0.5,
            drag: None,
            composer,
            messages: Vec::new(),
            palette: None,
            prev_focus: None,
            _subs: subs,
        };
        this.load_layout(cx);
        window.focus(&this.focus, cx);
        this
    }

    fn load_layout(&mut self, cx: &App) {
        let l = &AppSettings::get(cx).layout;
        self.sidebar_visible = l.sidebar_visible;
        self.sidebar_width = l.sidebar_width;
        self.chat_share = l.chat_share;
    }

    // ---- actions -------------------------------------------------------

    fn command_palette(&mut self, _: &CommandPalette_, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_some() {
            return;
        }
        let commands = CommandPalette::collect(window, cx);
        self.prev_focus = window.focused(cx);
        let palette = cx.new(|cx| CommandPalette::new(commands, window, cx));
        let sub = cx.subscribe_in(&palette, window, |this, _, ev, window, cx| {
            let action = match ev {
                PaletteEvent::Confirm(a) => Some(a.boxed_clone()),
                PaletteEvent::Dismiss => None,
            };
            this.close_palette(window, cx);
            if let Some(action) = action {
                window.defer(cx, move |window, cx| window.dispatch_action(action, cx));
            }
        });
        window.focus(&palette.focus_handle(cx), cx);
        self.palette = Some((palette, sub));
        cx.notify();
    }

    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette = None;
        let target = self.prev_focus.take().unwrap_or_else(|| self.focus.clone());
        window.focus(&target, cx);
        cx.notify();
    }

    fn toggle_sidebar(&mut self, _: &ToggleSidebar, _: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_visible = !self.sidebar_visible;
        cx.notify();
    }

    fn show(&mut self, view: SidebarView, cx: &mut Context<Self>) {
        if self.sidebar_visible && self.sidebar == view {
            self.sidebar_visible = false;
        } else {
            self.sidebar = view;
            self.sidebar_visible = true;
        }
        cx.notify();
    }

    fn focus_chat(&mut self, _: &FocusChat, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.composer.focus_handle(cx), cx);
    }

    fn open_settings(&mut self, _: &OpenSettings, _: &mut Window, cx: &mut Context<Self>) {
        let file = &cx.global::<AppSettings>().file;
        match file.ensure_exists() {
            Ok(()) => cx.open_with_system(&file.path.clone()),
            Err(e) => self.backend = format!("can't create settings: {e}").into(),
        }
        cx.notify();
    }

    fn reload_settings(&mut self, _: &ReloadSettings, _: &mut Window, cx: &mut Context<Self>) {
        cx.update_global::<AppSettings, _>(|s, _| s.file.reload());
        crate::app_settings::reapply(cx);
    }

    fn reveal_config(&mut self, _: &RevealConfigDir, _: &mut Window, cx: &mut Context<Self>) {
        let dir = sai_settings::config_dir();
        let _ = std::fs::create_dir_all(&dir);
        cx.open_with_system(&dir);
    }

    fn open_web_demo(&mut self, _: &OpenWebDemo, _: &mut Window, cx: &mut Context<Self>) {
        self.right = Some(
            cx.new(|_| WebPane::new(WebContent::Html(crate::WEB_SPIKE_HTML.into()))).into(),
        );
        self.right_title = "Web".into();
        cx.notify();
    }

    // ---- resizing ------------------------------------------------------

    fn on_drag_move(&mut self, ev: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.drag else { return };
        if ev.pressed_button != Some(MouseButton::Left) {
            self.drag = None;
            return;
        }
        let x = f32::from(ev.position.x);
        match drag {
            Drag::Sidebar => self.sidebar_width = (x - RAIL_W).clamp(120., 800.),
            Drag::Split => {
                let left = RAIL_W + if self.sidebar_visible { self.sidebar_width } else { 0. };
                let width = f32::from(window.viewport_size().width) - left;
                if width > 0. {
                    self.chat_share = ((x - left) / width).clamp(0.2, 0.8);
                }
            }
        }
        cx.notify();
    }

    fn handle(&self, t: &Theme, drag: Drag, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id(match drag {
                Drag::Sidebar => "drag-sidebar",
                Drag::Split => "drag-split",
            })
            .flex_none()
            .w(px(HANDLE_W))
            .h_full()
            .flex()
            .justify_center()
            .cursor_col_resize()
            .child(div().w(px(1.)).h_full().bg(t.line))
            .hover(|d| d.bg(t.highlight))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.drag = Some(drag);
                    cx.stop_propagation();
                }),
            )
    }

    // ---- regions -------------------------------------------------------

    fn title_bar(&self, t: &Theme, window: &Window, cx: &App) -> impl IntoElement {
        let palette_keys = window.keystroke_text_for(&CommandPalette_, cx);
        let project = self
            .root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "~".into());
        let inset = titlebar::leading_inset();
        let bar = div()
            .id("titlebar")
            .flex_none()
            .h(px(titlebar::HEIGHT))
            .flex()
            .items_center()
            .bg(t.surface)
            .border_b_1()
            .border_color(t.line)
            .pl(inset)
            .child(
                div()
                    .w(px(RAIL_W))
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_r_1()
                    .border_color(t.line)
                    .child(titlebar::logo(t, 20.)),
            )
            .child(
                div()
                    .px(px(14.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .font_family(FONT_MONO)
                    .text_size(px(12.))
                    .text_color(t.muted)
                    .child(div().text_color(t.fg).font_weight(FontWeight::BOLD).child("sai-rs"))
                    .child(div().text_color(t.faint).child("/"))
                    .child(project)
                    .child(div().text_color(t.faint).child("/"))
                    .child(self.right_title.clone()),
            )
            .child(div().flex_1())
            .child(
                div()
                    .id("palette-button")
                    .mr(px(10.))
                    .px(px(8.))
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .border_1()
                    .border_color(t.line)
                    .hover(|d| d.bg(t.highlight))
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(CommandPalette_), cx))
                    .child(label("Commands", t.muted))
                    .child(keycap(t, palette_keys)),
            )
            .children(titlebar::window_buttons(t, window));
        titlebar::draggable(bar)
    }

    fn rail(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex_none()
            .w(px(RAIL_W))
            .h_full()
            .bg(t.surface)
            .border_r_1()
            .border_color(t.line)
            .flex()
            .flex_col()
            .items_center()
            .pt(px(8.))
            .gap(px(2.))
            .children(SidebarView::ALL.into_iter().map(|v| {
                let on = self.sidebar_visible && self.sidebar == v;
                let (bg, fg) = if on { (t.fg, t.bg) } else { (t.surface, t.faint) };
                div()
                    .id(v.short())
                    .w(px(36.))
                    .h(px(34.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .bg(bg)
                    .text_color(fg)
                    .when(!on, |d| d.hover(|d| d.bg(t.highlight).text_color(t.muted)))
                    .cursor_pointer()
                    .font_family(FONT_MONO)
                    .text_size(px(10.))
                    .line_height(px(11.))
                    .on_click(cx.listener(move |this, _, _, cx| this.show(v, cx)))
                    .child(v.number())
                    .child(v.short())
            }))
    }

    fn sidebar(&self, t: &Theme, window: &Window, cx: &App) -> impl IntoElement {
        let keys = window.keystroke_text_for(self.sidebar.action().as_ref(), cx);
        let mono = AppSettings::get(cx).ui.mono_size;
        let body = match self.sidebar {
            SidebarView::Files => self.file_list(t).into_any_element(),
            v => div()
                .p(px(12.))
                .text_color(t.faint)
                .child(match v {
                    SidebarView::Chats => "Chat history lands in phase 2.",
                    SidebarView::Git => "Git lands in phase 6.",
                    SidebarView::Search => "Project search lands in phase 6.",
                    SidebarView::Terminal => "The terminal lands in phase 5.",
                    SidebarView::Files => unreachable!(),
                })
                .into_any_element(),
        };
        div()
            .flex_none()
            .w(px(self.sidebar_width))
            .h_full()
            .bg(t.surface)
            .flex()
            .flex_col()
            .overflow_hidden()
            .font_family(FONT_MONO)
            .text_size(px(mono))
            .line_height(px(mono + 8.))
            .child(panel_header(t, self.sidebar.number(), self.sidebar.title(), Some(keycap(t, keys))))
            .child(body)
    }

    /// Top level of the project folder. The real tree lands with the editor.
    fn file_list(&self, t: &Theme) -> impl IntoElement {
        let mut entries: Vec<(bool, String)> = std::fs::read_dir(&self.root)
            .map(|rd| {
                rd.filter_map(Result::ok)
                    .map(|e| {
                        let dir = e.file_type().map(|f| f.is_dir()).unwrap_or(false);
                        (dir, e.file_name().to_string_lossy().into_owned())
                    })
                    .filter(|(_, n)| n != ".git")
                    .collect()
            })
            .unwrap_or_default();
        entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase())));
        div().py(px(6.)).children(entries.into_iter().map(|(dir, name)| {
            div()
                .px(px(12.))
                .text_color(if dir { t.fg } else { t.muted })
                .child(if dir { format!("▸ {name}") } else { format!("  {name}") })
        }))
    }

    fn chat(&self, t: &Theme, window: &Window, cx: &App) -> impl IntoElement {
        let keys = window.keystroke_text_for(&FocusChat, cx);
        let ui = &AppSettings::get(cx).ui;
        let provider = AppSettings::get(cx).chat.provider.clone();
        let composer_focused = self.composer.focus_handle(cx).is_focused(window);
        div()
            .flex_none()
            .w(relative(self.chat_share))
            .h_full()
            .flex()
            .flex_col()
            .child(panel_header(t, "01", "Chat", Some(keycap(t, keys))))
            .child(
                div()
                    .id("chat-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .p(px(22.))
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .font_family(FONT_SANS)
                    .text_size(px(ui.font_size))
                    .when(self.messages.is_empty(), |d| {
                        d.child(
                            div()
                                .flex()
                                .gap(px(6.))
                                .font_family(FONT_MONO)
                                .text_size(px(11.5))
                                .text_color(t.muted)
                                .child(div().text_color(t.accent).child("[00:00.0]"))
                                .child("AWAITING PROVIDERS")
                                .child(div().w(px(7.)).h(px(13.)).bg(t.accent)),
                        )
                    })
                    .children(self.messages.iter().map(|m| {
                        if m.from_user {
                            div()
                                .p(px(12.))
                                .bg(t.raised)
                                .border_1()
                                .border_color(t.line)
                                .text_color(t.fg)
                                .child(label("You", t.fg).mb(px(6.)))
                                .child(m.text.clone())
                        } else {
                            div()
                                .text_color(t.muted)
                                .child(label(provider.clone(), t.accent).mb(px(6.)))
                                .child(m.text.clone())
                        }
                    })),
            )
            .child(
                div()
                    .flex_none()
                    .border_t_1()
                    .border_color(if composer_focused { t.accent } else { t.line })
                    .bg(t.surface)
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .px(px(12.))
                            .py(px(10.))
                            .font_family(FONT_SANS)
                            .text_size(px(ui.font_size))
                            .line_height(px(ui.font_size + 7.))
                            .text_color(t.fg)
                            .child(self.composer.clone()),
                    )
                    .child(
                        div()
                            .h(px(26.))
                            .flex()
                            .items_center()
                            .border_t_1()
                            .border_color(t.line)
                            .child(label(provider, t.muted).px(px(12.)))
                            .child(div().flex_1())
                            .child(
                                div()
                                    .h_full()
                                    .px(px(12.))
                                    .flex()
                                    .items_center()
                                    .bg(t.accent)
                                    .child(label("Send", t.accent_ink)),
                            ),
                    ),
            )
    }

    fn right_pane(&self, t: &Theme) -> impl IntoElement {
        div()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .child(panel_header(t, "06", &self.right_title, None::<gpui::Div>))
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .children(self.right.clone())
                    .when(self.right.is_none(), |d| {
                        d.p(px(22.))
                            .font_family(FONT_MONO)
                            .text_size(px(12.))
                            .text_color(t.faint)
                            .child("Nothing open. Run `sai-rs open <file>` to view a file.")
                    }),
            )
    }

    fn status_bar(&self, t: &Theme, cx: &App) -> impl IntoElement {
        let seg = |s: SharedString| {
            div()
                .h_full()
                .px(px(10.))
                .flex()
                .items_center()
                .border_r_1()
                .border_color(t.line)
                .child(s)
        };
        let problem = AppSettings::problem(cx);
        div()
            .flex_none()
            .h(px(22.))
            .flex()
            .items_center()
            .bg(t.surface)
            .border_t_1()
            .border_color(t.line)
            .font_family(FONT_MONO)
            .text_size(px(10.5))
            .text_color(t.muted)
            .child(
                div()
                    .h_full()
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .bg(t.accent)
                    .child(label("Normal", t.accent_ink).font_weight(FontWeight::BOLD)),
            )
            .children(problem.map(|p| {
                div()
                    .id("settings-problem")
                    .h_full()
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .text_color(t.red)
                    .cursor_pointer()
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenSettings), cx))
                    .child(p)
            }))
            .child(div().flex_1())
            .child(seg(self.backend.clone()))
            .child(seg(SharedString::from(env!("CARGO_PKG_VERSION"))))
    }
}

/// `CommandPalette` is both an action and a view type; alias the action.
use crate::actions::CommandPalette as CommandPalette_;

impl Focusable for Shell {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        let sidebar_x = RAIL_W + self.sidebar_width;
        div()
            .id("workspace")
            .key_context("Workspace")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::command_palette))
            .on_action(cx.listener(Self::toggle_sidebar))
            .on_action(cx.listener(|this, _: &ShowChats, _, cx| this.show(SidebarView::Chats, cx)))
            .on_action(cx.listener(|this, _: &ShowFiles, _, cx| this.show(SidebarView::Files, cx)))
            .on_action(cx.listener(|this, _: &ShowGit, _, cx| this.show(SidebarView::Git, cx)))
            .on_action(cx.listener(|this, _: &ShowSearch, _, cx| this.show(SidebarView::Search, cx)))
            .on_action(
                cx.listener(|this, _: &ShowTerminal, _, cx| this.show(SidebarView::Terminal, cx)),
            )
            .on_action(cx.listener(Self::focus_chat))
            .on_action(cx.listener(Self::open_settings))
            .on_action(cx.listener(Self::reload_settings))
            .on_action(cx.listener(Self::reveal_config))
            .on_action(cx.listener(Self::open_web_demo))
            .on_mouse_move(cx.listener(Self::on_drag_move))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.drag = None))
            .when(self.drag.is_some(), |d| d.cursor_col_resize())
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .text_color(t.fg)
            .child(self.title_bar(&t, window, cx))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .overflow_hidden()
                    .child(self.rail(&t, cx))
                    .when(self.sidebar_visible, |d| {
                        d.child(self.sidebar(&t, window, cx)).child(self.handle(&t, Drag::Sidebar, cx))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .h_full()
                            .flex()
                            .child(self.chat(&t, window, cx))
                            .child(self.handle(&t, Drag::Split, cx))
                            .child(self.right_pane(&t)),
                    ),
            )
            .child(self.status_bar(&t, cx))
            // Grid crosshairs where the title bar meets the vertical hairlines.
            .child(crosshair(&t).left(titlebar::leading_inset() + px(RAIL_W - 4.5)).top(px(32. - 4.5)))
            .when(self.sidebar_visible, |d| {
                d.child(crosshair(&t).left(px(sidebar_x + HANDLE_W / 2. - 4.5)).top(px(32. - 4.5)))
            })
            .children(titlebar::resize_edges(window))
            .children(self.palette.as_ref().map(|(p, _)| {
                div()
                    .id("palette-scrim")
                    .absolute()
                    .inset_0()
                    .flex()
                    .justify_center()
                    .pt(px(72.))
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| this.close_palette(window, cx)),
                    )
                    .child(
                        div()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(p.clone()),
                    )
            }))
    }
}
