//! Read-only editor pane for the rope spike: virtualised lines with a gutter.
//!
//! `Bench` mode scrolls the whole file one viewport per frame and reports
//! frame-time percentiles, then quits.

use std::time::{Duration, Instant};

use gpui::{
    Context, IntoElement, ParentElement, Render, ScrollStrategy, SharedString, Styled,
    UniformListScrollHandle, Window, div, px, uniform_list,
};
use sai_buffer::Buffer;
use sai_theme::{FONT_MONO, Theme};

pub struct Bench {
    started: Instant,
    last: Instant,
    frames: Vec<Duration>,
    line: usize,
    step: usize,
    max_frames: usize,
}

pub struct EditorView {
    buffer: Buffer,
    scroll: UniformListScrollHandle,
    gutter_chars: usize,
    bench: Option<Bench>,
}

impl EditorView {
    pub fn new(buffer: Buffer, bench: bool) -> Self {
        let gutter_chars = buffer.line_count().to_string().len().max(3);
        let bench = bench.then(|| Bench {
            started: Instant::now(),
            last: Instant::now(),
            frames: Vec::new(),
            line: 0,
            step: 37, // ~one viewport per frame
            max_frames: 1200,
        });
        Self { buffer, scroll: UniformListScrollHandle::new(), gutter_chars, bench }
    }

    fn bench_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let line_count = self.buffer.line_count();
        let Some(b) = self.bench.as_mut() else { return };
        let now = Instant::now();
        b.frames.push(now - b.last);
        b.last = now;
        b.line = (b.line + b.step) % line_count.max(1);
        self.scroll.scroll_to_item(b.line, ScrollStrategy::Top);

        if b.frames.len() >= b.max_frames {
            let mut f: Vec<f64> = b.frames.iter().skip(10).map(|d| d.as_secs_f64() * 1e3).collect();
            f.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let pct = |p: f64| f[((f.len() as f64 - 1.) * p) as usize];
            println!(
                "bench: {} frames in {:.2}s, frame ms p50 {:.2} p95 {:.2} p99 {:.2} max {:.2}",
                f.len(),
                b.started.elapsed().as_secs_f64(),
                pct(0.5),
                pct(0.95),
                pct(0.99),
                f[f.len() - 1]
            );
            cx.quit();
            return;
        }
        window.request_animation_frame();
    }
}

impl Render for EditorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.bench.is_some() {
            self.bench_tick(window, cx);
        }
        let t = *cx.global::<Theme>();
        let ed = &crate::app_settings::AppSettings::get(cx).editor;
        let (font_size, row_h) = (ed.font_size, ed.line_height);
        let gutter_w = px(self.gutter_chars as f32 * font_size * 0.61 + 20.);
        let count = self.buffer.line_count();
        div()
            .size_full()
            .flex()
            .flex_col()
            .font_family(FONT_MONO)
            .text_size(px(font_size))
            .line_height(px(row_h))
            .child(
                uniform_list(
                    "editor-lines",
                    count,
                    cx.processor(move |this, range: std::ops::Range<usize>, _, _| {
                        range
                            .map(|ix| {
                                let text: SharedString =
                                    this.buffer.display_line(ix).into_owned().into();
                                div()
                                    .h(px(row_h))
                                    .flex()
                                    .whitespace_nowrap()
                                    .child(
                                        div()
                                            .flex_none()
                                            .w(gutter_w)
                                            .pr(px(10.))
                                            .flex()
                                            .justify_end()
                                            .text_color(t.faint)
                                            .border_r_1()
                                            .border_color(t.line)
                                            .child(SharedString::from((ix + 1).to_string())),
                                    )
                                    .child(div().pl(px(14.)).text_color(t.fg).child(text))
                            })
                            .collect()
                    }),
                )
                .track_scroll(&self.scroll)
                .flex_1(),
            )
    }
}
