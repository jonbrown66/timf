use super::session::{Session, TranslationState};
use crate::config::{AppConfig, SubtitleConfig, SubtitleMode};
use crate::download::{DownloadControl, DownloadStatus};
use crate::pipeline::{self, CloudOptions, PipelineHandle, PipelineOptions};
use crate::subtitle::{PreviewState, SubtitleEvent};
use crate::translator::TranslatorConfig;
use anyhow::Context as _;
use gpui::{prelude::*, *};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

const ACCENT: u32 = 0x1D4ED8;
const ACCENT_HOVER: u32 = 0x1E40AF;
const ON_ACCENT: u32 = 0xFFFFFF;
const STOP: u32 = 0xDC2626;

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Idle,
    Preparing,
    Running,
    Pausing,
    Paused,
    Resuming,
    Finishing,
    Stopped,
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum Tab {
    Records,
    Summary,
}

pub struct OverlayView {
    config: SubtitleConfig,
    app_config: AppConfig,
    pipeline: Option<PipelineHandle>,
    active_session_id: Option<u64>,
    events_tx: async_channel::Sender<SubtitleEvent>,
    phase: Phase,
    status: SharedString,
    pipeline_error: Option<String>,
    session: Session,
    preview: PreviewState,
    list: ListState,
    follow: bool,
    tab: Tab,
    summary: String,
    summary_cancel: Option<Arc<AtomicBool>>,
    summary_generation: u64,
    exported_revision: Option<u64>,
    export_busy: bool,
    download_cancel: Option<(String, Arc<DownloadControl>)>,
    download_progress: Option<DownloadStatus>,
    settings: Option<Entity<super::settings::SettingsView>>,
    settings_draft: Option<Entity<super::settings::SettingsView>>,
    pinned: bool,
    start_generation: u64,
    settings_revision: u64,
    live_revision: u64,
    status_generation: u64,
    live: Option<WindowHandle<gpui_component::Root>>,
    live_visible: bool,
    panel_id: usize,
    shell: Option<crate::shell::ShellHandle>,
    pub(crate) tray_available: bool,
    quitting: bool,
    meeting: MeetingUi,
}

include!("meeting_view.rs");

impl OverlayView {
    pub fn new(mut app_config: AppConfig, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // A saved click-through window must never start without a recovery path.
        app_config.live.locked = false;
        let (events_tx, events) = async_channel::bounded(128);
        let list = ListState::new(1, ListAlignment::Bottom, px(300.));
        let weak = cx.entity().downgrade();
        list.set_scroll_handler(move |event, _, cx| {
            let _ = weak.update(cx, |view, cx| {
                let next_follow = !event.is_scrolled;
                if view.follow != next_follow {
                    view.follow = next_follow;
                    cx.notify();
                }
            });
        });
        let search_input = cx.new(|cx| {
            gpui_component::input::InputState::new(window, cx)
                .placeholder("搜索原文、译文或说话人…")
        });
        cx.subscribe_in(&search_input, window, |view, input, event, _, cx| {
            if matches!(event, gpui_component::input::InputEvent::Change) {
                let next = input.read(cx).value().to_string();
                if view.meeting.search_query != next {
                    view.meeting.search_query = next;
                    view.rebuild_filter();
                    cx.notify();
                }
            }
        })
        .detach();
        let mut meeting = MeetingUi::new();
        meeting.search_input = Some(search_input);
        let mut view = Self {
            config: app_config.subtitle.clone(),
            app_config,
            pipeline: None,
            active_session_id: None,
            events_tx,
            phase: Phase::Idle,
            status: "准备就绪".into(),
            pipeline_error: None,
            session: Session::default(),
            preview: PreviewState::default(),
            list,
            follow: true,
            tab: Tab::Records,
            summary: String::new(),
            summary_cancel: None,
            summary_generation: 0,
            exported_revision: None,
            export_busy: false,
            download_cancel: None,
            download_progress: None,
            settings: None,
            settings_draft: None,
            pinned: true,
            start_generation: 0,
            settings_revision: 0,
            live_revision: 0,
            status_generation: 0,
            live: None,
            live_visible: false,
            panel_id: crate::app::window_id(window),
            shell: None,
            tray_available: false,
            quitting: false,
            meeting,
        };
        if view.app_config.check_updates_on_start {
            let (tx, rx) = async_channel::bounded(1);
            let _ = std::thread::Builder::new()
                .name("timf-startup-update-check".into())
                .spawn(move || {
                    let _ = tx.send_blocking(crate::updater::check_latest());
                });
            cx.spawn(async move |this, cx| {
                if let Ok(Ok(Some(info))) = rx.recv().await {
                    let _ = this.update(cx, |view, cx| {
                        if view.status.is_empty() {
                            view.status =
                                format!("发现新版本 v{}，可在「设置 → 关于」查看", info.version)
                                    .into();
                            cx.notify();
                        }
                    });
                }
            })
            .detach();
        }
        let overlay = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            let _ = overlay.update(cx, |view, cx| view.close_panel(window, cx));
            false
        });
        if std::env::args().any(|arg| arg == "--settings" || arg.starts_with("--settings=")) {
            let overlay = cx.entity().downgrade();
            window.defer(cx, move |window, cx| {
                let page = std::env::args()
                    .find_map(|arg| arg.strip_prefix("--settings=").map(str::to_owned))
                    .unwrap_or_else(|| "root".into());
                let _ = overlay.update(cx, |view, cx| view.open_settings(&page, window, cx));
            });
        }
        cx.observe_window_bounds(window, |view, window, _| {
            let bounds = window.bounds();
            view.app_config.subtitle.position =
                Some([bounds.origin.x.into(), bounds.origin.y.into()]);
            view.app_config.subtitle.panel_size =
                Some([bounds.size.width.into(), bounds.size.height.into()]);
        })
        .detach();
        cx.on_app_quit(|view, _cx| {
            if let Some(handle) = view.pipeline.take() {
                handle.stop();
            }
            view.cancel_summary();
            view.cancel_retries();
            if let Some((_, control)) = view.download_cancel.take() {
                control.cancel();
            }
            if let Err(err) = view.app_config.save() {
                tracing::warn!("save failed: {err}");
            }
            if !view.session.records.is_empty() {
                let document = view.document_snapshot();
                let generation = crate::meeting::next_save_generation();
                if let Err(error) = crate::meeting::save_ordered(&document, generation) {
                    tracing::error!("save meeting on exit: {error}");
                }
            }
            crate::asr::shutdown();
            crate::translator_local::clear_cache();
            async {}
        })
        .detach();
        cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                if this.update(cx, |view, cx| view.event(event, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        view.refresh_devices(cx);
        {
            let asr_spec = crate::asr_models::selected(view.app_config.asr.model.as_deref());
            let inline_cloud = asr_spec.engine == crate::asr_models::Engine::Api
                && matches!(
                    view.app_config.asr.api_protocol,
                    crate::config::AsrApiProtocol::Gemini
                        | crate::config::AsrApiProtocol::AudioChat
                );
            if asr_spec.engine != crate::asr_models::Engine::Api
                && crate::asr_models::ready(&view.app_config.asr, asr_spec)
            {
                crate::asr::prewarm(asr_spec, view.app_config.asr.clone());
            }
            let tr = &view.app_config.translate;
            if !inline_cloud && tr.enabled && tr.mode == crate::config::TranslationMode::Local {
                let tr_spec = crate::translate_model::selected(tr.local_model.as_deref());
                if crate::translate_model::ready(tr.local_model_dir.as_deref(), tr_spec) {
                    let path =
                        crate::translate_model::model_path(tr.local_model_dir.as_deref(), tr_spec);
                    crate::translator_local::prewarm(path);
                }
            }
        }
        cx.spawn(async move |this, cx| {
            loop {
                let fast = this
                    .read_with(cx, |view, _| {
                        view.phase == Phase::Running && !view.live_visible
                    })
                    .unwrap_or(false);
                cx.background_executor()
                    .timer(Duration::from_millis(if fast { 80 } else { 1000 }))
                    .await;
                if this
                    .update(cx, |view, cx| {
                        if view.meeting.running_since.is_some() && !view.live_visible {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        view
    }

    pub(crate) fn install_shell(
        &mut self,
        handle: crate::shell::ShellHandle,
        receiver: async_channel::Receiver<crate::shell::ShellCommand>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.shell = Some(handle);
        self.tray_available = true;
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(command) = receiver.recv().await {
                if this
                    .update_in(cx, |view, window, cx| {
                        view.shell_command(command, window, cx)
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn close_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tray_available {
            crate::app::set_visible(window, false);
        } else {
            self.shell_command(crate::shell::ShellCommand::Quit, window, cx);
        }
    }

    pub(crate) fn shell_command(
        &mut self,
        command: crate::shell::ShellCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::shell::ShellCommand;
        match command {
            ShellCommand::ToggleCapture if self.meeting.switching_history() => {}
            ShellCommand::ToggleCapture => match self.phase {
                Phase::Idle if !self.quitting => self.start(window, cx),
                Phase::Preparing
                | Phase::Running
                | Phase::Pausing
                | Phase::Paused
                | Phase::Resuming => self.stop(cx),
                Phase::Stopped if !self.quitting => {
                    self.start_next_session(Some(window), cx);
                }
                _ => {}
            },
            ShellCommand::TogglePause => self.toggle_pause(cx),
            ShellCommand::ToggleLive => self.toggle_live(window, cx),
            ShellCommand::ShowPanel => {
                if let Some(handle) = self.live {
                    let _ =
                        handle.update(cx, |_, window, _| crate::app::set_visible(window, false));
                }
                self.live_visible = false;
                crate::app::set_visible_id(self.panel_id, true);
            }
            ShellCommand::ToggleLock => {
                if self.live.is_none() {
                    self.app_config.live.locked = false;
                    self.toggle_live(window, cx);
                } else {
                    self.app_config.live.locked = !self.app_config.live.locked;
                    self.bump_live();
                    self.live_visible = true;
                    crate::app::set_minimized(window, true);
                    let locked = self.app_config.live.locked;
                    if let Some(handle) = self.live {
                        let _ = handle.update(cx, |_, window, _| {
                            crate::app::set_live_style(window, locked);
                            crate::app::set_visible(window, true);
                        });
                    }
                }
            }
            ShellCommand::Quit => {
                self.quitting = true;
                self.cancel_summary();
                self.cancel_retries();
                if let Some(handle) = &self.pipeline {
                    // Immediate cancellation on quit instead of waiting for in-flight HTTP timeouts.
                    handle.stop();
                    self.phase = Phase::Finishing;
                    self.status = "正在退出…".into();
                    self.bump_live();
                } else if self.meeting.history_operation != Some(HistoryOperation::Deleting) {
                    Self::finish_quit(cx);
                }
            }
        }
        cx.notify();
    }

    fn finish_quit(cx: &mut Context<Self>) {
        App::defer(cx, |cx| {
            cx.shutdown();
            cx.quit();
        });
    }

    fn toggle_live(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(handle) = self.live {
            self.live_visible = !self.live_visible;
            let visible = self.live_visible;
            crate::app::set_minimized(window, visible);
            let locked = self.app_config.live.locked;
            let _ = handle.update(cx, |_, window, _| {
                crate::app::set_live_style(window, locked);
                crate::app::set_visible(window, visible);
            });
            cx.notify();
            return;
        }
        let Some(display) = window.display(cx).or_else(|| cx.primary_display()) else {
            self.status = "无法打开 Live：未找到显示器".into();
            return;
        };
        let screen = display.bounds();
        let config = &self.app_config.live;
        let width = px(config.size[0].max(400.)).min(screen.size.width);
        let height = px(config.size[1].max(super::live::LIVE_MIN_HEIGHT)).min(screen.size.height);
        let [x, y] = config.position.unwrap_or([
            (screen.origin.x + (screen.size.width - width) / 2.).into(),
            (screen.origin.y + screen.size.height - height - px(48.)).into(),
        ]);
        let bounds = Bounds::new(
            point(
                px(x)
                    .max(screen.origin.x)
                    .min(screen.origin.x + screen.size.width - width),
                px(y)
                    .max(screen.origin.y)
                    .min(screen.origin.y + screen.size.height - height),
            ),
            size(width, height),
        );
        let overlay = cx.entity();
        let locked = config.locked;
        let snapshot = self.live_snapshot();
        let live_rev = self.live_revision;
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: None,
                focus: false,
                show: true,
                kind: WindowKind::PopUp,
                is_movable: true,
                is_resizable: true,
                is_minimizable: false,
                window_min_size: Some(size(px(400.), px(super::live::LIVE_MIN_HEIGHT))),
                display_id: Some(display.id()),
                window_background: WindowBackgroundAppearance::Transparent,
                ..Default::default()
            },
            move |window, cx| {
                window.defer(cx, move |window, _| {
                    crate::app::apply_window_style(window);
                    crate::app::set_live_style(window, locked);
                });
                let view = cx
                    .new(|cx| super::live::LiveView::new(overlay, snapshot, live_rev, window, cx));
                cx.new(|cx| gpui_component::Root::new(view, window, cx))
            },
        );
        match opened {
            Ok(handle) => {
                self.live = Some(handle);
                self.live_visible = true;
                crate::app::set_minimized(window, true);
            }
            Err(error) => self.status = format!("无法打开 Live：{error}").into(),
        }
    }

    pub(super) fn return_from_live(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.live {
            App::defer(cx, move |cx| {
                let _ = handle.update(cx, |_, window, _| crate::app::set_visible(window, false));
            });
        }
        self.live_visible = false;
        crate::app::set_visible_id(self.panel_id, true);
        cx.notify();
    }

    pub(super) fn live_bounds(&mut self, bounds: Bounds<Pixels>) {
        self.app_config.live.position = Some([bounds.origin.x.into(), bounds.origin.y.into()]);
        self.app_config.live.size = [bounds.size.width.into(), bounds.size.height.into()];
    }

    pub(super) fn live_closed(&mut self, cx: &mut Context<Self>) {
        self.live_visible = false;
        crate::app::set_visible_id(self.panel_id, true);
        cx.notify();
    }

    pub(super) fn settings_revision(&self) -> u64 {
        self.settings_revision
    }

    pub(super) fn live_revision(&self) -> u64 {
        self.live_revision
    }

    fn bump_live(&mut self) {
        self.live_revision = self.live_revision.wrapping_add(1);
    }

    fn bump_settings(&mut self) {
        self.settings_revision = self.settings_revision.wrapping_add(1);
        self.live_revision = self.live_revision.wrapping_add(1);
    }

    fn reset_preserving_scroll(&mut self) {
        let scroll_top = self.list.logical_scroll_top();
        if self.is_filtered() {
            self.rebuild_filter();
        } else {
            self.list.reset(self.list_item_count());
        }
        if self.follow && !self.is_filtered() {
            self.follow_latest();
        } else {
            self.list.scroll_to(scroll_top);
        }
    }

    fn default_phase_status(&self) -> &'static str {
        match self.phase {
            Phase::Idle => "准备就绪",
            Phase::Preparing => "正在准备识别模型…",
            Phase::Running => "正在记录",
            Phase::Pausing => "正在暂停…",
            Phase::Paused => "已暂停",
            Phase::Resuming => "正在继续…",
            Phase::Finishing => "正在结束，请稍候…",
            Phase::Stopped => "会话已停止",
        }
    }

    fn set_transient_status(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.status = text.into();
        self.status_generation = self.status_generation.wrapping_add(1);
        let generation = self.status_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(3)).await;
            let _ = this.update(cx, |view, cx| {
                if view.status_generation == generation {
                    view.status = view
                        .pipeline_error
                        .clone()
                        .unwrap_or_else(|| view.default_phase_status().into())
                        .into();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn show_translation(&self) -> bool {
        self.app_config.translate.enabled
            || self.pipeline.as_ref().map_or_else(
                || {
                    crate::asr_models::selected(self.app_config.asr.model.as_deref()).engine
                        == crate::asr_models::Engine::Api
                        && self.app_config.asr.api_protocol.translates_inline()
                },
                PipelineHandle::translates_inline,
            )
    }

    pub(super) fn live_snapshot(&self) -> super::live::LiveSnapshot {
        use super::live::LiveCaptureState;
        // Keep recent lines so a taller Live window can show more of them.
        let history: Vec<_> = self
            .meeting
            .order
            .iter()
            .rev()
            .take(super::live::LIVE_HISTORY_LIMIT)
            .rev()
            .filter_map(|&index| self.session.records.get(index).cloned())
            .collect();
        let capture = match self.phase {
            _ if self.meeting.switching_history() => LiveCaptureState::Busy,
            Phase::Idle | Phase::Stopped => LiveCaptureState::Stopped,
            Phase::Running => LiveCaptureState::Running,
            Phase::Paused => LiveCaptureState::Paused,
            Phase::Preparing | Phase::Pausing | Phase::Resuming | Phase::Finishing => {
                LiveCaptureState::Busy
            }
        };
        super::live::LiveSnapshot {
            config: self.config.clone(),
            translation_enabled: self.show_translation(),
            history,
            preview: self.preview.text.clone(),
            preview_translation: self.preview.translation.clone(),
            locked: self.app_config.live.locked,
            exclude_from_capture: self.app_config.live.exclude_from_capture,
            capture,
        }
    }

    pub(super) fn cycle_subtitle_mode(&mut self, cx: &mut Context<Self>) {
        let action = match self.config.mode {
            SubtitleMode::ChineseOnly => "mode-bi",
            SubtitleMode::Bilingual => "mode-original",
            SubtitleMode::OriginalOnly => "mode-zh",
        };
        if let Err(error) = self.apply_setting(action, cx) {
            self.status = format!("切换模式失败：{error}").into();
            cx.notify();
        }
    }

    pub(super) fn toggle_live_lock(&mut self, cx: &mut Context<Self>) {
        self.app_config.live.locked = !self.app_config.live.locked;
        let locked = self.app_config.live.locked;
        self.bump_live();
        if let Some(handle) = self.live {
            let _ = handle.update(cx, |_, window, _| {
                crate::app::set_live_style(window, locked);
            });
        }
        cx.notify();
    }

    pub(super) fn live_toggle_capture(&mut self, cx: &mut Context<Self>) {
        if self.meeting.switching_history() || self.quitting {
            return;
        }
        match self.phase {
            Phase::Running | Phase::Paused => self.toggle_pause(cx),
            Phase::Stopped => self.start_next_session(None, cx),
            Phase::Idle => self.start_capture(None, cx),
            _ => {}
        }
    }

    fn start_next_session(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        if self.phase != Phase::Stopped
            || !self.capture_inactive()
            || self.export_busy
            || self.meeting.switching_history()
            || self.quitting
        {
            return;
        }
        self.enqueue_meeting_save();
        self.reset_session(cx);
        self.start_capture(window, cx);
    }

    fn open_settings(&mut self, page: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.meeting.history_open = false;
        self.meeting.speakers_open = false;
        if let Some(settings) = self.settings_draft.take() {
            settings.update(cx, |view, cx| view.reopen(page, window, cx));
            self.settings = Some(settings);
            cx.notify();
            return;
        }
        let overlay = cx.entity().downgrade();
        let config = self.configuration();
        let rev = self.settings_revision;
        let page = page.to_owned();
        self.settings =
            Some(cx.new(|cx| {
                super::settings::SettingsView::new(overlay, page, config, rev, window, cx)
            }));
        cx.notify();
    }

    pub(crate) fn close_settings(&mut self, cx: &mut Context<Self>) {
        self.settings_draft = self.settings.take();
        cx.notify();
    }

    fn event(&mut self, event: SubtitleEvent, cx: &mut Context<Self>) {
        if self.active_session_id != Some(event.session_id()) {
            return;
        }
        if let SubtitleEvent::Translation { generation, .. }
        | SubtitleEvent::TranslationFinished { generation, .. } = &event
            && (!self.app_config.translate.enabled
                || self
                    .pipeline
                    .as_ref()
                    .is_none_or(|handle| handle.translation_generation() != *generation))
        {
            return;
        }
        let scroll_top = self.list.logical_scroll_top();
        let mut changed_raw = None;
        let mut should_save = false;
        match event {
            SubtitleEvent::Ready { .. } => {
                if self.phase == Phase::Preparing {
                    self.phase = Phase::Running;
                    if self.meeting.running_since.is_none() {
                        self.meeting.running_since = Some(std::time::Instant::now());
                    }
                    self.status = "正在记录".into();
                }
            }
            SubtitleEvent::Paused { .. } => {
                if self.phase == Phase::Pausing {
                    self.phase = Phase::Paused;
                    if let Some(since) = self.meeting.running_since.take() {
                        self.meeting.accumulated += since.elapsed();
                    }
                    self.status = "已暂停".into();
                }
            }
            SubtitleEvent::Resumed { .. } => {
                if self.phase == Phase::Resuming {
                    self.phase = Phase::Running;
                    if self.meeting.running_since.is_none() {
                        self.meeting.running_since = Some(std::time::Instant::now());
                    }
                    self.status = "正在记录".into();
                }
            }
            SubtitleEvent::Stopped { .. } => {
                self.pipeline.take();
                self.phase = Phase::Stopped;
                let source_err = self
                    .meeting
                    .source_status
                    .values()
                    .find(|v| status_is_error(v))
                    .cloned();
                self.status = self
                    .pipeline_error
                    .clone()
                    .or(source_err)
                    .unwrap_or_else(|| "会话已停止".into())
                    .into();
                self.preview = PreviewState::default();
                if let Some(since) = self.meeting.running_since.take() {
                    self.meeting.accumulated += since.elapsed();
                }
                self.meeting.source_status.clear();
                self.session.settle();
                should_save = !self.session.records.is_empty();
                if self.quitting {
                    Self::finish_quit(cx);
                }
                if self.is_filtered() {
                    self.rebuild_filter();
                } else {
                    self.list.reset(self.list_item_count());
                }
            }
            SubtitleEvent::Metadata {
                id,
                source,
                speaker,
                ..
            } => {
                if let Some(index) = self.session.set_metadata(id, source, speaker) {
                    changed_raw = Some(index);
                    should_save = true;
                } else {
                    self.meeting.pending.insert(id, (source, speaker));
                }
            }
            SubtitleEvent::SourceStatus { source, text, .. } => {
                self.meeting
                    .source_status
                    .insert(format!("{source:?}"), text);
            }
            SubtitleEvent::Status { text, .. } => self.status = text.into(),
            SubtitleEvent::Preview {
                id,
                text,
                translation,
                ..
            } => {
                let idle = self.preview.text.is_empty();
                if !self.preview.update_bilingual(id, text, translation) {
                    return;
                }
                // A preview takes over the emphasized line; re-measure the line
                // it replaced (only on the transition, not on every revision).
                if !self.is_filtered() {
                    if idle && !self.session.records.is_empty() {
                        let last = self.session.records.len() - 1;
                        self.list.splice(last..last + 1, 1);
                    }
                    let preview_slot = self.session.records.len();
                    self.list.splice(preview_slot..preview_slot + 1, 1);
                }
            }
            SubtitleEvent::SpeechEnded { id, .. } => {
                let had_preview = !self.preview.text.is_empty();
                if !self.preview.finish(id) {
                    return;
                }
                if !self.is_filtered() {
                    if had_preview
                        && self.preview.text.is_empty()
                        && !self.session.records.is_empty()
                    {
                        let last = self.session.records.len() - 1;
                        self.list.splice(last..last + 1, 1);
                    }
                    let preview_slot = self.session.records.len();
                    self.list.splice(preview_slot..preview_slot + 1, 1);
                }
            }
            SubtitleEvent::Segment {
                id,
                original,
                translation,
                start_seconds,
                end_seconds,
                translation_expected,
                truncated,
                ..
            } => {
                self.preview.finish(id);
                if let Some(raw_index) = self.session.push_segment(
                    id,
                    original,
                    start_seconds,
                    end_seconds,
                    translation.is_some()
                        || (translation_expected && self.app_config.translate.enabled),
                    truncated,
                ) {
                    if let Some(result) = translation {
                        let error = match result {
                            Ok(text) => {
                                self.session.translate(id, text);
                                None
                            }
                            Err(error) => Some(error),
                        };
                        self.session.finish_translation(id, error);
                    }
                    if let Some((source, speaker)) = self.meeting.pending.remove(&id) {
                        self.session.set_metadata(id, source, speaker);
                    }
                    if self.is_filtered() {
                        self.insert_record_order(raw_index);
                        self.rebuild_filter();
                    } else if self.insert_record_order(raw_index) {
                        if raw_index > 0 {
                            self.list.splice(raw_index - 1..raw_index, 1);
                        }
                        self.list.splice(raw_index..raw_index + 1, 2);
                    } else {
                        self.list.reset(self.list_item_count());
                    }
                    should_save = true;
                }
            }
            SubtitleEvent::Translation { id, text, .. } => {
                changed_raw = self.session.translate(id, text);
            }
            SubtitleEvent::TranslationFinished { id, error, .. } => {
                changed_raw = self.session.finish_translation(id, error);
                should_save = changed_raw.is_some();
            }
            SubtitleEvent::Error { text, .. } => {
                self.pipeline_error = Some(text.clone());
                self.status = text.into();
            }
        }
        if let Some(raw_index) = changed_raw {
            if self.is_filtered() {
                self.rebuild_filter();
            } else {
                let display_ix = self.display_index(raw_index);
                self.list.splice(display_ix..display_ix + 1, 1);
            }
        }
        if should_save {
            self.queue_meeting_save(cx);
        }
        if self.follow && !self.is_filtered() {
            self.follow_latest();
        } else {
            self.list.scroll_to(scroll_top);
        }
        self.bump_live();
        cx.notify();
    }

    fn follow_latest(&self) {
        if self.follow && !self.is_filtered() {
            self.list.scroll_to(ListOffset {
                item_ix: self.list_item_count(),
                offset_in_item: px(0.),
            });
        }
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_capture(Some(window), cx);
    }

    fn start_capture(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        if self.phase != Phase::Idle
            || self.pipeline.is_some()
            || self.meeting.switching_history()
            || self.quitting
        {
            return;
        }
        let c = &self.app_config;
        let asr_spec = crate::asr_models::selected(c.asr.model.as_deref());
        let cloud = asr_spec.engine == crate::asr_models::Engine::Api;
        let protocol = crate::config::AsrApiProtocol::detect(&c.asr.api_url, &c.asr.api_model);
        let inline_translation = cloud && protocol.translates_inline();
        let cloud_options: anyhow::Result<Option<CloudOptions>> = if cloud {
            (|| {
                use crate::config::AsrApiProtocol;
                let model = c.asr.api_model.trim();
                let endpoint = protocol.endpoint(&c.asr.api_url, model)?;
                let key = crate::config::credentials::read_asr_api_key()
                    .context("无法读取识别 API Key")?;
                let target = c.translate.target_language.clone();
                Ok(Some(match protocol {
                    AsrApiProtocol::Transcriptions => CloudOptions::Api {
                        endpoint,
                        key,
                        model: model.to_owned(),
                        stream: c.asr.api_stream,
                    },
                    AsrApiProtocol::AudioChat => CloudOptions::AntLing {
                        endpoint,
                        key,
                        model: model.to_owned(),
                        target,
                    },
                    AsrApiProtocol::Gemini => CloudOptions::Gemini {
                        endpoint,
                        key,
                        target,
                    },
                }))
            })()
        } else {
            Ok(None)
        };
        let cloud_options = match cloud_options {
            Ok(options) => options,
            Err(err) => {
                self.status = err.to_string().into();
                if let Some(window) = window {
                    self.open_settings("recognition", window, cx);
                } else {
                    self.return_from_live(cx);
                }
                cx.notify();
                return;
            }
        };
        if !crate::asr_models::ready(&c.asr, asr_spec) {
            self.status = if cloud {
                "请先下载语音分段模型（VAD）"
            } else {
                "请先下载识别模型"
            }
            .into();
            if let Some(window) = window {
                self.open_settings("recognition", window, cx);
            } else {
                self.return_from_live(cx);
            }
            cx.notify();
            return;
        }
        if !c.meeting.system_enabled && !c.meeting.microphone_enabled {
            if window.is_none() {
                self.app_config.meeting.system_enabled = true;
            } else {
                self.status = "请至少开启电脑声音或麦克风".into();
                cx.notify();
                return;
            }
        }
        let api_translate_incomplete = {
            let translate = &self.app_config.translate;
            !inline_translation
                && translate.enabled
                && translate.mode == crate::config::TranslationMode::Api
                && (translate.base_url.trim().is_empty() || translate.model.trim().is_empty())
        };
        if api_translate_incomplete {
            self.status = "请先配置翻译 API 服务与模型".into();
            if let Some(window) = window {
                self.open_settings("translation", window, cx);
            } else {
                self.return_from_live(cx);
            }
            cx.notify();
            return;
        }
        let local_translate_missing = {
            let translate = &self.app_config.translate;
            let spec = crate::translate_model::selected(translate.local_model.as_deref());
            !inline_translation
                && translate.enabled
                && translate.mode == crate::config::TranslationMode::Local
                && !crate::translate_model::ready(translate.local_model_dir.as_deref(), spec)
        };
        if local_translate_missing {
            self.status = "请先下载本地翻译模型".into();
            if let Some(window) = window {
                self.open_settings("translation", window, cx);
            } else {
                self.return_from_live(cx);
            }
            cx.notify();
            return;
        }
        let c = &self.app_config;
        let mut sources = Vec::new();
        if c.meeting.system_enabled {
            sources.push(crate::audio::CaptureSpec {
                source: crate::audio::AudioSource::System,
                device_id: c.meeting.system_device.clone(),
            });
        }
        if c.meeting.microphone_enabled {
            sources.push(crate::audio::CaptureSpec {
                source: crate::audio::AudioSource::Microphone,
                device_id: c.meeting.microphone_device.clone(),
            });
        }
        let speaker_ready = crate::speaker::ready();
        let options = PipelineOptions {
            sources,
            speaker_model: speaker_ready.then(crate::speaker::model_path),
            asr_config: c.asr.clone(),
            asr_model: asr_spec,
            cloud: cloud_options,
            asr_hotwords: c
                .translate
                .glossary
                .iter()
                .map(|entry| entry.source.trim().to_owned())
                .filter(|source| !source.is_empty())
                .take(50)
                .collect(),
            language: match c.asr.source_language {
                crate::config::SourceLanguage::Auto => None,
                crate::config::SourceLanguage::Korean => Some("ko".into()),
                crate::config::SourceLanguage::Japanese => Some("ja".into()),
                crate::config::SourceLanguage::English => Some("en".into()),
            },
            translate: if inline_translation {
                None
            } else {
                translation_runtime(&c.translate)
            },
        };
        self.pipeline_error = None;
        self.meeting.accumulated = Duration::ZERO;
        self.meeting.running_since = Some(std::time::Instant::now());
        self.phase = Phase::Preparing;
        self.start_generation += 1;
        self.status = "正在准备识别模型…".into();
        match pipeline::start(options, self.events_tx.clone()) {
            Ok(handle) => {
                self.active_session_id = Some(handle.session_id());
                self.pipeline = Some(handle);
            }
            Err(err) => {
                self.meeting.running_since = None;
                self.phase = Phase::Idle;
                self.status = format!("启动失败：{err}").into();
            }
        }
        self.bump_live();
        cx.notify();
    }

    pub(crate) fn download_models(
        &mut self,
        spec: &'static crate::asr_models::AsrModelSpec,
        cx: &mut Context<Self>,
    ) {
        if self.download_cancel.is_some() {
            self.status = "请先完成或取消当前下载".into();
            cx.notify();
            return;
        }
        self.app_config.asr.model = Some(spec.id.to_owned());
        if let Err(error) = self.app_config.save() {
            tracing::warn!("save selected ASR model: {error}");
        }
        let control = Arc::new(DownloadControl::new());
        let events = match crate::asr_models::start(&self.app_config.asr, spec, control.clone()) {
            Ok(events) => events,
            Err(err) => {
                self.status = format!("无法开始下载：{err}").into();
                cx.notify();
                return;
            }
        };
        self.download_cancel = Some((spec.id.to_owned(), Arc::clone(&control)));
        self.download_progress = None;
        self.status = "正在下载识别模型…".into();
        self.bump_settings();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let mut result = None;
            while let Ok(event) = events.recv().await {
                let (received, total, source, speed) = match event {
                    crate::asr_models::DownloadEvent::Progress {
                        received,
                        total,
                        source,
                        speed,
                    } => (received, total, source, speed),
                    crate::asr_models::DownloadEvent::Finished(finished) => {
                        result = Some(finished);
                        continue;
                    }
                };
                let keep = this
                    .update(cx, |view, cx| {
                        if !view.download_is_current(&control) {
                            return false;
                        }
                        if !control.is_cancelled() {
                            let status = DownloadStatus {
                                received,
                                total,
                                speed,
                                source,
                            };
                            view.download_progress = Some(status);
                            view.status = format!(
                                "下载识别模型 {}%（{:.0}/{:.0} MB）· {}{}",
                                status.percent(),
                                received as f64 / 1_000_000.0,
                                total as f64 / 1_000_000.0,
                                status.speed_label(),
                                status
                                    .source
                                    .map(|label| format!(" · {label}"))
                                    .unwrap_or_default()
                            )
                            .into();
                            view.bump_settings();
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    return;
                }
            }
            let _ = this.update(cx, |view, cx| {
                if !view.download_is_current(&control) {
                    return;
                }
                view.download_cancel = None;
                view.download_progress = None;
                view.status = match result {
                    Some(Ok(())) => "模型已就绪，可以开始识别".into(),
                    _ if control.is_cancelled() => {
                        "已取消下载，已完成部分会保留，可稍后继续".into()
                    }
                    Some(Err(error)) => format!("模型下载失败：{error}").into(),
                    None => "模型下载中断".into(),
                };
                view.bump_settings();
                cx.notify();
            });
        })
        .detach();
    }

    fn download_is_current(&self, control: &Arc<DownloadControl>) -> bool {
        self.download_cancel
            .as_ref()
            .is_some_and(|(_, current)| Arc::ptr_eq(current, control))
    }

    pub(crate) fn download_snapshot(&self) -> (Option<String>, Option<DownloadStatus>, bool) {
        (
            self.download_cancel.as_ref().map(|(id, _)| id.clone()),
            self.download_progress,
            self.download_cancel
                .as_ref()
                .is_some_and(|(_, control)| control.is_cancelled()),
        )
    }

    pub(crate) fn switch_download_source(&mut self, cx: &mut Context<Self>) {
        let Some((_, control)) = &self.download_cancel else {
            return;
        };
        if let Some(label) = control.cycle_source() {
            self.status = format!("正在切换到 {label}，已下载部分会保留…").into();
            self.bump_settings();
            cx.notify();
        }
    }

    pub(crate) fn cancel_download(&mut self, cx: &mut Context<Self>) {
        let Some((_, control)) = &self.download_cancel else {
            return;
        };
        control.cancel();
        self.download_progress = None;
        self.status = "正在取消下载…".into();
        self.bump_settings();
        cx.notify();
    }

    fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = &self.pipeline {
            match self.phase {
                Phase::Running => {
                    handle.pause();
                    self.phase = Phase::Pausing;
                    self.status = "正在暂停…".into();
                }
                Phase::Paused => {
                    handle.resume();
                    self.phase = Phase::Resuming;
                    self.status = "正在继续…".into();
                }
                _ => return,
            }
            self.bump_live();
            cx.notify();
        }
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = &self.pipeline {
            match self.phase {
                Phase::Preparing => handle.stop(),
                Phase::Running | Phase::Pausing | Phase::Paused | Phase::Resuming => {
                    handle.finish();
                }
                Phase::Finishing => {
                    // Second stop forces immediate pipeline cancellation (drops waiting HTTP).
                    handle.stop();
                }
                _ => return,
            }
            self.phase = Phase::Finishing;
            self.status = "正在结束，请稍候…".into();
            self.bump_live();
        }
        cx.notify();
    }

    fn new_session(&mut self, cx: &mut Context<Self>) {
        if self.phase != Phase::Stopped
            || !self.capture_inactive()
            || self.export_busy
            || self.meeting.switching_history()
            || self.quitting
        {
            return;
        }
        self.enqueue_meeting_save();
        self.reset_session(cx);
    }

    fn reset_session(&mut self, cx: &mut Context<Self>) {
        self.cancel_summary();
        self.cancel_retries();
        self.meeting.save_timer = None;
        self.meeting.document = crate::meeting::MeetingDocument::new();
        self.meeting.order.clear();
        self.meeting.raw_to_display.clear();
        self.meeting.filtered_order = None;
        self.meeting.search_query.clear();
        self.meeting.source_filter = None;
        self.meeting.editing_record = None;
        self.meeting.edit_original = None;
        self.meeting.edit_translation = None;
        self.meeting.pending.clear();
        self.meeting.notes_status.clear();
        self.meeting.source_status.clear();
        self.meeting.speakers_open = false;
        self.meeting.selected_record = None;
        self.meeting.selected_speaker = None;
        self.meeting.accumulated = Duration::ZERO;
        self.meeting.running_since = None;
        self.active_session_id = None;
        self.pipeline_error = None;
        self.session = Session::default();
        self.preview = PreviewState::default();
        self.summary.clear();
        self.exported_revision = None;
        self.phase = Phase::Idle;
        self.tab = Tab::Records;
        self.status_generation = self.status_generation.wrapping_add(1);
        self.status = "准备就绪".into();
        self.follow = true;
        self.list.reset(1);
        self.refresh_devices(cx);
        self.bump_live();
        cx.notify();
    }

    fn cancel_summary(&mut self) {
        if let Some(cancel) = self.summary_cancel.take() {
            cancel.store(true, Ordering::Release);
        }
        self.meeting.draft_notes.clear();
        self.summary_generation += 1;
    }

    fn export(&mut self, cx: &mut Context<Self>) {
        if self.export_busy || self.session.records.is_empty() {
            return;
        }
        let document = self.document_snapshot();
        let exported_summary = self.summary.clone();
        let summary_was_complete = self.summary_cancel.is_none();
        let revision = self.session.revision;
        let summary_generation = self.summary_generation;
        let session_id = self.active_session_id;
        let path = cx.prompt_for_new_path(
            &std::env::current_dir().unwrap_or_default(),
            Some("timf-meeting.md"),
        );
        self.export_busy = true;
        cx.spawn(async move |this, cx| {
            let result = match path.await {
                Ok(Ok(Some(path))) => Some(
                    cx.background_executor()
                        .spawn(async move {
                            let ext = path
                                .extension()
                                .and_then(|e| e.to_str())
                                .map(str::to_ascii_lowercase);
                            let (label, text) = match ext.as_deref() {
                                Some("srt") => ("SRT", document.export_srt()),
                                Some("vtt") => ("VTT", document.export_vtt()),
                                _ => ("Markdown", document.export_markdown()),
                            };
                            std::fs::write(path, text).map(|()| label)
                        })
                        .await,
                ),
                Ok(Ok(None)) => None,
                Ok(Err(error)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.export_busy = false;
                        view.status = format!("保存失败：{error}").into();
                        cx.notify();
                    });
                    return;
                }
                Err(_) => None,
            };
            let _ = this.update(cx, |view, cx| {
                view.export_busy = false;
                match result {
                    Some(Ok(label)) => {
                        if view.active_session_id == session_id
                            && view.session.revision == revision
                            && view.summary_generation == summary_generation
                            && summary_was_complete
                            && view.summary == exported_summary
                            && view.summary_cancel.is_none()
                        {
                            view.exported_revision = Some(revision);
                        }
                        view.set_transient_status(format!("已导出 {label}"), cx);
                    }
                    Some(Err(error)) => view.status = format!("保存失败：{error}").into(),
                    None => {}
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn configuration(&self) -> AppConfig {
        self.app_config.clone()
    }

    pub fn save_translation_config(
        &mut self,
        config: crate::config::TranslateConfig,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(config.glossary.len() <= 50, "术语表最多 50 条");
        for entry in &config.glossary {
            anyhow::ensure!(
                !entry.source.trim().is_empty() && !entry.target.trim().is_empty(),
                "术语表格式应为：原文=译文"
            );
        }
        if config.enabled {
            match config.mode {
                crate::config::TranslationMode::Api => {
                    anyhow::ensure!(!config.base_url.trim().is_empty(), "请填写服务 URL");
                    anyhow::ensure!(!config.model.trim().is_empty(), "请填写模型名称");
                }
                crate::config::TranslationMode::Local => {
                    let spec = crate::translate_model::selected(config.local_model.as_deref());
                    anyhow::ensure!(
                        crate::translate_model::ready(config.local_model_dir.as_deref(), spec),
                        "请先下载本地翻译模型"
                    );
                }
            }
        }
        let mut next = self.app_config.clone();
        next.translate = config;
        next.save()?;
        let runtime = translation_runtime(&next.translate);
        if let Some(handle) = &self.pipeline {
            let previous_generation = handle.translation_generation();
            if (self.phase != Phase::Finishing || runtime.is_none())
                && let Err(error) = handle.set_translation(runtime)
            {
                self.app_config.save()?;
                return Err(error);
            }
            if previous_generation != handle.translation_generation() {
                self.session.settle();
            }
        }
        self.app_config = next;
        self.reset_preserving_scroll();
        if self.phase == Phase::Finishing {
            self.set_transient_status("翻译设置已保存（将在下次开始生效）", cx);
        } else {
            self.set_transient_status("翻译设置已保存并生效", cx);
        }
        self.queue_meeting_save(cx);
        self.bump_settings();
        cx.notify();
        Ok(())
    }

    pub fn set_translation_enabled(
        &mut self,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let mut config = self.app_config.translate.clone();
        config.enabled = enabled;
        self.save_translation_config(config, cx)
    }

    pub fn set_asr_model(&mut self, id: &str, cx: &mut Context<Self>) -> anyhow::Result<()> {
        let spec = crate::asr_models::selected(Some(id));
        if self.app_config.asr.model.as_deref() == Some(spec.id) {
            return Ok(());
        }
        self.app_config.asr.model = Some(spec.id.to_owned());
        self.app_config.save()?;
        self.set_transient_status(
            format!("识别模型已切换为 {}（下次开始生效）", spec.label),
            cx,
        );
        self.bump_settings();
        cx.notify();
        Ok(())
    }

    pub fn save_asr_api_settings(
        &mut self,
        url: &str,
        model: &str,
        key: Option<&str>,
        stream: bool,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let protocol = crate::config::AsrApiProtocol::detect(url, model);
        protocol.endpoint(url, model)?;
        let mut next = self.app_config.clone();
        next.asr.api_protocol = protocol;
        next.asr.api_url = url.to_owned();
        next.asr.api_model = model.to_owned();
        next.asr.api_stream = stream;
        let previous_key = if let Some(key) = key {
            let previous = crate::config::credentials::read_asr_api_key()
                .ok()
                .flatten();
            crate::config::credentials::write_asr_api_key(key)?;
            Some(previous)
        } else {
            None
        };
        if let Err(error) = next.save() {
            if let Some(previous_key) = previous_key {
                crate::config::credentials::write_asr_api_key(
                    previous_key.as_deref().unwrap_or(""),
                )
                .with_context(|| {
                    format!("保存识别设置失败（{error}），且未能恢复之前的 API Key")
                })?;
            }
            return Err(error);
        }
        self.app_config = next;
        self.bump_settings();
        cx.notify();
        Ok(())
    }

    pub fn save_asr_paths(
        &mut self,
        model_dir: std::path::PathBuf,
        vad_model: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(self.download_cancel.is_none(), "请先取消或等待下载完成");
        anyhow::ensure!(!model_dir.as_os_str().is_empty(), "请填写识别模型目录");
        anyhow::ensure!(!vad_model.as_os_str().is_empty(), "请填写 VAD 文件路径");
        let directory = crate::models::resolve(&model_dir);
        let vad = crate::models::resolve(&vad_model);
        anyhow::ensure!(
            !directory.exists() || directory.is_dir(),
            "识别模型路径必须是目录"
        );
        anyhow::ensure!(!vad.exists() || vad.is_file(), "VAD 路径必须是文件");
        let mut next = self.app_config.clone();
        next.asr.model_dir = Some(model_dir);
        next.asr.vad_model = vad_model;
        next.save()?;
        self.app_config = next;
        self.set_transient_status("路径已保存，下次开始生效", cx);
        self.bump_settings();
        cx.notify();
        Ok(())
    }

    pub fn set_subtitle_color(&mut self, color: u32, cx: &mut Context<Self>) -> anyhow::Result<()> {
        let mut next = self.app_config.clone();
        next.subtitle.text_color = color;
        next.save()?;
        self.config.text_color = color;
        self.app_config = next;
        self.reset_preserving_scroll();
        self.bump_settings();
        cx.notify();
        Ok(())
    }

    pub fn apply_setting(&mut self, action: &str, cx: &mut Context<Self>) -> anyhow::Result<()> {
        use crate::config::SourceLanguage::*;
        let previous = self.app_config.clone();
        match action {
            "size-up" => self.config.font_size_px = (self.config.font_size_px + 2.).min(32.),
            "size-down" => self.config.font_size_px = (self.config.font_size_px - 2.).max(14.),
            "alpha-up" => {
                self.config.background_alpha = (self.config.background_alpha + 0.05).min(1.)
            }
            "alpha-down" => {
                self.config.background_alpha = (self.config.background_alpha - 0.05).max(0.45)
            }
            "mode" => {
                self.config.mode = match self.config.mode {
                    SubtitleMode::ChineseOnly => SubtitleMode::Bilingual,
                    SubtitleMode::Bilingual => SubtitleMode::OriginalOnly,
                    SubtitleMode::OriginalOnly => SubtitleMode::ChineseOnly,
                }
            }
            "mode-zh" => self.config.mode = SubtitleMode::ChineseOnly,
            "mode-bi" => self.config.mode = SubtitleMode::Bilingual,
            "mode-original" => self.config.mode = SubtitleMode::OriginalOnly,
            "language" => {
                self.app_config.asr.source_language = match self.app_config.asr.source_language {
                    Auto => Korean,
                    Korean => Japanese,
                    Japanese => English,
                    English => Auto,
                }
            }
            "lang-auto" | "lang-ko" | "lang-ja" | "lang-en" => {
                self.app_config.asr.source_language = match action {
                    "lang-ko" => Korean,
                    "lang-ja" => Japanese,
                    "lang-en" => English,
                    _ => Auto,
                }
            }
            "translation-toggle" => {
                return self.set_translation_enabled(!self.app_config.translate.enabled, cx);
            }
            "threads-2" | "threads-4" => {
                self.app_config.asr.num_threads = if action == "threads-4" { 4 } else { 2 }
            }
            "segment-3" | "segment-5" | "segment-8" => {
                self.app_config.asr.max_segment_seconds = match action {
                    "segment-3" => 3.0,
                    "segment-8" => 8.0,
                    _ => 5.0,
                }
            }
            "live-exclude-capture" => {
                self.app_config.live.exclude_from_capture =
                    !self.app_config.live.exclude_from_capture;
            }
            "toggle-check-updates" => {
                self.app_config.check_updates_on_start = !self.app_config.check_updates_on_start;
            }
            "theme-dark" | "theme-light" | "theme-system" => {
                let next = match action {
                    "theme-light" => crate::config::ThemePreference::Light,
                    "theme-system" => crate::config::ThemePreference::System,
                    _ => crate::config::ThemePreference::Dark,
                };
                self.app_config.theme = next;
                let appearance = cx.window_appearance();
                crate::ui::theme::apply(next, appearance, cx);
            }
            _ => {}
        }
        self.config.position = self.app_config.subtitle.position;
        self.config.panel_size = self.app_config.subtitle.panel_size;
        self.app_config.subtitle = self.config.clone();
        let result = self.app_config.save();
        if result.is_err() {
            self.config = previous.subtitle.clone();
            self.app_config = previous;
        }
        self.reset_preserving_scroll();
        self.bump_settings();
        cx.notify();
        result
    }

    fn record_row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(record) = self
            .active_order()
            .get(index)
            .and_then(|&i| self.session.records.get(i))
        else {
            if self.is_filtered() || self.preview.text.is_empty() {
                return div().into_any_element();
            }
            let translation = &self.preview.translation;
            let show_translation = self.show_translation()
                && !translation.is_empty()
                && self.config.mode != SubtitleMode::OriginalOnly;
            let show_original = !show_translation || self.config.mode != SubtitleMode::ChineseOnly;
            let preview_line = |text: &str| {
                div()
                    .text_size(px(14.))
                    .line_height(px(22.))
                    .font_family(font_for(text))
                    .text_color(rgba((self.config.text_color << 8) | 0xB4))
                    .child(text.to_owned())
            };
            return div()
                .w_full()
                .flex()
                .gap(px(14.))
                .px(px(20.))
                .py(px(11.))
                .bg(rgba(crate::ui::theme::palette().row_active))
                .child(div().w(px(48.)).flex_shrink_0())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .when(show_original, |row| {
                            row.child(preview_line(&self.preview.text))
                        })
                        .when(show_translation, |row| row.child(preview_line(translation))),
                )
                .into_any_element();
        };
        let is_current = !self.is_filtered()
            && self.preview.text.is_empty()
            && index + 1 == self.session.records.len();
        let speaker = self.speaker_label(record.speaker);
        let record_id = record.id;
        let translation_enabled = self.show_translation();
        let translation = if translation_enabled {
            record.translation.clone()
        } else {
            String::new()
        };
        let show_original =
            translation.is_empty() || !matches!(self.config.mode, SubtitleMode::ChineseOnly);
        let render_translation =
            !translation.is_empty() && !matches!(self.config.mode, SubtitleMode::OriginalOnly);
        let allow_status =
            translation_enabled && !matches!(self.config.mode, SubtitleMode::OriginalOnly);
        let status = match &record.state {
            _ if !allow_status => None,
            TranslationState::Pending => Some(("翻译中…", None, false)),
            TranslationState::Failed(err) => Some(("翻译失败", Some(err.clone()), true)),
            TranslationState::Cancelled => Some(("翻译已取消", None, true)),
            TranslationState::NotRequested if translation.is_empty() => {
                Some(("未翻译", None, true))
            }
            _ => None,
        };
        let is_editing = self.meeting.editing_record == Some(record_id);

        let mut body = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(11.))
                    .text_color(rgb(crate::ui::theme::palette().muted))
                    .child(record.source.label().to_owned())
                    .child(
                        div()
                            .id(("row-speaker", index))
                            .cursor_pointer()
                            .rounded(px(3.))
                            .px(px(3.))
                            .text_color(rgb(crate::ui::theme::palette().muted))
                            .hover(|s| {
                                s.text_color(rgb(crate::ui::theme::palette().text))
                                    .bg(rgba(crate::ui::theme::palette().hover))
                            })
                            .tooltip(|window, cx| {
                                gpui_component::tooltip::Tooltip::new("指定这一行的说话人")
                                    .build(window, cx)
                            })
                            .child(speaker)
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.meeting.selected_record = Some(record_id);
                                view.open_speakers(window, cx);
                            })),
                    )
                    .child(div().flex_1())
                    .when(!is_editing, |row| {
                        row.child(
                            div()
                                .id(("row-edit", index))
                                .cursor_pointer()
                                .rounded(px(3.))
                                .px(px(4.))
                                .text_size(px(11.))
                                .text_color(rgb(crate::ui::theme::palette().muted))
                                .hover(|s| {
                                    s.text_color(rgb(crate::ui::theme::palette().text))
                                        .bg(rgba(crate::ui::theme::palette().hover))
                                })
                                .child("编辑")
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.begin_edit_record(record_id, window, cx);
                                })),
                        )
                    }),
            );
        if is_editing
            && let (Some(orig_input), Some(trans_input)) = (
                self.meeting.edit_original.as_ref(),
                self.meeting.edit_translation.as_ref(),
            )
        {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .pt(px(2.))
                    .child(Input::new(orig_input).bg(rgb(crate::ui::theme::palette().input_bg)))
                    .child(Input::new(trans_input).bg(rgb(crate::ui::theme::palette().input_bg)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .id(("row-edit-save", index))
                                    .cursor_pointer()
                                    .px(px(10.))
                                    .py(px(3.))
                                    .rounded(px(4.))
                                    .bg(rgb(ACCENT))
                                    .hover(|s| s.bg(rgb(ACCENT_HOVER)))
                                    .text_size(px(11.5))
                                    .text_color(rgb(ON_ACCENT))
                                    .child("保存")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.commit_edit_record(cx);
                                    })),
                            )
                            .child(
                                div()
                                    .id(("row-edit-cancel", index))
                                    .cursor_pointer()
                                    .px(px(10.))
                                    .py(px(3.))
                                    .rounded(px(4.))
                                    .bg(rgba(crate::ui::theme::palette().hover))
                                    .hover(|s| s.bg(rgba(crate::ui::theme::palette().hover_strong)))
                                    .text_size(px(11.5))
                                    .text_color(rgb(crate::ui::theme::palette().text))
                                    .child("取消")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.cancel_edit_record(cx);
                                    })),
                            ),
                    ),
            );
        } else {
            if show_original {
                body = body.child(
                    div()
                        .font_family(font_for(&record.original))
                        .text_size(px(13.5))
                        .line_height(px(21.))
                        .text_color(if translation.is_empty() {
                            rgb(crate::ui::theme::palette().text)
                        } else {
                            rgba(crate::ui::theme::palette().text_secondary)
                        })
                        .child(if record.truncated {
                            format!("{} …", record.original)
                        } else {
                            record.original.clone()
                        }),
                );
            }
            if render_translation {
                body = body.child(
                    div()
                        .text_size(px(14.5))
                        .line_height(px(23.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(crate::ui::theme::palette().text))
                        .child(translation),
                );
            }
            if let Some((label, fail_reason, can_retry)) = status {
                let mut status_row = div().flex().items_center().gap(px(8.));
                let mut node = div()
                    .id(("row-trans-status", index))
                    .text_size(px(11.))
                    .text_color(rgb(if fail_reason.is_some() {
                        crate::ui::theme::palette().error
                    } else {
                        crate::ui::theme::palette().muted
                    }))
                    .child(label);
                if let Some(reason) = fail_reason {
                    node = node.tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(reason.clone()).build(window, cx)
                    });
                }
                status_row = status_row.child(node);
                if can_retry {
                    status_row = status_row.child(
                        div()
                            .id(("row-trans-retry", index))
                            .cursor_pointer()
                            .rounded(px(3.))
                            .px(px(5.))
                            .py(px(1.))
                            .text_size(px(11.))
                            .text_color(rgb(crate::ui::theme::palette().text))
                            .bg(rgba(crate::ui::theme::palette().hover))
                            .hover(|s| s.bg(rgba(crate::ui::theme::palette().hover_strong)))
                            .child("重试翻译")
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.retry_record_translation(record_id, cx);
                            })),
                    );
                }
                body = body.child(status_row);
            }
        }

        div()
            .w_full()
            .flex()
            .items_start()
            .gap(px(14.))
            .px(px(20.))
            .py(px(11.))
            .when(is_current, |d| {
                d.bg(rgba(crate::ui::theme::palette().row_active))
            })
            .child(
                div()
                    .w(px(48.))
                    .flex_shrink_0()
                    .pt(px(2.))
                    .text_size(px(10.5))
                    .text_color(rgb(crate::ui::theme::palette().muted))
                    .child(super::session::timestamp(record.start_seconds)),
            )
            .child(body)
            .into_any_element()
    }
}

/// Builds the translator for either backend. Local mode requires the model
/// file to be present and verified by size.
fn translation_runtime(config: &crate::config::TranslateConfig) -> Option<TranslatorConfig> {
    if !config.enabled {
        return None;
    }
    match config.mode {
        crate::config::TranslationMode::Api => (!config.base_url.trim().is_empty()
            && !config.model.trim().is_empty())
        .then(|| TranslatorConfig::from(config)),
        crate::config::TranslationMode::Local => {
            let spec = crate::translate_model::selected(config.local_model.as_deref());
            crate::translate_model::ready(config.local_model_dir.as_deref(), spec)
                .then(|| TranslatorConfig::from(config))
        }
    }
}

fn focus_ring(style: StyleRefinement) -> StyleRefinement {
    style.shadow(vec![BoxShadow {
        color: rgb(ACCENT).into(),
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(2.),
    }])
}

fn icon_action(
    id: impl Into<ElementId>,
    icon: &'static str,
    primary: bool,
    tooltip: &'static str,
) -> Stateful<Div> {
    let stop = icon == "icons/stop.svg";
    let color = if stop {
        0xFFFFFF
    } else if primary {
        ON_ACCENT
    } else {
        crate::ui::theme::palette().muted
    };
    div()
        .id(id)
        .tab_stop(true)
        .focusable()
        .focus(focus_ring)
        .size(px(32.))
        .rounded(px(8.))
        .flex()
        .items_center()
        .justify_center()
        .bg(if stop {
            rgb(STOP)
        } else if primary {
            rgb(ACCENT)
        } else {
            rgba(0x00000000)
        })
        .hover(move |style| {
            if stop {
                style.bg(rgb(0xB91C1C))
            } else if primary {
                style.bg(rgb(ACCENT_HOVER))
            } else {
                style.bg(rgba(crate::ui::theme::palette().hover))
            }
        })
        .active(|style| style.opacity(0.72))
        .cursor_pointer()
        .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(tooltip).build(window, cx))
        .child(svg().path(icon).size(px(16.)).text_color(rgb(color)))
}

fn icon_toggle(
    id: impl Into<ElementId>,
    icon: &'static str,
    selected: bool,
    tooltip: &'static str,
) -> Stateful<Div> {
    let color = if selected {
        crate::ui::theme::palette().text
    } else {
        crate::ui::theme::palette().muted
    };
    div()
        .id(id)
        .tab_stop(true)
        .focusable()
        .focus(focus_ring)
        .size(px(32.))
        .rounded(px(8.))
        .flex()
        .items_center()
        .justify_center()
        .bg(if selected {
            rgba(crate::ui::theme::palette().chip_active)
        } else {
            rgba(0x00000000)
        })
        .hover(|style| {
            style
                .bg(rgba(crate::ui::theme::palette().hover))
                .text_color(rgb(crate::ui::theme::palette().text))
        })
        .active(|style| style.opacity(0.72))
        .cursor_pointer()
        .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(tooltip).build(window, cx))
        .child(svg().path(icon).size(px(16.)).text_color(rgb(color)))
}

fn icon_tab(
    id: impl Into<ElementId>,
    icon: &'static str,
    label: impl Into<SharedString>,
    selected: bool,
    tooltip: &'static str,
) -> Stateful<Div> {
    let label = label.into();
    let has_label = !label.is_empty();
    div()
        .id(id)
        .tab_stop(true)
        .focusable()
        .focus(focus_ring)
        .h(px(32.))
        .px(px(8.))
        .rounded(px(7.))
        .flex()
        .items_center()
        .justify_center()
        .gap_1()
        .text_size(px(11.))
        .text_color(rgb(if selected {
            crate::ui::theme::palette().text
        } else {
            crate::ui::theme::palette().muted
        }))
        .bg(if selected {
            rgba(crate::ui::theme::palette().chip_active)
        } else {
            rgba(0x00000000)
        })
        .hover(|style| {
            style
                .bg(rgba(crate::ui::theme::palette().hover))
                .text_color(rgb(crate::ui::theme::palette().text))
        })
        .active(|style| style.opacity(0.72))
        .cursor_pointer()
        .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(tooltip).build(window, cx))
        .child(svg().path(icon).size(px(16.)).text_color(rgb(if selected {
            crate::ui::theme::palette().text
        } else {
            crate::ui::theme::palette().muted
        })))
        .when(has_label, |tab| tab.child(label))
}

pub(super) fn font_for(text: &str) -> &'static str {
    let mut hangul = false;
    let mut kana = false;
    let mut cjk = false;
    for ch in text.chars() {
        match ch as u32 {
            0xAC00..=0xD7A3 | 0x1100..=0x11FF => hangul = true,
            0x3040..=0x30FF | 0x31F0..=0x31FF => kana = true,
            0x4E00..=0x9FFF | 0x3400..=0x4DBF => cjk = true,
            _ => {}
        }
    }
    if hangul {
        "Malgun Gothic"
    } else if kana {
        "Yu Gothic UI"
    } else if cjk {
        "Microsoft YaHei UI"
    } else {
        "Segoe UI"
    }
}

#[cfg(test)]
mod tests {
    use super::icon_action;
    use gpui::{Animation, AnimationExt, ElementId, Styled};
    use std::time::Duration;

    #[test]
    fn capture_controls_construct_without_duplicate_hover_styles() {
        let _ = icon_action("stop-capture", "icons/stop.svg", false, "停止识别").with_animation(
            ElementId::Name("capture-dock-test".into()),
            Animation::new(Duration::from_millis(180)).with_easing(|t| 1.0 - (1.0 - t).powi(4)),
            |element, delta| element.opacity(delta),
        );
        let _ = icon_action("summarize", "icons/summary.svg", true, "生成总结");
        let _ = icon_action("copy", "icons/copy.svg", false, "复制记录");
    }
}
