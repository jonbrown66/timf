use super::overlay::OverlayView;
use super::session::Record;
use crate::app::{LIVE_CONTROL_HEIGHT, LIVE_CONTROL_WIDTH, LIVE_CONTROLS_INSET};
use crate::config::{SubtitleConfig, SubtitleMode};
use gpui::{prelude::*, *};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LiveCaptureState {
    Stopped,
    Running,
    Paused,
    Busy,
}

/// How many recent lines the Live snapshot carries; the window height decides
/// how many of them are actually visible.
pub(super) const LIVE_HISTORY_LIMIT: usize = 12;
const LIVE_CONTROL_GAP: i32 = 4;
/// Two control rows plus the border insets; the left drag strip needs no
/// extra height, so the subtitle window can stay compact.
pub(super) const LIVE_MIN_HEIGHT: f32 =
    (2 * LIVE_CONTROLS_INSET + 2 * LIVE_CONTROL_HEIGHT + LIVE_CONTROL_GAP) as f32;

#[derive(Clone, PartialEq)]
pub(super) struct LiveSnapshot {
    pub config: SubtitleConfig,
    pub translation_enabled: bool,
    /// Recent records in chronological order, newest last.
    pub history: Vec<Record>,
    pub preview: String,
    pub preview_translation: String,
    pub locked: bool,
    pub exclude_from_capture: bool,
    pub capture: LiveCaptureState,
}

pub(super) struct LiveView {
    snapshot: LiveSnapshot,
    observed_revision: u64,
    applied_locked: Option<bool>,
    applied_exclude_from_capture: Option<bool>,
    overlay: Entity<OverlayView>,
    _observation: Subscription,
}

impl LiveView {
    pub(super) fn new(
        overlay: Entity<OverlayView>,
        snapshot: LiveSnapshot,
        observed_revision: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let observation = cx.observe(&overlay, |view, overlay, cx| {
            let rev = overlay.read(cx).live_revision();
            if rev == view.observed_revision {
                return;
            }
            view.observed_revision = rev;
            let next = overlay.read(cx).live_snapshot();
            if view.snapshot != next {
                view.snapshot = next;
                cx.notify();
            }
        });
        let state = overlay.clone();
        cx.observe_window_bounds(window, move |_, window, cx| {
            let bounds = window.bounds();
            let state = state.clone();
            cx.defer(move |cx| state.update(cx, |view, _| view.live_bounds(bounds)));
        })
        .detach();
        let state = overlay.clone();
        window.on_window_should_close(cx, move |window, cx| {
            crate::app::set_visible(window, false);
            state.update(cx, |view, cx| view.live_closed(cx));
            false
        });
        Self {
            snapshot,
            observed_revision,
            applied_locked: None,
            applied_exclude_from_capture: None,
            overlay,
            _observation: observation,
        }
    }
}

impl Render for LiveView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = &self.snapshot;
        if self.applied_locked != Some(state.locked) {
            crate::app::set_live_style(window, state.locked);
            self.applied_locked = Some(state.locked);
        }
        if self.applied_exclude_from_capture != Some(state.exclude_from_capture) {
            crate::app::set_live_display_affinity(window, state.exclude_from_capture);
            self.applied_exclude_from_capture = Some(state.exclude_from_capture);
        }
        let mut captions = div()
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .items_center()
            .text_center()
            .gap_1();
        // Completed lines stack above the live one in one muted tone.
        let show_translation =
            state.translation_enabled && state.config.mode != SubtitleMode::OriginalOnly;
        let has_preview = !state.preview.is_empty()
            || (show_translation && !state.preview_translation.is_empty());
        let (older, record): (&[Record], Option<&Record>) = if !has_preview {
            match state.history.split_last() {
                Some((last, rest)) => (rest, Some(last)),
                None => (&[], None),
            }
        } else {
            (&state.history, None)
        };
        // A forced cut leaves the last line unfinished; the next line is
        // its continuation, so showing both reads as a duplicate.
        let older = match older.last() {
            Some(last) if last.truncated => &older[..older.len() - 1],
            _ => older,
        };
        let keep_older = state.config.max_lines.saturating_sub(1);
        let older = if older.len() > keep_older {
            &older[older.len() - keep_older..]
        } else {
            older
        };
        let older_len = older.len();
        for (index, line) in older.iter().enumerate() {
            let text = if show_translation {
                line.live_translation().unwrap_or(&line.original)
            } else {
                &line.original
            };
            captions = captions.child(
                div()
                    .w_full()
                    .when(index + 1 == older_len, |d| d.mb_1())
                    .opacity(0.42)
                    .text_size(px(state.config.font_size_px * 0.82))
                    .line_height(relative(1.35))
                    .font_family(super::overlay::font_for(text))
                    .child(text.to_owned()),
            );
        }
        let original = if has_preview {
            state.preview.as_str()
        } else {
            record.map(|r| r.original.as_str()).unwrap_or_default()
        };
        let translation = if !show_translation {
            ""
        } else if has_preview {
            state.preview_translation.as_str()
        } else {
            record
                .and_then(Record::live_translation)
                .unwrap_or_default()
        };
        let unlocked = !state.locked;
        let left_pad = if unlocked {
            (LIVE_CONTROLS_INSET + LIVE_CONTROL_WIDTH + 6) as f32
        } else {
            12.
        };
        // The horizontal controls always stay accessible at the top right; keep
        // captions clear of them so locked mode stays pinned and clickable.
        let right_count = 4;
        let right_pad = (LIVE_CONTROLS_INSET
            + right_count * LIVE_CONTROL_WIDTH
            + (right_count - 1) * LIVE_CONTROL_GAP
            + 6) as f32;
        let available = f32::from(window.bounds().size.width) - left_pad - right_pad;
        // Keep the original at one size in bilingual mode so the row does not
        // jump when its translation arrives.
        let original_size = if state.config.mode == SubtitleMode::Bilingual {
            state.config.original_font_size_px
        } else {
            state.config.font_size_px
        };
        // Short lines stay on one row; only text that cannot fit wraps.
        let one_line = |text: &str, size: f32| fits_one_line(text, size, available);
        if !original.is_empty()
            && (translation.is_empty() || state.config.mode != SubtitleMode::ChineseOnly)
        {
            let secondary = !translation.is_empty() && state.config.mode == SubtitleMode::Bilingual;
            captions = captions.child(
                div()
                    .w_full()
                    .font_family(super::overlay::font_for(original))
                    .text_size(px(original_size))
                    .line_height(relative(1.35))
                    .when(secondary, |line| line.opacity(0.7))
                    .when(one_line(original, original_size), |line| {
                        line.whitespace_nowrap()
                    })
                    .child(original.to_owned()),
            );
        }
        if !translation.is_empty() {
            captions = captions.child(
                div()
                    .w_full()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(state.config.font_size_px))
                    .line_height(relative(1.35))
                    .when(one_line(translation, state.config.font_size_px), |line| {
                        line.whitespace_nowrap()
                    })
                    .child(translation.to_owned()),
            );
        }
        div()
            .id("timf-live")
            .size_full()
            .flex()
            .flex_col()
            .justify_center()
            .overflow_hidden()
            .font_family("Microsoft YaHei UI")
            .text_color(rgb(state.config.text_color))
            .text_center()
            .child(
                div()
                    .relative()
                    .size_full()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .items_center()
                    .pl(px(left_pad))
                    .pr(px(right_pad))
                    .py_2()
                    .rounded(px(8.))
                    .bg(rgba(
                        (0x1E1E1F << 8)
                            | (state.config.background_alpha.clamp(0., 1.0) * 255.).round() as u32,
                    ))
                    .when(unlocked, |card| card.child(live_move_handle()))
                    .child({
                        let busy = state.capture == LiveCaptureState::Busy;
                        let (toggle_icon, toggle_tooltip) = match state.capture {
                            LiveCaptureState::Running => ("icons/pause.svg", "暂停"),
                            LiveCaptureState::Paused => ("icons/play.svg", "继续"),
                            LiveCaptureState::Stopped => ("icons/play.svg", "开始"),
                            LiveCaptureState::Busy => ("icons/pause.svg", "处理中"),
                        };
                        let (mode_short, mode_tooltip) = match state.config.mode {
                            SubtitleMode::ChineseOnly => {
                                ("中", "当前：纯中文（实时切换双语/原文）")
                            }
                            SubtitleMode::Bilingual => ("双", "当前：双语（实时切换原文/纯中文）"),
                            SubtitleMode::OriginalOnly => {
                                ("原", "当前：纯原文（实时切换纯中文/双语）")
                            }
                        };
                        let locked = state.locked;
                        let lock_tooltip = if locked {
                            "已固定置顶（点击解锁拖动/缩放）"
                        } else {
                            "固定位置并保持置顶（防误拖）"
                        };
                        div()
                            .absolute()
                            .top(px(LIVE_CONTROLS_INSET as f32))
                            .right(px(LIVE_CONTROLS_INSET as f32))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(LIVE_CONTROL_GAP as f32))
                            .child(
                                div()
                                    .id("live-mode")
                                    .w(px(LIVE_CONTROL_WIDTH as f32))
                                    .h(px(LIVE_CONTROL_HEIGHT as f32))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(4.))
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xD0D0D4))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(rgba(0xFFFFFF18)))
                                    .tooltip(move |window, cx| {
                                        gpui_component::tooltip::Tooltip::new(mode_tooltip)
                                            .build(window, cx)
                                    })
                                    .child(mode_short)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        let overlay = view.overlay.clone();
                                        App::defer(cx, move |cx| {
                                            overlay
                                                .update(cx, |view, cx| view.cycle_subtitle_mode(cx))
                                        });
                                    })),
                            )
                            .child(
                                div()
                                    .id("live-lock")
                                    .w(px(LIVE_CONTROL_WIDTH as f32))
                                    .h(px(LIVE_CONTROL_HEIGHT as f32))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(4.))
                                    .bg(if locked {
                                        rgba(0x1D4ED8CC)
                                    } else {
                                        rgba(0x00000000)
                                    })
                                    .text_color(rgb(if locked { 0xFFFFFF } else { 0xD0D0D4 }))
                                    .cursor_pointer()
                                    .hover(|s| {
                                        s.bg(if locked {
                                            rgba(0x1E40AFEE)
                                        } else {
                                            rgba(0xFFFFFF18)
                                        })
                                    })
                                    .tooltip(move |window, cx| {
                                        gpui_component::tooltip::Tooltip::new(lock_tooltip)
                                            .build(window, cx)
                                    })
                                    .child(
                                        svg().path("icons/pin.svg").size(px(14.)).text_color(rgb(
                                            if locked { 0xFFFFFF } else { 0xD0D0D4 },
                                        )),
                                    )
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        let overlay = view.overlay.clone();
                                        App::defer(cx, move |cx| {
                                            overlay.update(cx, |view, cx| view.toggle_live_lock(cx))
                                        });
                                    })),
                            )
                            .child(
                                div()
                                    .id("live-toggle")
                                    .w(px(LIVE_CONTROL_WIDTH as f32))
                                    .h(px(LIVE_CONTROL_HEIGHT as f32))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(4.))
                                    .text_color(rgb(0xD0D0D4))
                                    .when(!busy, |btn| {
                                        btn.cursor_pointer()
                                            .hover(|s| s.bg(rgba(0xFFFFFF18)))
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                let overlay = view.overlay.clone();
                                                App::defer(cx, move |cx| {
                                                    overlay.update(cx, |view, cx| {
                                                        view.live_toggle_capture(cx)
                                                    })
                                                });
                                            }))
                                    })
                                    .when(busy, |btn| btn.opacity(0.45))
                                    .tooltip(move |window, cx| {
                                        gpui_component::tooltip::Tooltip::new(toggle_tooltip)
                                            .build(window, cx)
                                    })
                                    .child(
                                        svg()
                                            .path(toggle_icon)
                                            .size(px(16.))
                                            .text_color(rgb(0xD0D0D4)),
                                    ),
                            )
                            .child(
                                div()
                                    .id("live-return")
                                    .w(px(LIVE_CONTROL_WIDTH as f32))
                                    .h(px(LIVE_CONTROL_HEIGHT as f32))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(4.))
                                    .text_color(rgb(0xD0D0D4))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(rgba(0xFFFFFF18)))
                                    .tooltip(|window, cx| {
                                        gpui_component::tooltip::Tooltip::new("关闭并返回主页面")
                                            .build(window, cx)
                                    })
                                    .child(
                                        svg()
                                            .path("icons/close.svg")
                                            .size(px(16.))
                                            .text_color(rgb(0xD0D0D4)),
                                    )
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        let overlay = view.overlay.clone();
                                        App::defer(cx, move |cx| {
                                            overlay.update(cx, |view, cx| view.return_from_live(cx))
                                        });
                                    })),
                            )
                    })
                    .child(
                        // Center short content; once the lines exceed the
                        // height, keep the newest at the bottom and clip
                        // the oldest above.
                        div()
                            .w_full()
                            .max_h(relative(1.))
                            .flex()
                            .flex_col()
                            .justify_end()
                            .overflow_hidden()
                            .child(captions),
                    ),
            )
    }
}

fn live_move_handle() -> impl IntoElement {
    div()
        .id("live-move")
        .absolute()
        .left(px(LIVE_CONTROLS_INSET as f32))
        .top(px(LIVE_CONTROLS_INSET as f32))
        .bottom(px(LIVE_CONTROLS_INSET as f32))
        .w(px(LIVE_CONTROL_WIDTH as f32))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .hover(|s| s.bg(rgba(0xFFFFFF12)))
        .tooltip(|window, cx| {
            gpui_component::tooltip::Tooltip::new("拖动移动窗口").build(window, cx)
        })
        .children((0..3).map(|_| {
            div()
                .flex()
                .gap(px(3.))
                .mb(px(2.))
                .children((0..2).map(|_| div().size(px(3.)).rounded_full().bg(rgb(0xD0D0D4))))
        }))
}

/// Rough width check; proportional Latin glyphs average narrower than CJK ones.
fn fits_one_line(text: &str, font_size: f32, available: f32) -> bool {
    let width: f32 = text
        .chars()
        .map(|ch| if ch.is_ascii() { 0.55 } else { 1.0 })
        .sum::<f32>()
        * font_size;
    width <= available
}
