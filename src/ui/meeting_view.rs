// Included by overlay.rs so the meeting workspace shares the existing Live controller.
use gpui_component::Disableable;
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Input, InputState};
use gpui_component::menu::{DropdownMenu, PopupMenuItem};
use std::collections::{BTreeMap, HashMap};
use std::time::Instant;


#[derive(Clone, Copy, PartialEq, Eq)]
enum HistoryOperation {
    Listing,
    Opening,
    Deleting,
}

struct MeetingUi {
    document: crate::meeting::MeetingDocument,
    order: Vec<usize>,
    raw_to_display: Vec<usize>,
    filtered_order: Option<Vec<usize>>,
    search_input: Option<Entity<InputState>>,
    search_query: String,
    source_filter: Option<crate::audio::AudioSource>,
    editing_record: Option<u64>,
    edit_original: Option<Entity<InputState>>,
    edit_translation: Option<Entity<InputState>>,
    retry_cancels: HashMap<u64, Arc<AtomicBool>>,
    pending: HashMap<u64, (crate::audio::AudioSource, Option<u32>)>,
    devices: [Vec<(String, String)>; 2],
    devices_busy: bool,
    source_status: BTreeMap<String, String>,
    history: Vec<crate::meeting::MeetingInfo>,
    history_error: Option<String>,
    history_open: bool,
    history_operation: Option<HistoryOperation>,
    confirm_delete_id: Option<String>,
    confirm_delete_all: bool,
    speakers_open: bool,
    selected_record: Option<u64>,
    selected_speaker: Option<u32>,
    speaker_name: Option<Entity<InputState>>,
    speaker_downloading: bool,
    speaker_error: String,
    draft_notes: String,
    notes_status: String,
    save_timer: Option<Task<()>>,
    accumulated: Duration,
    running_since: Option<Instant>,
    save_latest: Arc<std::sync::Mutex<Option<(u64, crate::meeting::MeetingDocument)>>>,
    save_notify_tx: async_channel::Sender<()>,
    save_notify_rx: Option<async_channel::Receiver<()>>,
}

impl MeetingUi {
    fn switching_history(&self) -> bool {
        matches!(
            self.history_operation,
            Some(HistoryOperation::Opening | HistoryOperation::Deleting)
        )
    }

    fn elapsed(&self) -> Option<Duration> {
        if self.running_since.is_none() && self.accumulated.is_zero() {
            None
        } else {
            Some(
                self.accumulated
                    + self
                        .running_since
                        .map_or(Duration::ZERO, |since| since.elapsed()),
            )
        }
    }

    fn new() -> Self {
        let (save_notify_tx, save_notify_rx) = async_channel::bounded(1);
        Self {
            document: crate::meeting::MeetingDocument::new(),
            order: Vec::new(),
            raw_to_display: Vec::new(),
            filtered_order: None,
            search_input: None,
            search_query: String::new(),
            source_filter: None,
            editing_record: None,
            edit_original: None,
            edit_translation: None,
            retry_cancels: HashMap::new(),
            pending: HashMap::new(),
            devices: [Vec::new(), Vec::new()],
            devices_busy: false,
            source_status: BTreeMap::new(),
            history: Vec::new(),
            history_error: None,
            history_open: false,
            history_operation: None,
            confirm_delete_id: None,
            confirm_delete_all: false,
            speakers_open: false,
            selected_record: None,
            selected_speaker: None,
            speaker_name: None,
            speaker_downloading: false,
            speaker_error: String::new(),
            draft_notes: String::new(),
            notes_status: String::new(),
            save_timer: None,
            accumulated: Duration::ZERO,
            running_since: None,
            save_latest: Arc::new(std::sync::Mutex::new(None)),
            save_notify_tx,
            save_notify_rx: Some(save_notify_rx),
        }
    }
}

impl Render for OverlayView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_meeting(window, cx)
    }
}

impl OverlayView {
    fn render_meeting(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let width = f32::from(window.viewport_size().width);
        let wide = width >= 960.;
        // Below this width the chrome keeps only icons so the panel stays usable.
        let dense = width < 520.;
        let panel_width = px((width - 24.).clamp(0., 460.));
        let settings_width = px((width - 24.).clamp(0., 560.));
        let panel_height = (f32::from(window.viewport_size().height) - 68.).max(0.);
        let show_notes = !self.summary.is_empty()
            || !self.meeting.draft_notes.is_empty()
            || self.summary_cancel.is_some()
            || !self.meeting.notes_status.is_empty();
        let body = if !show_notes {
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .child(self.records_pane(false, false, cx))
                .into_any_element()
        } else if wide {
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .child(self.records_pane(true, false, cx))
                .child(self.notes_pane(false, window, cx))
                .into_any_element()
        } else {
            let mut body = div().flex_1().min_h_0().flex().flex_col();
            if self.tab == Tab::Records {
                body = body.child(self.records_pane(false, true, cx));
            } else {
                body = body.child(self.notes_pane(true, window, cx));
            }
            body.into_any_element()
        };

        let mut root = div()
            .id("timf-panel")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(crate::ui::theme::palette().bg))
            .text_color(rgb(crate::ui::theme::palette().text))
            .font_family("Microsoft YaHei UI")
            .text_size(px(13.))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape"
                    && !event.keystroke.is_ime_in_progress()
                    && view.settings.is_none()
                {
                    if view.meeting.editing_record.is_some() {
                        view.cancel_edit_record(cx);
                    } else if view.meeting.history_open || view.meeting.speakers_open {
                        view.meeting.history_open = false;
                        view.meeting.speakers_open = false;
                        view.meeting.confirm_delete_id = None;
                        view.meeting.confirm_delete_all = false;
                        cx.notify();
                    } else if view.is_filtered() {
                        view.clear_filter(window, cx);
                    }
                }
            }))
            .child(self.title_bar(window, dense, cx))
            .child(self.session_bar(!wide, dense, cx))
            .when(!wide && show_notes, |d| d.child(self.view_switch(cx)))
            .child(body)
            .when(self.has_footer(), |d| d.child(self.footer(cx)));

        if self.meeting.history_open {
            root = root.child(self.history_panel(panel_width, px(panel_height.min(380.)), cx));
        }
        if self.meeting.speakers_open {
            root = root.child(self.speakers_panel(panel_width, px(panel_height.min(400.)), cx));
        }
        if let Some(settings) = self.settings.clone() {
            root = root.child(
                div()
                    .absolute()
                    .top(px(56.))
                    .right(px(12.))
                    .w(settings_width)
                    .child(settings),
            );
        }
        root.into_any_element()
    }

    fn title_bar(&self, _window: &mut Window, dense: bool, cx: &mut Context<Self>) -> AnyElement {
        let mode = |id: &'static str, icon: &'static str, label: &'static str, active: bool| {
            let chip = div()
                .id(id)
                .tab_stop(true)
                .focusable()
                .focus(focus_ring)
                .h(px(30.))
                .px(px(if dense { 7. } else { 10. }))
                .rounded(px(6.))
                .flex()
                .items_center()
                .gap_1p5()
                .cursor_pointer()
                .text_size(px(12.))
                .font_weight(if active {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(rgb(if active { crate::ui::theme::palette().text } else { crate::ui::theme::palette().muted }))
                .bg(if active {
                    rgba(crate::ui::theme::palette().chip_active)
                } else {
                    rgba(0x00000000)
                })
                .hover(|s| s.text_color(rgb(crate::ui::theme::palette().text)))
                .child(svg().path(icon).size(px(15.)).text_color(rgb(if active {
                    crate::ui::theme::palette().text
                } else {
                    crate::ui::theme::palette().muted
                })));
            if dense {
                chip.tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(label).build(window, cx)
                })
            } else {
                chip.child(label)
            }
        };
        div()
            .h(px(52.))
            .flex_shrink_0()
            .px(px(if dense { 8. } else { 10. }))
            .bg(rgb(crate::ui::theme::palette().chrome))
            .border_b_1()
            .border_color(rgb(crate::ui::theme::palette().line))
            .flex()
            .items_center()
            .gap(px(if dense { 2. } else { 4. }))
            .child(
                mode(
                    "meeting-home",
                    "icons/document.svg",
                    "会议",
                    !self.live_visible,
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    if view.live_visible {
                        view.return_from_live(cx);
                    }
                })),
            )
            .child(
                mode("meeting-live", "icons/wave.svg", "Live", self.live_visible)
                    .on_click(cx.listener(|view, _, window, cx| view.toggle_live(window, cx))),
            )
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .window_control_area(WindowControlArea::Drag),
            )
            .child(
                icon_toggle(
                    "meeting-history",
                    "icons/history.svg",
                    self.meeting.history_open,
                    "会议历史",
                )
                .on_click(cx.listener(|view, _, _, cx| view.open_history(cx))),
            )
            .child(
                icon_toggle(
                    "meeting-speakers",
                    "icons/users.svg",
                    self.meeting.speakers_open,
                    "说话人",
                )
                .on_click(cx.listener(|view, _, window, cx| {
                    if view.meeting.speakers_open && view.meeting.selected_record.is_none() {
                        view.meeting.speakers_open = false;
                        cx.notify();
                    } else {
                        view.meeting.selected_record = None;
                        view.open_speakers(window, cx);
                    }
                })),
            )
            .child(
                icon_toggle(
                    "settings",
                    "icons/settings.svg",
                    self.settings.is_some(),
                    "设置",
                )
                .on_click(cx.listener(|view, _, window, cx| {
                    if view.settings.is_some() {
                        view.close_settings(cx);
                    } else {
                        view.open_settings("style", window, cx);
                    }
                })),
            )
            .child(div().w(px(1.)).h(px(18.)).mx(px(4.)).bg(rgb(crate::ui::theme::palette().line)))
            .child(
                icon_toggle("pin", "icons/pin.svg", self.pinned, "置顶").on_click(cx.listener(
                    |view, _, window, cx| {
                        let pinned = !view.pinned;
                        if crate::app::set_pinned(window, pinned) {
                            view.pinned = pinned;
                            cx.notify();
                        }
                    },
                )),
            )
            .child(
                icon_action("minimize", "icons/minimize.svg", false, "最小化")
                    .on_click(|_, window, _| window.minimize_window()),
            )
            .child(
                icon_action("close", "icons/close.svg", false, "关闭到托盘")
                    .on_click(cx.listener(|view, _, window, cx| view.close_panel(window, cx))),
            )
            .into_any_element()
    }

    fn session_bar(&mut self, compact: bool, dense: bool, cx: &mut Context<Self>) -> AnyElement {
        let idle = self.phase == Phase::Idle;
        let running = matches!(self.phase, Phase::Preparing | Phase::Running);
        let active = matches!(
            self.phase,
            Phase::Preparing | Phase::Running | Phase::Pausing | Phase::Paused | Phase::Resuming
        );
        let stopped = self.phase == Phase::Stopped;
        let mut bar = div()
            .h(px(48.))
            .flex_shrink_0()
            .px(px(12.))
            .bg(rgb(crate::ui::theme::palette().chrome))
            .border_b_1()
            .border_color(rgb(crate::ui::theme::palette().line))
            .flex()
            .items_center()
            .gap(px(8.));

        if idle {
            bar = bar
                .child(self.source_chip(false, compact, dense, cx))
                .child(self.source_chip(true, compact, dense, cx))
                .child(div().flex_1())
                .when_some(self.visible_status(), |d, (text, error)| {
                    d.child(
                        div()
                            .max_w(px(280.))
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(rgb(if error { crate::ui::theme::palette().error } else { crate::ui::theme::palette().muted }))
                            .child(text),
                    )
                })
                .child(self.primary_action(dense, cx));
        } else {
            let elapsed = self.meeting.elapsed();
            let label = match self.phase {
                Phase::Preparing => "准备中",
                Phase::Running => "记录中",
                Phase::Pausing => "正在暂停",
                Phase::Paused => "已暂停",
                Phase::Resuming => "正在继续",
                Phase::Stopped => "已结束",
                _ => "正在结束",
            };
            bar = bar
                .child({
                    let level = if self.phase == Phase::Running {
                        self.pipeline
                            .as_ref()
                            .map_or(0., PipelineHandle::input_level)
                    } else {
                        0.
                    };
                    div().flex().items_center().gap(px(1.)).h(px(16.)).children(
                        [0.45, 0.8, 1., 0.65, 0.4].map(|scale| {
                            div()
                                .w(px(2.))
                                .h(px(2. + 14. * scale * (level * 4.).min(1.)))
                                .rounded(px(1.))
                                .bg(rgb(if self.phase == Phase::Running {
                                    ACCENT
                                } else {
                                    crate::ui::theme::palette().muted
                                }))
                        }),
                    )
                })
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(label),
                )
                .child(
                    div().text_size(px(12.)).text_color(rgb(crate::ui::theme::palette().muted)).child(
                        elapsed
                            .map(format_elapsed)
                            .unwrap_or_else(|| "--:--".into()),
                    ),
                )
                .child(div().w(px(1.)).h(px(18.)).mx(px(2.)).bg(rgb(crate::ui::theme::palette().line)))
                .when(!dense, |d| d.child(self.live_sources()));
            let banner = self
                .meeting
                .source_status
                .values()
                .find(|text| status_is_error(text))
                .map(|text| (text.clone(), true))
                .or_else(|| self.visible_status())
                .or_else(|| {
                    self.meeting
                        .source_status
                        .values()
                        .find(|_| !compact && running)
                        .map(|text| (text.clone(), false))
                });
            if let Some((text, error)) = banner {
                bar = bar.child(
                    div()
                        .max_w(px(280.))
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.))
                        .text_color(rgb(if error { crate::ui::theme::palette().error } else { crate::ui::theme::palette().muted }))
                        .child(text),
                );
            }
            bar = bar
                .child(div().flex_1())
                .when(active, |d| {
                    let paused = self.phase == Phase::Paused;
                    let can_toggle = matches!(self.phase, Phase::Running | Phase::Paused);
                    d.child(
                        meeting_action_state(
                            "pause-meeting",
                            if paused {
                                "icons/play.svg"
                            } else {
                                "icons/pause.svg"
                            },
                            if paused { "继续" } else { "暂停" },
                            false,
                            dense,
                            !can_toggle,
                        )
                        .when(can_toggle, |btn| {
                            btn.on_click(cx.listener(|view, _, _, cx| view.toggle_pause(cx)))
                        }),
                    )
                })
                .when(active, |d| {
                    d.child(
                        meeting_action("stop-meeting", "icons/stop.svg", "停止", false, dense)
                            .on_click(cx.listener(|view, _, _, cx| view.stop(cx))),
                    )
                })
                .when(self.phase == Phase::Finishing, |d| {
                    d.child(
                        meeting_action(
                            "force-stop-meeting",
                            "icons/close.svg",
                            "强制结束",
                            false,
                            dense,
                        )
                        .on_click(cx.listener(|view, _, _, cx| view.stop(cx))),
                    )
                })
                .when(stopped && !self.session.records.is_empty(), |d| {
                    let generating = self.summary_cancel.is_some();
                    let label = if generating {
                        "取消纪要"
                    } else if self.summary.is_empty() {
                        "生成纪要"
                    } else {
                        "重新生成纪要"
                    };
                    d.child(
                        meeting_action(
                            "generate-notes",
                            if generating {
                                "icons/close.svg"
                            } else {
                                "icons/summary.svg"
                            },
                            label,
                            false,
                            dense,
                        )
                        .on_click(cx.listener(|view, _, window, cx| {
                            if view.summary_cancel.is_some() {
                                view.cancel_summary();
                                view.meeting.notes_status = "已取消纪要生成".into();
                                cx.notify();
                            } else if view.app_config.translate.mode
                                == crate::config::TranslationMode::Local
                                || view.app_config.translate.base_url.trim().is_empty()
                                || view.app_config.translate.model.trim().is_empty()
                            {
                                view.status = "请先配置翻译/纪要 API 服务与模型".into();
                                view.open_settings("translation", window, cx);
                                cx.notify();
                            } else {
                                view.tab = Tab::Summary;
                                view.update_notes(cx);
                            }
                        })),
                    )
                })
                .when(stopped, |d| {
                    d.child(
                        meeting_action_state(
                            "start-next-meeting",
                            "icons/play.svg",
                            "开始新会议",
                            true,
                            dense,
                            self.meeting.switching_history(),
                        )
                        .when(!self.meeting.switching_history(), |btn| {
                            btn.on_click(cx.listener(|view, _, window, cx| {
                                view.start_next_session(Some(window), cx)
                            }))
                        }),
                    )
                    .child(
                        meeting_action_state(
                            "new-meeting",
                            "icons/plus.svg",
                            "空白会议",
                            false,
                            dense,
                            self.meeting.switching_history(),
                        )
                        .when(!self.meeting.switching_history(), |btn| {
                            btn.on_click(cx.listener(|view, _, _, cx| view.new_session(cx)))
                        }),
                    )
                });
        }
        bar.into_any_element()
    }

    fn live_sources(&self) -> AnyElement {
        let mut row = div().flex().items_center().gap(px(10.));
        for (enabled, label) in [
            (self.app_config.meeting.system_enabled, "电脑声音"),
            (self.app_config.meeting.microphone_enabled, "麦克风"),
        ] {
            if enabled {
                row = row.child(div().text_size(px(11.)).text_color(rgb(crate::ui::theme::palette().muted)).child(label));
            }
        }
        row.into_any_element()
    }

    fn view_switch(&self, cx: &mut Context<Self>) -> AnyElement {
        let tab = |id: &'static str, icon: &'static str, label: &'static str, active: bool| {
            div()
                .id(id)
                .tab_stop(true)
                .focusable()
                .focus(focus_ring)
                .h(px(32.))
                .px(px(10.))
                .flex()
                .items_center()
                .gap_1p5()
                .cursor_pointer()
                .text_size(px(12.))
                .text_color(rgb(if active { crate::ui::theme::palette().text } else { crate::ui::theme::palette().muted }))
                .border_b_1()
                .border_color(if active {
                    rgba((ACCENT << 8) | 0xFF)
                } else {
                    rgba(0x00000000)
                })
                .child(svg().path(icon).size(px(14.)))
                .child(label)
        };
        div()
            .h(px(36.))
            .px(px(6.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .bg(rgb(crate::ui::theme::palette().bg))
            .border_b_1()
            .border_color(rgb(crate::ui::theme::palette().line))
            .child(
                tab(
                    "records-tab",
                    "icons/list.svg",
                    "记录",
                    self.tab == Tab::Records,
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    view.tab = Tab::Records;
                    cx.notify();
                })),
            )
            .child(
                tab(
                    "notes-tab",
                    "icons/summary.svg",
                    "纪要",
                    self.tab == Tab::Summary,
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    view.tab = Tab::Summary;
                    cx.notify();
                })),
            )
            .into_any_element()
    }

    fn records_pane(&mut self, divider: bool, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let mut pane = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .when(divider, |d| d.border_r_1().border_color(rgb(crate::ui::theme::palette().line)))
            .when(!compact, |d| d.child(self.pane_header("记录")));
        if !self.session.records.is_empty() {
            pane = pane.child(self.records_filter_bar(cx));
        }
        if self.session.records.is_empty() && self.preview.text.is_empty() {
            pane = pane.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.))
                    .text_color(rgb(crate::ui::theme::palette().muted))
                    .child(if matches!(self.phase, Phase::Preparing | Phase::Running) {
                        "等待语音"
                    } else {
                        "尚无记录"
                    }),
            );
        } else if self.is_filtered() && self.active_order().is_empty() {
            pane = pane.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.))
                    .text_color(rgb(crate::ui::theme::palette().muted))
                    .child("没有匹配的记录"),
            );
        } else {
            pane = pane.child(
                list(
                    self.list.clone(),
                    cx.processor(|view, index, _, cx| view.record_row(index, cx)),
                )
                .w_full()
                .flex_1()
                .min_h_0(),
            );
        }
        pane.into_any_element()
    }

    fn records_filter_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let filter_chip = |id: &'static str,
                           label: &'static str,
                           active: bool,
                           source: Option<crate::audio::AudioSource>| {
            div()
                .id(id)
                .cursor_pointer()
                .px(px(8.))
                .py(px(3.))
                .rounded(px(4.))
                .text_size(px(11.5))
                .text_color(rgb(if active { crate::ui::theme::palette().text } else { crate::ui::theme::palette().muted }))
                .bg(if active {
                    rgba(crate::ui::theme::palette().chip_active)
                } else {
                    rgba(0x00000000)
                })
                .hover(|s| s.text_color(rgb(crate::ui::theme::palette().text)).bg(rgba(crate::ui::theme::palette().hover)))
                .child(label)
                .on_click(cx.listener(move |view, _, _, cx| {
                    if view.meeting.source_filter != source {
                        view.meeting.source_filter = source;
                        view.rebuild_filter();
                        cx.notify();
                    }
                }))
        };
        let mut bar = div()
            .flex_shrink_0()
            .px(px(12.))
            .py(px(6.))
            .bg(rgb(crate::ui::theme::palette().bg))
            .border_b_1()
            .border_color(rgb(crate::ui::theme::palette().line))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.));
        if let Some(input) = &self.meeting.search_input {
            bar = bar.child(
                div()
                    .flex_1()
                    .min_w(px(140.))
                    .child(Input::new(input).bg(rgb(crate::ui::theme::palette().input_bg))),
            );
        }
        bar = bar
            .child(filter_chip(
                "filter-all",
                "全部",
                self.meeting.source_filter.is_none(),
                None,
            ))
            .child(filter_chip(
                "filter-sys",
                "电脑声音",
                self.meeting.source_filter == Some(crate::audio::AudioSource::System),
                Some(crate::audio::AudioSource::System),
            ))
            .child(filter_chip(
                "filter-mic",
                "麦克风",
                self.meeting.source_filter == Some(crate::audio::AudioSource::Microphone),
                Some(crate::audio::AudioSource::Microphone),
            ));
        if self.is_filtered() {
            let matched = self.active_order().len();
            let total = self.session.records.len();
            bar = bar
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(crate::ui::theme::palette().muted))
                        .child(format!("{matched}/{total}")),
                )
                .child(
                    div()
                        .id("filter-clear")
                        .cursor_pointer()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(px(4.))
                        .text_size(px(11.))
                        .text_color(rgb(crate::ui::theme::palette().muted))
                        .hover(|s| s.text_color(rgb(crate::ui::theme::palette().text)).bg(rgba(crate::ui::theme::palette().hover)))
                        .child("清空")
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.clear_filter(window, cx);
                        })),
                );
        }
        bar.into_any_element()
    }

    fn notes_pane(
        &mut self,
        compact: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut pane = div().min_h_0().flex().flex_col();
        pane = if compact {
            pane.w_full().flex_1()
        } else {
            pane.w(px(340.)).flex_shrink_0()
        };
        pane.when(!compact, |d| d.child(self.pane_header("纪要")))
            .child(
                div()
                    .id("meeting-notes-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(20.))
                    .py(px(16.))
                    .text_size(px(13.5))
                    .line_height(px(22.))
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .when(!self.meeting.notes_status.is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(if status_is_error(&self.meeting.notes_status) {
                                    crate::ui::theme::palette().error
                                } else {
                                    crate::ui::theme::palette().muted
                                }))
                                .child(self.meeting.notes_status.clone()),
                        )
                    })
                    .when(
                        self.summary.is_empty()
                            && self.meeting.draft_notes.is_empty()
                            && self.meeting.notes_status.is_empty(),
                        |d| {
                            d.child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(12.))
                                    .text_color(rgb(crate::ui::theme::palette().muted))
                                    .child("尚无纪要"),
                            )
                        },
                    )
                    .when(
                        !self.summary.is_empty() || !self.meeting.draft_notes.is_empty(),
                        |d| {
                            let notes = if self.meeting.draft_notes.is_empty() {
                                &self.summary
                            } else {
                                &self.meeting.draft_notes
                            };
                            d.child(gpui_component::text::TextView::markdown(
                                "meeting-notes-body",
                                notes.clone(),
                                window,
                                cx,
                            ))
                        },
                    ),
            )
            .into_any_element()
    }

    fn pane_header(&self, label: &'static str) -> AnyElement {
        div()
            .h(px(40.))
            .flex_shrink_0()
            .px(px(20.))
            .border_b_1()
            .border_color(rgb(crate::ui::theme::palette().line))
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(crate::ui::theme::palette().muted))
                    .child(label),
            )
            .when(label == "记录" && !self.session.records.is_empty(), |d| {
                d.child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(crate::ui::theme::palette().muted))
                        .child(self.session.records.len().to_string()),
                )
            })
            .into_any_element()
    }

    fn has_footer(&self) -> bool {
        !self.session.records.is_empty()
    }

    fn footer(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let copy_notes = self.tab == Tab::Summary
            && (!self.meeting.draft_notes.is_empty() || !self.summary.is_empty());
        div()
            .px(px(16.))
            .py(px(8.))
            .flex_shrink_0()
            .border_t_1()
            .border_color(rgb(crate::ui::theme::palette().line))
            .bg(rgb(crate::ui::theme::palette().chrome))
            .flex()
            .items_center()
            .gap_3()
            .child(div().flex_1())
            .when(!self.session.records.is_empty(), |d| {
                d.child(
                    icon_action("export", "icons/download.svg", false, "导出 Markdown / SRT / VTT")
                        .on_click(cx.listener(|view, _, _, cx| view.export(cx))),
                )
                .child(
                    icon_action(
                        "copy",
                        "icons/copy.svg",
                        false,
                        if copy_notes {
                            "复制纪要"
                        } else {
                            "复制记录"
                        },
                    )
                    .on_click(cx.listener(move |view, _, _, cx| {
                        let text = if copy_notes && !view.meeting.draft_notes.is_empty() {
                            view.meeting.draft_notes.clone()
                        } else if copy_notes {
                            view.summary.clone()
                        } else {
                            view.ordered_text()
                        };
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                        view.set_transient_status("已复制", cx);
                        cx.notify();
                    })),
                )
            })
            .into_any_element()
    }

    fn primary_action(&self, dense: bool, cx: &mut Context<Self>) -> AnyElement {
        match self.phase {
            Phase::Idle => meeting_action_state(
                "start-meeting",
                "icons/play.svg",
                "开始记录",
                true,
                dense,
                self.meeting.switching_history(),
            )
            .when(!self.meeting.switching_history(), |btn| {
                btn.on_click(cx.listener(|view, _, window, cx| view.start(window, cx)))
            })
            .into_any_element(),
            Phase::Preparing
            | Phase::Running
            | Phase::Pausing
            | Phase::Paused
            | Phase::Resuming => {
                meeting_action("stop-meeting", "icons/stop.svg", "停止", false, false)
                    .on_click(cx.listener(|view, _, _, cx| view.stop(cx)))
                    .into_any_element()
            }
            Phase::Finishing => div()
                .text_size(px(12.))
                .text_color(rgb(crate::ui::theme::palette().muted))
                .child("正在结束…")
                .into_any_element(),
            Phase::Stopped => {
                meeting_action("new-meeting", "icons/plus.svg", "新建会议", false, false)
                    .on_click(cx.listener(|view, _, _, cx| view.new_session(cx)))
                    .into_any_element()
            }
        }
    }

    fn source_chip(
        &self,
        microphone: bool,
        compact: bool,
        dense: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let idle = self.phase == Phase::Idle;
        let enabled = if microphone {
            self.app_config.meeting.microphone_enabled
        } else {
            self.app_config.meeting.system_enabled
        };
        let devices = self.meeting.devices[usize::from(microphone)].clone();
        let selected = if microphone {
            self.app_config.meeting.microphone_device.clone()
        } else {
            self.app_config.meeting.system_device.clone()
        };
        let disabled = !idle || self.meeting.devices_busy || devices.is_empty();
        let label = if devices.is_empty() && !self.meeting.devices_busy {
            "无设备".to_owned()
        } else {
            self.device_label(microphone)
        };
        let view = cx.entity().downgrade();
        let control_size = px(24.);
        let inset = px(3.);
        let button = Button::new(if microphone {
            "microphone-device"
        } else {
            "system-device"
        })
        .ghost()
        .disabled(disabled)
        .size(control_size)
        .p_0()
        .rounded(px(6.))
        .child(
            svg()
                .path("icons/chevron-down.svg")
                .size(px(13.))
                .flex_shrink_0()
                .text_color(rgb(crate::ui::theme::palette().muted)),
        );
        let trigger = if disabled {
            button.into_any_element()
        } else {
            button
                .dropdown_menu(move |menu, _, _| {
                    let mut menu = menu
                        .scrollable(true)
                        .max_h(px(280.))
                        .min_w(px(220.))
                        .max_w(px(420.));
                    for (id, name) in std::iter::once((None, "默认设备".to_owned())).chain(
                        devices
                            .iter()
                            .map(|(id, name)| (Some(id.clone()), name.clone())),
                    ) {
                        let checked = id == selected;
                        let view = view.clone();
                        menu = menu.item(PopupMenuItem::new(name).checked(checked).on_click(
                            move |_, _, cx| {
                                let _ = view.update(cx, |view, cx| {
                                    view.select_device(microphone, id.clone(), cx)
                                });
                            },
                        ));
                    }
                    menu
                })
                .into_any_element()
        };
        div()
            .p(inset)
            .rounded(px(7.))
            .bg(if enabled {
                rgba(crate::ui::theme::palette().hover)
            } else {
                rgba(crate::ui::theme::palette().chip)
            })
            .flex()
            .items_center()
            .gap(inset)
            .child(
                icon_toggle(
                    if microphone {
                        "microphone-source"
                    } else {
                        "system-source"
                    },
                    if microphone {
                        "icons/microphone.svg"
                    } else {
                        "icons/monitor.svg"
                    },
                    enabled,
                    match (microphone, enabled) {
                        (true, true) => "麦克风已开启",
                        (true, false) => "麦克风已关闭",
                        (false, true) => "电脑声音已开启",
                        (false, false) => "电脑声音已关闭",
                    },
                )
                .relative()
                .size(control_size)
                .when(!enabled, |button| {
                    button.child(
                        svg()
                            .absolute()
                            .inset_0()
                            .m_auto()
                            .size(px(18.))
                            .path("icons/slash.svg")
                            .text_color(rgb(crate::ui::theme::palette().error)),
                    )
                })
                .when(idle, |d| {
                    d.on_click(cx.listener(move |view, _, _, cx| {
                        if view.phase != Phase::Idle {
                            return;
                        }
                        if microphone {
                            view.app_config.meeting.microphone_enabled =
                                !view.app_config.meeting.microphone_enabled;
                        } else {
                            view.app_config.meeting.system_enabled =
                                !view.app_config.meeting.system_enabled;
                        }
                        view.save_meeting_config(cx);
                    }))
                }),
            )
            .when(!dense, |chip| {
                chip.child(
                    div()
                        .text_size(px(12.))
                        .text_color(if enabled { rgb(crate::ui::theme::palette().text) } else { rgb(crate::ui::theme::palette().muted) })
                        .child(if microphone {
                            "麦克风"
                        } else {
                            "电脑声音"
                        }),
                )
            })
            .when(!compact, |d| {
                d.child(
                    div()
                        .max_w(px(120.))
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.))
                        .text_color(rgb(crate::ui::theme::palette().muted))
                        .child(label),
                )
            })
            .child(
                div()
                    .opacity(if enabled { 1. } else { 0.45 })
                    .size(control_size)
                    .flex_shrink_0()
                    .child(trigger),
            )
            .into_any_element()
    }

    fn history_panel(
        &self,
        panel_width: Pixels,
        panel_height: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let idle = self.capture_inactive();
        let available = idle && self.meeting.history_operation.is_none();
        let mut panel = div()
            .id("history-panel")
            .occlude()
            .absolute()
            .top(px(56.))
            .right(px(12.))
            .w(panel_width)
            .max_h(panel_height)
            .overflow_y_scroll()
            .p_4()
            .bg(rgb(crate::ui::theme::palette().chrome))
            .border_1()
            .border_color(rgb(crate::ui::theme::palette().line))
            .rounded(px(8.))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child("会议历史")
                    .child(div().flex_1())
                    .when(available && !self.meeting.history.is_empty(), |d| {
                        let label = if self.meeting.confirm_delete_all {
                            "确认清空"
                        } else {
                            "清空全部"
                        };
                        d.child(
                            div()
                                .id("clear-all-history")
                                .tab_stop(true)
                                .focusable()
                                .focus(focus_ring)
                                .px(px(8.))
                                .h(px(24.))
                                .rounded(px(6.))
                                .flex()
                                .items_center()
                                .cursor_pointer()
                                .text_size(px(11.))
                                .text_color(rgb(if self.meeting.confirm_delete_all {
                                    crate::ui::theme::palette().error
                                } else {
                                    crate::ui::theme::palette().muted
                                }))
                                .bg(rgba(crate::ui::theme::palette().chip))
                                .hover(|s| s.bg(rgba(crate::ui::theme::palette().hover)).text_color(rgb(crate::ui::theme::palette().error)))
                                .on_click(cx.listener(|view, _, _, cx| {
                                    if view.meeting.confirm_delete_all {
                                        view.delete_history(None, cx);
                                    } else {
                                        view.meeting.confirm_delete_all = true;
                                        view.meeting.confirm_delete_id = None;
                                        cx.notify();
                                    }
                                }))
                                .child(label),
                        )
                    })
                    .child(
                        icon_action("close-history", "icons/close.svg", false, "关闭历史列表")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.meeting.history_open = false;
                                view.meeting.confirm_delete_all = false;
                                view.meeting.confirm_delete_id = None;
                                cx.notify();
                            })),
                    ),
            );
        if !idle {
            panel = panel.child("停止当前会议后才能打开或删除历史");
        }
        if let Some(operation) = self.meeting.history_operation {
            panel = panel.child(match operation {
                HistoryOperation::Listing => "正在读取历史…",
                HistoryOperation::Opening => "正在打开会议…",
                HistoryOperation::Deleting => "正在删除会议…",
            });
        }
        if let Some(error) = &self.meeting.history_error {
            panel = panel.child(div().text_color(rgb(crate::ui::theme::palette().error)).child(error.clone()));
        } else if self.meeting.history.is_empty() && self.meeting.history_operation.is_none() {
            panel = panel.child("暂无已保存的会议");
        }
        for (index, info) in self.meeting.history.iter().enumerate() {
            let id_open = info.id.clone();
            let id_delete = info.id.clone();
            let confirming_delete = self.meeting.confirm_delete_id.as_deref() == Some(&info.id);
            panel = panel.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .id(("history-title", index))
                                    .truncate()
                                    .child(info.title.clone())
                                    .tooltip({
                                        let title = info.title.clone();
                                        move |window, cx| {
                                            gpui_component::tooltip::Tooltip::new(title.clone())
                                                .build(window, cx)
                                        }
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(crate::ui::theme::palette().muted))
                                    .truncate()
                                    .child(format!(
                                        "{} 条记录 · {}",
                                        info.records,
                                        crate::meeting::format_unix(info.created_unix)
                                    )),
                            ),
                    )
                    .when(available, |d| {
                        d.child(
                            icon_action(
                                ("delete-history", index),
                                if confirming_delete {
                                    "icons/check.svg"
                                } else {
                                    "icons/close.svg"
                                },
                                false,
                                if confirming_delete {
                                    "确认删除此会议文件"
                                } else {
                                    "删除此会议"
                                },
                            )
                            .size(px(26.))
                            .text_color(rgb(if confirming_delete { crate::ui::theme::palette().error } else { crate::ui::theme::palette().muted }))
                            .on_click(cx.listener(
                                move |view, _, _, cx| {
                                    if view.meeting.confirm_delete_id.as_deref() == Some(&id_delete)
                                    {
                                        view.delete_history(Some(id_delete.clone()), cx);
                                    } else {
                                        view.meeting.confirm_delete_id = Some(id_delete.clone());
                                        view.meeting.confirm_delete_all = false;
                                        cx.notify();
                                    }
                                },
                            )),
                        )
                    })
                    .child(
                        icon_action(
                            ("open-history", index),
                            "icons/chevron-right.svg",
                            false,
                            "打开此会议",
                        )
                        .opacity(if available { 1. } else { 0.4 })
                        .when(available, |button| {
                            button.on_click(cx.listener(move |view, _, _, cx| {
                                view.load_meeting(id_open.clone(), cx)
                            }))
                        }),
                    ),
            );
        }
        panel.into_any_element()
    }

    fn speakers_panel(
        &mut self,
        panel_width: Pixels,
        panel_height: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut ids: Vec<_> = self
            .session
            .records
            .iter()
            .filter_map(|r| r.speaker)
            .chain(self.meeting.document.speakers.keys().copied())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        let mut panel = div()
            .id("speakers-panel")
            .occlude()
            .absolute()
            .top(px(56.))
            .right(px(12.))
            .w(panel_width)
            .max_h(panel_height)
            .overflow_y_scroll()
            .p_4()
            .bg(rgb(crate::ui::theme::palette().chrome))
            .border_1()
            .border_color(rgb(crate::ui::theme::palette().line))
            .rounded(px(8.))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(if self.meeting.selected_record.is_some() {
                        "指定此行说话人"
                    } else {
                        "说话人管理"
                    })
                    .child(
                        icon_action("close-speakers", "icons/close.svg", false, "关闭说话人管理")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.meeting.speakers_open = false;
                                cx.notify();
                            })),
                    ),
            );
        let speaker_ready = crate::speaker::ready();
        if !speaker_ready
            || self.meeting.speaker_downloading
            || !self.meeting.speaker_error.is_empty()
        {
            let status_text = if self.meeting.speaker_downloading {
                "正在下载声纹模型（约 27 MB）…".to_owned()
            } else if !self.meeting.speaker_error.is_empty() {
                self.meeting.speaker_error.clone()
            } else if speaker_ready {
                "声纹模型已就绪".to_owned()
            } else {
                "声纹模型未下载（约 27 MB），点击下载后方可自动区分说话人".to_owned()
            };
            let has_err =
                !self.meeting.speaker_error.is_empty() && !self.meeting.speaker_downloading;
            panel = panel.child(
                div()
                    .p_2()
                    .rounded(px(6.))
                    .bg(rgba(crate::ui::theme::palette().chip))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(11.))
                            .text_color(rgb(if has_err { crate::ui::theme::palette().error } else { crate::ui::theme::palette().muted }))
                            .child(status_text),
                    )
                    .when(!speaker_ready && !self.meeting.speaker_downloading, |d| {
                        d.child(
                            icon_action(
                                "download-speaker-model",
                                "icons/download.svg",
                                true,
                                "下载声纹模型（CAM++ 中英, 27 MB）",
                            )
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.download_speaker_model(cx);
                            })),
                        )
                    }),
            );
        }
        if let Some(input) = self.meeting.speaker_name.clone() {
            panel = panel
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(Input::new(&input).bg(rgb(crate::ui::theme::palette().input_bg)))
                        .child(
                            icon_action(
                                "rename-speaker",
                                "icons/check.svg",
                                false,
                                "将选中说话人改为输入的名称",
                            )
                            .on_click(cx.listener(|view, _, _, cx| {
                                if let (Some(id), Some(input)) = (
                                    view.meeting.selected_speaker,
                                    view.meeting.speaker_name.as_ref(),
                                ) {
                                    let name = input.read(cx).value().trim().to_owned();
                                    if !name.is_empty() {
                                        view.meeting.document.speakers.insert(id, name);
                                        if !view.summary.is_empty() {
                                            view.meeting.notes_status =
                                                "说话人已变更，可重新生成纪要".into();
                                        }
                                        view.queue_meeting_save(cx);
                                        view.reset_preserving_scroll();
                                    }
                                }
                                cx.notify();
                            })),
                        ),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(crate::ui::theme::palette().muted))
                        .child("先选说话人，再改名；合并按钮将选中说话人的全部记录归入目标。"),
                );
        }
        if self.meeting.selected_record.is_some() {
            panel = panel.child(
                icon_tab(
                    "assign-unknown",
                    "icons/user.svg",
                    "未知说话人",
                    false,
                    "将此行标记为未知说话人",
                )
                .on_click(cx.listener(|view, _, _, cx| view.change_speaker(None, false, cx))),
            );
        }
        for id in ids.iter().copied() {
            panel = panel.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        icon_tab(
                            ("select-speaker", id as usize),
                            "icons/user.svg",
                            self.speaker_label(Some(id)),
                            self.meeting.selected_speaker == Some(id),
                            "选择说话人以改名或合并",
                        )
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                view.meeting.selected_speaker = Some(id);
                                let label = view.speaker_label(Some(id));
                                view.meeting.speaker_name =
                                    Some(cx.new(|cx| {
                                        InputState::new(window, cx).default_value(label)
                                    }));
                                cx.notify();
                            },
                        )),
                    )
                    .child(div().flex_1())
                    .when(self.meeting.selected_record.is_some(), |d| {
                        d.child(
                            icon_action(
                                ("assign-speaker", id as usize),
                                "icons/check.svg",
                                false,
                                "将此行指定为该说话人",
                            )
                            .on_click(cx.listener(
                                move |view, _, _, cx| view.change_speaker(Some(id), false, cx),
                            )),
                        )
                    })
                    .when(
                        self.meeting.selected_speaker.is_some()
                            && self.meeting.selected_speaker != Some(id),
                        |d| {
                            let can_merge = matches!(self.phase, Phase::Idle | Phase::Stopped);
                            d.child(
                                icon_action(
                                    ("merge-speaker", id as usize),
                                    "icons/arrow-right.svg",
                                    false,
                                    if can_merge {
                                        "将选中说话人合并到此说话人"
                                    } else {
                                        "停止录制后可合并说话人"
                                    },
                                )
                                .when(!can_merge, |btn| btn.opacity(0.4))
                                .when(can_merge, |btn| {
                                    btn.on_click(cx.listener(move |view, _, _, cx| {
                                        view.change_speaker(Some(id), true, cx)
                                    }))
                                }),
                            )
                        },
                    ),
            );
        }
        panel = panel.child(
            icon_action(
                "add-speaker",
                "icons/plus.svg",
                false,
                "新增说话人，随后可改名或指定记录",
            )
            .on_click(cx.listener(|view, _, window, cx| {
                let next = view
                    .session
                    .records
                    .iter()
                    .filter_map(|r| r.speaker)
                    .chain(view.meeting.document.speakers.keys().copied())
                    .max()
                    .map(|id| id + 1)
                    .unwrap_or(1);
                let label = format!("说话人 {}", next);
                view.meeting.document.speakers.insert(next, label.clone());
                view.meeting.selected_speaker = Some(next);
                view.meeting.speaker_name =
                    Some(cx.new(|cx| InputState::new(window, cx).default_value(label)));
                view.queue_meeting_save(cx);
                cx.notify();
            })),
        );
        panel.into_any_element()
    }

    fn active_order(&self) -> &[usize] {
        self.meeting
            .filtered_order
            .as_deref()
            .unwrap_or(&self.meeting.order)
    }

    fn is_filtered(&self) -> bool {
        self.meeting.filtered_order.is_some()
    }

    fn list_item_count(&self) -> usize {
        if self.is_filtered() {
            self.active_order().len()
        } else {
            self.session.records.len() + 1
        }
    }

    fn rebuild_filter(&mut self) {
        let query = self.meeting.search_query.trim().to_lowercase();
        let source_filter = self.meeting.source_filter;
        if query.is_empty() && source_filter.is_none() {
            let was_filtered = self.meeting.filtered_order.take().is_some();
            if was_filtered {
                self.list.reset(self.list_item_count());
                if self.follow {
                    self.follow_latest();
                }
            }
            return;
        }
        let filtered: Vec<usize> = self
            .meeting
            .order
            .iter()
            .copied()
            .filter(|&raw_index| {
                let Some(record) = self.session.records.get(raw_index) else {
                    return false;
                };
                if source_filter.is_some_and(|s| record.source != s) {
                    return false;
                }
                if query.is_empty() {
                    return true;
                }
                let speaker = self.speaker_label(record.speaker).to_lowercase();
                record.original.to_lowercase().contains(&query)
                    || record.translation.to_lowercase().contains(&query)
                    || speaker.contains(&query)
            })
            .collect();
        self.meeting.filtered_order = Some(filtered);
        self.list.reset(self.list_item_count());
    }

    fn clear_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.meeting.search_query.clear();
        self.meeting.source_filter = None;
        if let Some(input) = self.meeting.search_input.clone() {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        }
        self.rebuild_filter();
        cx.notify();
    }

    fn cancel_retries(&mut self) {
        for (_, cancel) in self.meeting.retry_cancels.drain() {
            cancel.store(true, Ordering::Release);
        }
    }

    fn retry_record_translation(&mut self, record_id: u64, cx: &mut Context<Self>) {
        let Some(raw_index) = self
            .session
            .records
            .iter()
            .position(|record| record.id == record_id)
        else {
            return;
        };
        let original = self.session.records[raw_index].original.clone();
        if original.trim().is_empty() {
            return;
        }
        let mut config = TranslatorConfig::from(&self.app_config.translate);
        if self.app_config.translate.mode == crate::config::TranslationMode::Local {
            let spec = crate::translate_model::selected(
                self.app_config.translate.local_model.as_deref(),
            );
            let path = crate::translate_model::model_path(
                self.app_config.translate.local_model_dir.as_deref(),
                spec,
            );
            if !crate::translate_model::ready(
                self.app_config.translate.local_model_dir.as_deref(),
                spec,
            ) {
                self.set_transient_status("请先在「设置 → 翻译」下载本地翻译模型", cx);
                cx.notify();
                return;
            }
            config.local_model = Some(path);
        } else if config.base_url.trim().is_empty() || config.model.trim().is_empty() {
            self.set_transient_status("请先在「设置 → 翻译」配置翻译服务", cx);
            cx.notify();
            return;
        }
        let Some(changed_raw) = self.session.retry_translation(record_id) else {
            return;
        };
        if let Some(old) = self.meeting.retry_cancels.remove(&record_id) {
            old.store(true, Ordering::Release);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.meeting.retry_cancels.insert(record_id, cancel.clone());
        let display_pos = self.display_index(changed_raw);
        let context: Vec<crate::translator::TranslationContextLine> = self
            .meeting
            .order
            .get(..display_pos)
            .unwrap_or(&[])
            .iter()
            .rev()
            .take(3)
            .rev()
            .filter_map(|&idx| self.session.records.get(idx))
            .map(|r| crate::translator::TranslationContextLine {
                id: r.id,
                text: r.original.clone(),
            })
            .collect();
        let meeting_id = self.meeting.document.id.clone();
        if self.is_filtered() {
            self.rebuild_filter();
        } else {
            self.list.splice(display_pos..display_pos + 1, 1);
        }
        self.bump_live();
        cx.notify();

        let (tx, rx) = async_channel::bounded::<Result<Option<String>, String>>(16);
        let worker_cancel = cancel.clone();
        std::thread::Builder::new()
            .name("timf-retry-translate".into())
            .spawn(move || {
                let partial_tx = tx.clone();
                let result = crate::translator::translate_once(
                    &config,
                    &original,
                    &context,
                    &worker_cancel,
                    move |text| {
                        let _ = partial_tx.try_send(Ok(Some(text)));
                    },
                );
                let _ = match result {
                    Ok(text) => {
                        let _ = tx.send_blocking(Ok(Some(text)));
                        tx.send_blocking(Ok(None))
                    }
                    Err(err) => tx.send_blocking(Err(err.to_string())),
                };
            })
            .ok();

        cx.spawn(async move |this, cx| {
            while let Ok(message) = rx.recv().await {
                if cancel.load(Ordering::Acquire) {
                    break;
                }
                let updated = this.update(cx, |view, cx| {
                    if view.meeting.document.id != meeting_id {
                        return false;
                    }
                    let changed = match message {
                        Ok(Some(text)) => view.session.translate(record_id, text),
                        Ok(None) => {
                            view.meeting.retry_cancels.remove(&record_id);
                            let res = view.session.finish_translation(record_id, None);
                            if res.is_some() {
                                view.queue_meeting_save(cx);
                            }
                            res
                        }
                        Err(err) => {
                            view.meeting.retry_cancels.remove(&record_id);
                            let res = view.session.finish_translation(record_id, Some(err));
                            if res.is_some() {
                                view.queue_meeting_save(cx);
                            }
                            res
                        }
                    };
                    if let Some(raw_ix) = changed {
                        if view.is_filtered() {
                            view.rebuild_filter();
                        } else {
                            let disp = view.display_index(raw_ix);
                            view.list.splice(disp..disp + 1, 1);
                        }
                        view.bump_live();
                        cx.notify();
                    }
                    true
                });
                if !matches!(updated, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn begin_edit_record(
        &mut self,
        record_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(record) = self.session.records.iter().find(|r| r.id == record_id) else {
            return;
        };
        let orig_val = record.original.clone();
        let trans_val = record.translation.clone();
        let edit_original = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("原文")
                .default_value(orig_val)
        });
        let edit_translation = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("译文（可留空）")
                .default_value(trans_val)
        });
        self.meeting.editing_record = Some(record_id);
        self.meeting.edit_original = Some(edit_original);
        self.meeting.edit_translation = Some(edit_translation);
        self.reset_preserving_scroll();
        cx.notify();
    }

    fn commit_edit_record(&mut self, cx: &mut Context<Self>) {
        let Some(record_id) = self.meeting.editing_record else {
            return;
        };
        let Some(orig_input) = self.meeting.edit_original.as_ref() else {
            return;
        };
        let Some(trans_input) = self.meeting.edit_translation.as_ref() else {
            return;
        };
        let original = orig_input.read(cx).value().to_string();
        let translation = trans_input.read(cx).value().to_string();
        if original.trim().is_empty() {
            self.set_transient_status("原文不能为空", cx);
            cx.notify();
            return;
        }
        self.meeting.editing_record = None;
        self.meeting.edit_original = None;
        self.meeting.edit_translation = None;
        if self.session.update_text(record_id, original, translation).is_some() {
            if !self.summary.is_empty() {
                self.meeting.notes_status = "记录已修改，可重新生成纪要".into();
            }
            self.reset_preserving_scroll();
            self.queue_meeting_save(cx);
            self.bump_live();
        }
        cx.notify();
    }

    fn cancel_edit_record(&mut self, cx: &mut Context<Self>) {
        if self.meeting.editing_record.take().is_some() {
            self.meeting.edit_original = None;
            self.meeting.edit_translation = None;
            self.reset_preserving_scroll();
            cx.notify();
        }
    }

    fn rebuild_raw_to_display(&mut self) {
        self.meeting
            .raw_to_display
            .resize(self.session.records.len(), 0);
        for (display, &raw) in self.meeting.order.iter().enumerate() {
            if raw < self.meeting.raw_to_display.len() {
                self.meeting.raw_to_display[raw] = display;
            }
        }
    }

    fn reorder_records(&mut self) {
        let mut order: Vec<_> = (0..self.session.records.len()).collect();
        order.sort_by(|&a, &b| {
            self.session.records[a]
                .start_seconds
                .total_cmp(&self.session.records[b].start_seconds)
                .then(self.session.records[a].id.cmp(&self.session.records[b].id))
        });
        if order != self.meeting.order {
            self.meeting.order = order;
            self.rebuild_raw_to_display();
            if self.is_filtered() {
                self.rebuild_filter();
            } else {
                self.list.reset(self.list_item_count());
            }
        }
    }

    /// Append in O(1) when chronological; otherwise re-sort and return false.
    fn insert_record_order(&mut self, raw_index: usize) -> bool {
        if self.meeting.order.len() + 1 == self.session.records.len() {
            let in_order = self.meeting.order.last().is_none_or(|&prev| {
                let a = &self.session.records[prev];
                let b = &self.session.records[raw_index];
                a.start_seconds
                    .total_cmp(&b.start_seconds)
                    .then(a.id.cmp(&b.id))
                    .is_le()
            });
            if in_order {
                let display_ix = self.meeting.order.len();
                self.meeting.order.push(raw_index);
                if raw_index == self.meeting.raw_to_display.len() {
                    self.meeting.raw_to_display.push(display_ix);
                } else {
                    self.rebuild_raw_to_display();
                }
                return true;
            }
        }
        self.reorder_records();
        false
    }

    fn display_index(&self, raw_index: usize) -> usize {
        self.meeting
            .raw_to_display
            .get(raw_index)
            .copied()
            .unwrap_or(raw_index)
    }

    fn visible_status(&self) -> Option<(String, bool)> {
        let text = self.status.as_ref().trim();
        if text.is_empty() || matches!(text, "准备就绪" | "正在记录" | "已暂停" | "会话已停止")
        {
            return None;
        }
        Some((text.to_owned(), status_is_error(text)))
    }

    fn document_snapshot(&self) -> crate::meeting::MeetingDocument {
        let mut document = self.meeting.document.clone();
        let records = if self.meeting.order.len() == self.session.records.len() {
            self.meeting
                .order
                .iter()
                .map(|&i| self.session.records[i].clone())
                .collect()
        } else {
            self.session.records.clone()
        };
        document.session = Session::snapshot_with_records(records, self.session.revision);
        document.notes = self.summary.clone();
        document.ended = self.phase == Phase::Stopped;
        document
    }

    fn ordered_text(&self) -> String {
        self.session.text_ordered(&self.meeting.order)
    }

    fn enqueue_meeting_save(&self) {
        if self.session.records.is_empty() {
            return;
        }
        let snapshot = (
            crate::meeting::next_save_generation(),
            self.document_snapshot(),
        );
        *self
            .meeting
            .save_latest
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(snapshot);
        let _ = self.meeting.save_notify_tx.try_send(());
    }

    fn queue_meeting_save(&mut self, cx: &mut Context<Self>) {
        if let Some(rx) = self.meeting.save_notify_rx.take() {
            let latest = Arc::clone(&self.meeting.save_latest);
            cx.spawn(async move |this, cx| {
                while rx.recv().await.is_ok() {
                    loop {
                        let next = latest
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .take();
                        let Some((generation, document)) = next else {
                            break;
                        };
                        let (id, result) = cx
                            .background_executor()
                            .spawn(async move {
                                let result = crate::meeting::save_ordered(&document, generation);
                                (document.id, result)
                            })
                            .await;
                        if let Err(error) = result {
                            let _ = this.update(cx, |view, cx| {
                                if view.meeting.document.id == id {
                                    view.status = format!("会议保存失败：{error}").into();
                                    cx.notify();
                                }
                            });
                        }
                    }
                }
            })
            .detach();
        }
        if self.meeting.save_timer.is_none() {
            self.meeting.save_timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(1500))
                    .await;
                let _ = this.update(cx, |view, _| {
                    view.meeting.save_timer.take();
                    view.enqueue_meeting_save();
                });
            }));
        }
    }

    fn refresh_devices(&mut self, cx: &mut Context<Self>) {
        if self.meeting.devices_busy {
            return;
        }
        self.meeting.devices_busy = true;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    [
                        crate::audio::devices(crate::audio::AudioSource::System),
                        crate::audio::devices(crate::audio::AudioSource::Microphone),
                    ]
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.meeting.devices_busy = false;
                for (index, devices) in result.into_iter().enumerate() {
                    match devices {
                        Ok(devices) => view.meeting.devices[index] = devices,
                        Err(error) => view.status = format!("设备列表读取失败：{error}").into(),
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_meeting_config(&mut self, cx: &mut Context<Self>) {
        let config = self.app_config.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { config.save() })
                .await;
            if let Err(error) = result {
                let _ = this.update(cx, |view, cx| {
                    view.status = format!("保存设置失败：{error}").into();
                    cx.notify();
                });
            }
        })
        .detach();
        self.bump_settings();
        cx.notify();
    }

    fn select_device(&mut self, microphone: bool, id: Option<String>, cx: &mut Context<Self>) {
        if !matches!(self.phase, Phase::Idle | Phase::Stopped)
            || self.meeting.devices_busy
            || self.meeting.devices[usize::from(microphone)].is_empty()
        {
            return;
        }
        if microphone {
            self.app_config.meeting.microphone_device = id;
        } else {
            self.app_config.meeting.system_device = id;
        }
        self.save_meeting_config(cx);
    }

    fn device_label(&self, microphone: bool) -> String {
        if self.meeting.devices_busy {
            return "读取设备中…".into();
        }
        let selected = if microphone {
            &self.app_config.meeting.microphone_device
        } else {
            &self.app_config.meeting.system_device
        };
        selected
            .as_ref()
            .map(|id| {
                self.meeting.devices[usize::from(microphone)]
                    .iter()
                    .find(|(key, _)| key == id)
                    .map(|(_, name)| name.clone())
                    .unwrap_or_else(|| "设备不可用".into())
            })
            .unwrap_or_else(|| "默认设备".into())
    }

    fn capture_inactive(&self) -> bool {
        self.pipeline.is_none() && matches!(self.phase, Phase::Idle | Phase::Stopped)
    }

    fn open_history(&mut self, cx: &mut Context<Self>) {
        self.meeting.history_open = !self.meeting.history_open;
        self.meeting.confirm_delete_id = None;
        self.meeting.confirm_delete_all = false;
        self.meeting.speakers_open = false;
        if self.meeting.history_open && self.settings.is_some() {
            self.close_settings(cx);
        }
        if !self.meeting.history_open || self.meeting.history_operation.is_some() {
            cx.notify();
            return;
        }
        self.meeting.history_error = None;
        self.meeting.history_operation = Some(HistoryOperation::Listing);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async { crate::meeting::MeetingDocument::list() })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.meeting.history_operation = None;
                match result {
                    Ok(items) => view.meeting.history = items,
                    Err(error) => {
                        view.meeting.history.clear();
                        view.meeting.history_error = Some(format!("历史读取失败：{error}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn delete_history(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if !self.capture_inactive() || self.meeting.history_operation.is_some() || self.quitting {
            return;
        }
        self.meeting.confirm_delete_all = false;
        self.meeting.confirm_delete_id = None;
        self.meeting.history_error = None;
        self.meeting.history_operation = Some(HistoryOperation::Deleting);
        self.bump_live();
        cx.notify();
        let current_id = self.meeting.document.id.clone();
        cx.spawn(async move |this, cx| {
            let target = id.clone();
            let (result, remaining) = cx
                .background_executor()
                .spawn(async move {
                    use crate::meeting::MeetingDocument;
                    match target {
                        Some(id) => (MeetingDocument::delete(&id), None),
                        None => {
                            let result = MeetingDocument::delete_all(&current_id);
                            // Some files may have been removed before an error.
                            let remaining = if result.is_err() {
                                MeetingDocument::list().ok()
                            } else {
                                None
                            };
                            (result, remaining)
                        }
                    }
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.meeting.history_operation = None;
                match result {
                    Ok(()) => {
                        if id.as_ref().is_none_or(|id| id == &view.meeting.document.id) {
                            view.reset_session(cx);
                        }
                        if let Some(id) = id {
                            view.meeting.history.retain(|item| item.id != id);
                            view.set_transient_status("已删除会议记录", cx);
                        } else {
                            view.meeting.history.clear();
                            view.set_transient_status("已清空全部历史", cx);
                        }
                    }
                    Err(error) => {
                        if let Some(remaining) = remaining {
                            view.meeting.history = remaining;
                        }
                        let message = if id.is_some() {
                            format!("删除失败：{error}")
                        } else {
                            format!("清空失败：{error}")
                        };
                        view.meeting.history_error = Some(message.clone());
                        view.status = message.into();
                    }
                }
                if view.quitting {
                    Self::finish_quit(cx);
                }
                view.bump_live();
                cx.notify();
            });
        })
        .detach();
    }

    fn load_meeting(&mut self, id: String, cx: &mut Context<Self>) {
        if !self.capture_inactive() || self.meeting.history_operation.is_some() || self.quitting {
            return;
        }
        if id == self.meeting.document.id {
            // The open meeting can already be newer than its saved snapshot.
            self.meeting.history_open = false;
            self.meeting.confirm_delete_id = None;
            self.meeting.confirm_delete_all = false;
            cx.notify();
            return;
        }
        self.meeting.history_error = None;
        self.meeting.history_operation = Some(HistoryOperation::Opening);
        self.bump_live();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { crate::meeting::MeetingDocument::load(&id) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.meeting.history_operation = None;
                view.bump_live();
                cx.notify();
                if !view.capture_inactive() || view.quitting {
                    return;
                }
                match result {
                    Ok(mut document) => {
                        view.meeting.save_timer = None;
                        view.enqueue_meeting_save();
                        view.cancel_summary();
                        view.cancel_retries();
                        view.meeting.filtered_order = None;
                        view.meeting.search_query.clear();
                        view.meeting.source_filter = None;
                        view.meeting.editing_record = None;
                        view.meeting.edit_original = None;
                        view.meeting.edit_translation = None;
                        view.session = std::mem::take(&mut document.session);
                        if view
                            .session
                            .records
                            .iter()
                            .any(|record| record.state == TranslationState::Pending)
                        {
                            view.session.settle();
                        }
                        view.summary = document.notes.clone();
                        let max_end = view
                            .session
                            .records
                            .iter()
                            .map(|r| r.end_seconds)
                            .fold(0.0_f64, f64::max);
                        view.meeting.accumulated = Duration::from_secs_f64(max_end.max(0.0));
                        view.meeting.running_since = None;
                        view.meeting.document = document;
                        view.meeting.pending.clear();
                        view.meeting.source_status.clear();
                        view.tab = Tab::Records;
                        view.meeting.notes_status.clear();
                        view.meeting.speakers_open = false;
                        view.meeting.selected_record = None;
                        view.meeting.selected_speaker = None;
                        view.active_session_id = None;
                        view.pipeline_error = None;
                        view.exported_revision = Some(view.session.revision);
                        view.preview = PreviewState::default();
                        view.phase = Phase::Stopped;
                        view.meeting.history_open = false;
                        view.meeting.confirm_delete_id = None;
                        view.meeting.confirm_delete_all = false;
                        view.reorder_records();
                        view.list.reset(view.session.records.len() + 1);
                        view.status_generation = view.status_generation.wrapping_add(1);
                        view.status = "会话已停止".into();
                    }
                    Err(error) => {
                        let message = format!("打开会议失败：{error}");
                        view.meeting.history_error = Some(message.clone());
                        view.status = message.into();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn speaker_label(&self, speaker: Option<u32>) -> String {
        speaker
            .map(|id| {
                self.meeting
                    .document
                    .speakers
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| format!("说话人 {}", id))
            })
            .unwrap_or_else(|| "未知说话人".into())
    }

    fn open_speakers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.meeting.speakers_open = true;
        self.meeting.selected_speaker = None;
        self.meeting.history_open = false;
        if self.settings.is_some() {
            self.close_settings(cx);
        }
        self.meeting.speaker_name =
            Some(cx.new(|cx| InputState::new(window, cx).default_value("")));
        cx.notify();
    }

    fn change_speaker(&mut self, target: Option<u32>, merge: bool, cx: &mut Context<Self>) {
        let ids: Vec<_> = self
            .session
            .records
            .iter()
            .filter(|r| {
                if merge {
                    self.meeting.selected_speaker.is_some()
                        && r.speaker == self.meeting.selected_speaker
                } else {
                    Some(r.id) == self.meeting.selected_record
                }
            })
            .map(|r| (r.id, r.source))
            .collect();
        for (id, source) in ids {
            self.session.set_metadata(id, source, target);
        }
        if merge
            && let Some(old) = self.meeting.selected_speaker
            && Some(old) != target
        {
            self.meeting.document.speakers.remove(&old);
            self.meeting.selected_speaker = None;
            self.meeting.speaker_name = None;
        }
        if !self.summary.is_empty() {
            self.meeting.notes_status = "说话人已变更，可重新生成纪要".into();
        }
        self.reset_preserving_scroll();
        self.queue_meeting_save(cx);
        self.bump_live();
        cx.notify();
    }

    fn download_speaker_model(&mut self, cx: &mut Context<Self>) {
        if self.meeting.speaker_downloading || crate::speaker::ready() {
            return;
        }
        self.meeting.speaker_downloading = true;
        self.meeting.speaker_error.clear();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async { crate::speaker::download() })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.meeting.speaker_downloading = false;
                match result {
                    Ok(()) => {
                        view.meeting.speaker_error.clear();
                        view.status = "声纹模型下载完成".into();
                    }
                    Err(err) => {
                        view.meeting.speaker_error = format!("声纹模型下载失败：{err}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn update_notes(&mut self, cx: &mut Context<Self>) {
        if self.session.records.is_empty() || self.summary_cancel.is_some() {
            return;
        }
        let document = self.document_snapshot();
        let lines = document.note_lines(0);
        if lines.is_empty() {
            return;
        }
        let config = TranslatorConfig::from(&self.app_config.translate);
        match crate::meeting::start_notes(config, String::new(), lines, true) {
            Ok((cancel, events)) => {
                self.summary_cancel = Some(cancel);
                self.summary_generation += 1;
                let generation = self.summary_generation;
                self.meeting.draft_notes.clear();
                self.meeting.notes_status = "正在整理纪要…".into();
                cx.spawn(async move |this, cx| {
                    while let Ok(event) = events.recv().await {
                        let keep = this
                            .update(cx, |view, cx| {
                                if view.summary_generation != generation {
                                    return false;
                                }
                                match event {
                                    crate::meeting::NotesEvent::Text(text) => {
                                        view.meeting.draft_notes = text
                                    }
                                    crate::meeting::NotesEvent::Finished(result) => {
                                        view.summary_cancel = None;
                                        view.meeting.draft_notes.clear();
                                        match result {
                                            Ok(text) => {
                                                view.summary = text;
                                                view.exported_revision = None;
                                                view.meeting.document.notes_revision += 1;
                                                view.meeting.notes_status = "纪要已生成".into();
                                                view.queue_meeting_save(cx);
                                            }
                                            Err(error) => {
                                                view.meeting.notes_status = if view
                                                    .summary
                                                    .is_empty()
                                                {
                                                    format!("纪要失败：{error}")
                                                } else {
                                                    format!("纪要失败：{error}（已保留已有纪要）")
                                                };
                                            }
                                        }
                                        cx.notify();
                                        return false;
                                    }
                                }
                                cx.notify();
                                true
                            })
                            .unwrap_or(false);
                        if !keep {
                            break;
                        }
                    }
                })
                .detach();
            }
            Err(error) => self.meeting.notes_status = format!("纪要失败：{error}"),
        }
        cx.notify();
    }
}

fn meeting_action(
    id: &'static str,
    icon: &'static str,
    label: &'static str,
    primary: bool,
    compact: bool,
) -> Stateful<Div> {
    meeting_action_state(id, icon, label, primary, compact, false)
}

fn meeting_action_state(
    id: &'static str,
    icon: &'static str,
    label: &'static str,
    primary: bool,
    compact: bool,
    disabled: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .when(!disabled, |d| d.tab_stop(true).focusable())
        .focus(|style| style.border_1().border_color(rgb(crate::ui::theme::palette().text)))
        .when(compact, |d| d.size(px(32.)))
        .when(!compact, |d| d.h(px(36.)).px(px(16.)).gap_2())
        .rounded(px(8.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .when(!disabled, |d| d.cursor_pointer())
        .when(disabled, |d| d.opacity(0.45))
        .bg(if primary {
            rgb(ACCENT)
        } else {
            rgba(crate::ui::theme::palette().chip_active)
        })
        .when(!disabled, |d| {
            d.hover(move |style| {
                if primary {
                    style.bg(rgb(ACCENT_HOVER))
                } else {
                    style.bg(rgba(crate::ui::theme::palette().hover_strong))
                }
            })
            .active(|style| style.opacity(0.75))
        })
        .child(svg().path(icon).size(px(15.)).text_color(rgb(if primary {
            ON_ACCENT
        } else {
            crate::ui::theme::palette().text
        })))
        .when(!compact, |d| {
            d.child(
                div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(if primary { ON_ACCENT } else { crate::ui::theme::palette().text }))
                    .child(label),
            )
        })
        .when(compact, |d| {
            d.tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::new(label).build(window, cx)
            })
        })
}

fn format_elapsed(elapsed: Duration) -> String {
    let total = elapsed.as_secs();
    format!(
        "{:02}:{:02}:{:02}",
        total / 3600,
        (total % 3600) / 60,
        total % 60
    )
}

fn status_is_error(text: &str) -> bool {
    ["失败", "中断", "无法", "不可用", "错误", "请先", "请至少"]
        .iter()
        .any(|needle| text.contains(needle))
}
