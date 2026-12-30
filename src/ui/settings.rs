use super::overlay::OverlayView;
use crate::config::{TranslateConfig, TranslationMode};
use crate::ui::theme;
use gpui::{prelude::*, *};
use gpui_component::input::{Input, InputEvent, InputState};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

const INSET: f32 = 16.;
const GROUP_GAP: f32 = 16.;
const CONTROL_GAP: f32 = 8.;
const ACCENT: u32 = 0x1D4ED8;
const ACCENT_HOVER: u32 = 0x1E40AF;
const ON_ACCENT: u32 = 0xFFFFFF;

fn focus_ring(style: StyleRefinement) -> StyleRefinement {
    style.shadow(vec![BoxShadow {
        color: rgb(ACCENT).into(),
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(2.),
    }])
}

fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(4)
}

pub(crate) struct SettingsView {
    overlay: WeakEntity<OverlayView>,
    page: String,
    focus: FocusHandle,
    url: Entity<InputState>,
    key: Entity<InputState>,
    asr_api_url: Entity<InputState>,
    asr_api_key: Entity<InputState>,
    asr_api_key_loaded: bool,
    asr_api_key_initial: String,
    asr_api_model: Entity<InputState>,
    asr_api_stream: bool,
    model: Entity<InputState>,
    local_path: Entity<InputState>,
    glossary: Entity<InputState>,
    color_code: Entity<InputState>,
    color_picker_busy: bool,
    draft: TranslateConfig,
    models: Vec<String>,
    model_menu_open: bool,
    models_source: Option<(String, Option<String>)>,
    busy: bool,
    message: String,
    translation_message: String,
    local_download: Option<(String, Arc<crate::download::DownloadControl>)>,
    local_progress: Option<crate::download::DownloadStatus>,
    asr_advanced_open: bool,
    translate_advanced_open: bool,
    observed_revision: u64,
    color_debounce_gen: u64,
    update_busy: bool,
    update_status: String,
    update_url: Option<String>,
}

fn normalize_settings_page(page: &str) -> String {
    match page {
        "recognition" | "translation" | "style" | "about" => page.to_owned(),
        _ => "style".to_owned(),
    }
}

impl SettingsView {
    pub(crate) fn new(
        overlay: WeakEntity<OverlayView>,
        page: String,
        config: crate::config::AppConfig,
        observed_revision: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let color_code = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(format!("#{:06X}", config.subtitle.text_color))
        });
        cx.subscribe_in(&color_code, window, |view, input, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                view.color_debounce_gen += 1;
                let value = input.read(cx).value();
                let hex = value.trim().trim_start_matches('#');
                if hex.len() == 6
                    && hex.bytes().all(|ch| ch.is_ascii_hexdigit())
                    && let Ok(color) = u32::from_str_radix(hex, 16)
                {
                    let generation = view.color_debounce_gen;
                    cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(350))
                            .await;
                        let _ = this.update(cx, |view, cx| {
                            if view.color_debounce_gen == generation {
                                view.save_color(color, cx);
                            }
                        });
                    })
                    .detach();
                }
            }
        })
        .detach();
        let asr_api_url = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://api.example.com/v1")
                .default_value(config.asr.api_url)
        });
        let (asr_api_key_loaded, asr_api_key_initial, initial_message) =
            match crate::config::credentials::read_asr_api_key() {
                Ok(key) => (true, key.unwrap_or_default(), String::new()),
                Err(error) => {
                    tracing::warn!("could not read ASR API key: {error:#}");
                    (
                        false,
                        String::new(),
                        "未能读取已保存的识别 API Key；不修改密钥框将保留原密钥".into(),
                    )
                }
            };
        let asr_api_key = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(if asr_api_key_loaded {
                    "服务无需鉴权时可留空"
                } else {
                    "未能读取原密钥，留空将保留原值"
                })
                .default_value(asr_api_key_initial.clone())
        });
        let asr_api_model =
            cx.new(|cx| InputState::new(window, cx).default_value(config.asr.api_model));
        let asr_api_stream = config.asr.api_stream;
        let draft = config.translate;
        let local_path = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("默认 %APPDATA%\\timf\\models\\translate")
                .default_value(
                    draft
                        .local_model_dir
                        .as_ref()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                )
        });
        let glossary_text = crate::config::GlossaryEntry::to_lines(&draft.glossary);
        let glossary = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .placeholder("每行一条：原文=译文")
                .default_value(glossary_text)
        });
        let url = cx.new(|cx| InputState::new(window, cx).default_value(draft.base_url.clone()));
        let key = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .default_value(draft.api_key.clone().unwrap_or_default())
        });
        let model = cx.new(|cx| InputState::new(window, cx).default_value(draft.model.clone()));
        let focus = cx.focus_handle();
        focus.focus(window);
        let observed = overlay.clone();
        if let Some(entity) = observed.upgrade() {
            cx.observe(&entity, |view: &mut Self, entity, cx| {
                let rev = entity.read(cx).settings_revision();
                if view.observed_revision != rev {
                    view.observed_revision = rev;
                    cx.notify();
                }
            })
            .detach();
        }
        Self {
            overlay,
            page: normalize_settings_page(&page),
            focus,
            url,
            key,
            asr_api_url,
            asr_api_key,
            asr_api_key_loaded,
            asr_api_key_initial,
            asr_api_model,
            asr_api_stream,
            model,
            local_path,
            glossary,
            color_code,
            color_picker_busy: false,
            draft,
            models: Vec::new(),
            model_menu_open: false,
            models_source: None,
            busy: false,
            message: initial_message,
            translation_message: String::new(),
            local_download: None,
            local_progress: None,
            asr_advanced_open: false,
            translate_advanced_open: false,
            observed_revision,
            color_debounce_gen: 0,
            update_busy: false,
            update_status: String::new(),
            update_url: None,
        }
    }

    pub(crate) fn reopen(&mut self, page: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.page = normalize_settings_page(page);
        self.message.clear();
        self.translation_message.clear();
        self.model_menu_open = false;
        self.focus.focus(window);
        cx.notify();
    }

    fn save_asr_api(&mut self, cx: &mut Context<Self>) {
        let url = self.asr_api_url.read(cx).value().trim().to_owned();
        let model = self.asr_api_model.read(cx).value().trim().to_owned();
        let raw_key = self.asr_api_key.read(cx).value().to_string();
        let key_update = if !self.asr_api_key_loaded && raw_key == self.asr_api_key_initial {
            None
        } else {
            Some(raw_key)
        };
        let stream = self.asr_api_stream;
        let overlay = self.overlay.clone();
        let settings = cx.entity().downgrade();
        cx.defer(move |cx| {
            let result = overlay.update(cx, |view, cx| {
                view.save_asr_api_settings(&url, &model, key_update.as_deref(), stream, cx)
            });
            let _ = settings.update(cx, |view, cx| {
                match result {
                    Ok(Ok(())) => {
                        if let Some(saved) = key_update {
                            view.asr_api_key_loaded = true;
                            view.asr_api_key_initial = saved;
                        }
                        view.message = "已保存识别 API 设置，下次开始生效".into();
                    }
                    Ok(Err(err)) => view.message = format!("保存失败：{err}"),
                    Err(err) => view.message = format!("保存失败：{err}"),
                }
                cx.notify();
            });
        });
    }

    fn toggle_translation(&mut self, cx: &mut Context<Self>) {
        let enabled = !self.draft.enabled;
        let overlay = self.overlay.clone();
        let settings = cx.entity().downgrade();
        cx.defer(move |cx| {
            let result = overlay.update(cx, |view, cx| view.set_translation_enabled(enabled, cx));
            let _ = settings.update(cx, |view, cx| {
                match result {
                    Ok(Ok(())) => {
                        view.draft.enabled = enabled;
                        view.message = if enabled {
                            "翻译已开启"
                        } else {
                            "翻译已关闭"
                        }
                        .into();
                    }
                    Ok(Err(error)) => view.message = format!("保存失败：{error}"),
                    Err(error) => view.message = format!("保存失败：{error}"),
                }
                cx.notify();
            });
        });
    }

    fn close(&self, cx: &mut Context<Self>) {
        let overlay = self.overlay.clone();
        cx.defer(move |cx| {
            let _ = overlay.update(cx, |view, cx| view.close_settings(cx));
        });
    }

    fn navigate(&mut self, page: &str, cx: &mut Context<Self>) {
        if self.page == page {
            return;
        }
        self.page = page.into();
        self.message.clear();
        self.translation_message.clear();
        self.model_menu_open = false;
        cx.notify();
    }

    fn segment(
        &self,
        id: &'static str,
        label: impl Into<SharedString>,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(id)
            .flex_1()
            .min_w(px(56.))
            .h(px(28.))
            .px(px(8.))
            .rounded(px(5.))
            .flex()
            .items_center()
            .justify_center()
            .whitespace_nowrap()
            .bg(if selected {
                rgb(ACCENT)
            } else {
                rgba(0x00000000)
            })
            .text_color(if selected {
                rgb(ON_ACCENT)
            } else {
                rgb(theme::palette().muted)
            })
            .hover(move |s| {
                s.bg(if selected {
                    rgb(ACCENT_HOVER)
                } else {
                    rgba(theme::palette().hover)
                })
            })
            .cursor_pointer()
            .tab_stop(true)
            .focusable()
            .focus(focus_ring)
            .child(label.into())
            .on_click(cx.listener(move |view, _, _, cx| view.apply_setting(id, cx)))
    }

    fn mode_segment(
        &self,
        id: &'static str,
        label: &'static str,
        mode: TranslationMode,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(id)
            .flex_1()
            .min_w(px(56.))
            .h(px(28.))
            .px(px(8.))
            .rounded(px(5.))
            .flex()
            .items_center()
            .justify_center()
            .whitespace_nowrap()
            .bg(if selected {
                rgb(ACCENT)
            } else {
                rgba(0x00000000)
            })
            .text_color(if selected {
                rgb(ON_ACCENT)
            } else {
                rgb(theme::palette().muted)
            })
            .hover(move |s| {
                s.bg(if selected {
                    rgb(ACCENT_HOVER)
                } else {
                    rgba(theme::palette().hover)
                })
            })
            .cursor_pointer()
            .tab_stop(true)
            .focusable()
            .focus(focus_ring)
            .child(label)
            .on_click(cx.listener(move |view, _, _, cx| {
                if view.draft.mode != mode {
                    view.draft.mode = mode;
                    view.message.clear();
                    view.translation_message.clear();
                    view.model_menu_open = false;
                    let can_auto_save = mode == TranslationMode::Local
                        || (!view.url.read(cx).value().trim().is_empty()
                            && !view.model.read(cx).value().trim().is_empty());
                    if can_auto_save {
                        view.save_translation_draft(None, cx);
                    } else {
                        cx.notify();
                    }
                }
            }))
    }

    fn mode_segmented(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap(px(CONTROL_GAP))
            .child(section("方式"))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .p_1()
                    .rounded(px(7.))
                    .bg(rgba(theme::palette().chip))
                    .items_center()
                    .child(self.mode_segment(
                        "api",
                        "API",
                        TranslationMode::Api,
                        self.draft.mode == TranslationMode::Api,
                        cx,
                    ))
                    .child(self.mode_segment(
                        "local",
                        "本地模型",
                        TranslationMode::Local,
                        self.draft.mode == TranslationMode::Local,
                        cx,
                    )),
            )
    }

    fn segmented(
        &self,
        label: &'static str,
        options: Vec<(&'static str, &'static str, bool)>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut group = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_wrap()
            .gap_1()
            .p_1()
            .rounded(px(7.))
            .bg(rgba(theme::palette().chip))
            .items_center();
        for (id, text, selected) in options {
            group = group.child(self.segment(id, text, selected, cx));
        }
        div()
            .flex()
            .flex_col()
            .gap(px(CONTROL_GAP))
            .child(section(label))
            .child(group)
    }

    fn stepper(
        &self,
        title: &'static str,
        value: impl Into<SharedString>,
        down: &'static str,
        up: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let button = |id: &'static str, text: &'static str| {
            div()
                .id(id)
                .size(px(28.))
                .flex_shrink_0()
                .rounded(px(5.))
                .border_1()
                .border_color(rgb(theme::palette().border))
                .bg(rgba(theme::palette().card_bg))
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgb(theme::palette().muted))
                .hover(|s| {
                    s.bg(rgba(theme::palette().hover))
                        .text_color(rgb(theme::palette().text))
                })
                .cursor_pointer()
                .tab_stop(true)
                .focusable()
                .focus(focus_ring)
                .child(text)
                .on_click(cx.listener(move |view, _, _, cx| view.apply_setting(id, cx)))
        };
        div()
            .min_h(px(40.))
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(80.))
                    .text_color(rgb(theme::palette().text))
                    .child(title),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(button(down, "−"))
                    .child(
                        div()
                            .min_w(px(48.))
                            .text_center()
                            .text_size(px(12.))
                            .text_color(rgb(theme::palette().muted))
                            .child(value.into()),
                    )
                    .child(button(up, "+")),
            )
    }

    fn apply_setting(&mut self, id: &'static str, cx: &mut Context<Self>) {
        if matches!(id, "asr-api-json" | "asr-api-sse") {
            self.asr_api_stream = id == "asr-api-sse";
            self.message.clear();
            cx.notify();
            return;
        }
        let overlay = self.overlay.clone();
        let settings = cx.entity().downgrade();
        cx.defer(move |cx| {
            let result = overlay.update(cx, |view, cx| view.apply_setting(id, cx));
            let _ = settings.update(cx, |view, cx| {
                view.message = match result {
                    Ok(Ok(())) => String::new(),
                    Ok(Err(error)) => format!("保存失败：{error}"),
                    Err(error) => format!("保存失败：{error}"),
                };
                cx.notify();
            });
        });
    }

    fn save_color(&mut self, color: u32, cx: &mut Context<Self>) {
        let overlay = self.overlay.clone();
        let settings = cx.entity().downgrade();
        cx.defer(move |cx| {
            let result = overlay.update(cx, |view, cx| view.set_subtitle_color(color, cx));
            let _ = settings.update(cx, |view, cx| {
                view.message = match result {
                    Ok(Ok(())) => String::new(),
                    Ok(Err(error)) => format!("保存失败：{error}"),
                    Err(error) => format!("保存失败：{error}"),
                };
                cx.notify();
            });
        });
    }

    fn color_choices(
        &self,
        config: &crate::config::AppConfig,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap(px(CONTROL_GAP))
            .child(section("文字颜色"))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(12.))
                    .child(
                        div()
                            .id("custom-subtitle-color")
                            .size(px(28.))
                            .flex_shrink_0()
                            .rounded(px(14.))
                            .border_2()
                            .border_color(rgb(theme::palette().border))
                            .bg(rgb(config.subtitle.text_color))
                            .cursor_pointer()
                            .tab_stop(true)
                            .focusable()
                            .focus(focus_ring)
                            .tooltip(|window, cx| {
                                gpui_component::tooltip::Tooltip::new("自定义颜色")
                                    .build(window, cx)
                            })
                            .on_click(cx.listener(|view, _, window, cx| {
                                if view.color_picker_busy {
                                    return;
                                }
                                let current = view
                                    .overlay
                                    .read_with(cx, |overlay, _| {
                                        overlay.configuration().subtitle.text_color
                                    })
                                    .unwrap_or(theme::palette().text);
                                let owner_id = crate::app::window_id(window);
                                let window = window.window_handle();
                                view.color_picker_busy = true;
                                cx.spawn(async move |this, cx| {
                                    // Keep the modal message loop outside all GPUI updates.
                                    let color =
                                        crate::app::choose_subtitle_color(owner_id, current);
                                    let _ = window.update(cx, |_, window, cx| {
                                        let _ = this.update(cx, |view, cx| {
                                            view.color_picker_busy = false;
                                            if let Some(color) = color {
                                                view.color_code.update(cx, |input, cx| {
                                                    input.set_value(
                                                        format!("#{color:06X}"),
                                                        window,
                                                        cx,
                                                    )
                                                });
                                            }
                                        });
                                    });
                                })
                                .detach();
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(108.))
                            .max_w(px(160.))
                            .child(Input::new(&self.color_code).bg(rgb(theme::palette().input_bg))),
                    ),
            )
    }

    fn preview(&self, config: &crate::config::AppConfig, height: f32) -> impl IntoElement {
        use crate::config::SubtitleMode;
        let alpha = (config.subtitle.background_alpha.clamp(0.0, 1.0) * 255.0) as u32;
        let mut block = div()
            .w_full()
            .rounded(px(9.))
            .bg(rgba(0x15171B00 | alpha))
            .h(px(height))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_1()
            .px_4();
        if matches!(config.subtitle.mode, SubtitleMode::Bilingual) {
            block = block.child(
                div()
                    .text_size(px(13.))
                    .text_color(rgba((config.subtitle.text_color << 8) | 0x8C))
                    .child("Let's go and take a look."),
            );
        }
        let text = if matches!(config.subtitle.mode, SubtitleMode::OriginalOnly) {
            "Let's go and take a look."
        } else {
            "我们去那边看看吧。"
        };
        let block = block.child(
            div()
                .text_center()
                .text_size(px(config.subtitle.font_size_px))
                .text_color(rgb(config.subtitle.text_color))
                .line_clamp(config.subtitle.max_lines)
                .child(text),
        );
        div()
            .w_full()
            .rounded(px(9.))
            .bg(rgba(theme::palette().preview_backdrop))
            .overflow_hidden()
            .child(block)
    }

    fn select_local_model(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.draft.local_model.as_deref() != Some(id) {
            self.draft.local_model = Some(id.to_owned());
            self.save_translation_draft(Some("已切换翻译模型"), cx);
        }
    }

    fn save_translation_draft(
        &mut self,
        success_message: Option<&'static str>,
        cx: &mut Context<Self>,
    ) {
        let draft = self.read_draft(cx);
        let overlay = self.overlay.clone();
        let settings = cx.entity().downgrade();
        cx.defer(move |cx| {
            let result = overlay.update(cx, |overlay, cx| {
                overlay.save_translation_config(draft.clone(), cx)
            });
            let _ = settings.update(cx, |view, cx| {
                view.message = match result {
                    Ok(Ok(())) => {
                        view.draft = draft;
                        success_message.unwrap_or("").into()
                    }
                    Ok(Err(error)) => format!("保存失败：{error}"),
                    Err(error) => format!("保存失败：{error}"),
                };
                cx.notify();
            });
        });
    }

    fn toggle_local_download(
        &mut self,
        spec: &'static crate::translate_model::ModelSpec,
        cx: &mut Context<Self>,
    ) {
        if let Some((id, control)) = &self.local_download {
            if control.is_cancelled() {
                return;
            }
            if id == spec.id {
                control.cancel();
                self.local_progress = None;
                self.translation_message = "正在取消下载，请等待下载任务退出…".into();
            } else {
                self.translation_message = "请先完成或取消当前下载".into();
            }
            cx.notify();
            return;
        }
        self.draft.local_model = Some(spec.id.to_owned());
        let path = self.local_path.read(cx).value().trim().to_owned();
        let directory = (!path.is_empty()).then(|| PathBuf::from(path));
        let control = Arc::new(crate::download::DownloadControl::new());
        let events = match crate::translate_model::start(directory, spec, control.clone()) {
            Ok(events) => events,
            Err(error) => {
                self.translation_message = format!("无法开始下载：{error}");
                cx.notify();
                return;
            }
        };
        self.local_download = Some((spec.id.to_owned(), control.clone()));
        self.local_progress = None;
        self.translation_message = "正在下载翻译模型…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            use crate::translate_model::DownloadEvent;

            let mut outcome = None;
            while let Ok(event) = events.recv().await {
                let status = match event {
                    DownloadEvent::Progress {
                        received,
                        total,
                        source,
                        speed,
                    } => crate::download::DownloadStatus {
                        received,
                        total,
                        speed,
                        source,
                    },
                    DownloadEvent::Finished(result) => {
                        outcome = Some(result);
                        continue;
                    }
                };
                let keep = this
                    .update(cx, |view, cx| {
                        if !view.is_current_local_download(&control) {
                            return false;
                        }
                        if control.is_cancelled() {
                            return true;
                        }
                        view.local_progress = Some(status);
                        view.translation_message = format!(
                            "下载翻译模型 {}%（{:.0}/{:.0} MB）· {}{}",
                            status.percent(),
                            status.received as f64 / 1_000_000.0,
                            status.total as f64 / 1_000_000.0,
                            status.speed_label(),
                            status
                                .source
                                .map(|label| format!(" · {label}"))
                                .unwrap_or_default()
                        );
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    return;
                }
            }
            // A cancelled worker may skip Finished. Closing the sender after
            // run returns is the signal that it no longer touches the files.
            let _ = this.update(cx, |view, cx| {
                if !view.is_current_local_download(&control) {
                    return;
                }
                view.local_download = None;
                view.local_progress = None;
                view.translation_message = match outcome {
                    Some(Ok(_)) => "翻译模型已就绪".into(),
                    _ if control.is_cancelled() => {
                        "已取消下载，已完成部分会保留，可稍后继续".into()
                    }
                    Some(Err(error)) => format!("下载失败：{error}"),
                    None => "下载任务意外中断".into(),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn is_current_local_download(&self, control: &Arc<crate::download::DownloadControl>) -> bool {
        self.local_download
            .as_ref()
            .is_some_and(|(_, current)| Arc::ptr_eq(current, control))
    }

    fn cycle_local_source(&mut self, cx: &mut Context<Self>) {
        let Some((_, control)) = &self.local_download else {
            return;
        };
        if let Some(label) = control.cycle_source() {
            self.translation_message = format!("正在切换到 {label}，已下载部分会保留…");
            cx.notify();
        }
    }

    fn read_draft(&self, cx: &App) -> TranslateConfig {
        let mut config = self.draft.clone();
        config.base_url = self.url.read(cx).value().trim().to_string();
        config.model = self.model.read(cx).value().trim().to_string();
        let key = self.key.read(cx).value().to_string();
        config.api_key = Some(key);
        let path = self.local_path.read(cx).value().trim().to_string();
        config.local_model_dir = (!path.is_empty()).then(|| PathBuf::from(path));
        config.glossary =
            crate::config::GlossaryEntry::parse_lines(&self.glossary.read(cx).value());
        config
    }

    fn request(&mut self, discover: bool, cx: &mut Context<Self>) {
        if self.busy || self.draft.mode != TranslationMode::Api {
            return;
        }
        let config = self.read_draft(cx);
        self.message.clear();
        self.busy = true;
        self.translation_message = if discover {
            "正在获取模型列表…"
        } else {
            "正在测试连接…"
        }
        .into();
        let (tx, rx) = async_channel::bounded(1);
        let requested_url = config.base_url.clone();
        let requested_key = config.api_key.clone();
        let requested_model = config.model.clone();
        std::thread::spawn(move || {
            let result = if discover {
                crate::translator::discover_models(&config.base_url, config.api_key.as_deref())
                    .map(|models| (models, String::new()))
            } else {
                crate::translator::test_connection(&crate::translator::TranslatorConfig::from(
                    &config,
                ))
                .map(|text| (Vec::new(), text))
            }
            .map_err(|error| error.to_string());
            let _ = tx.send_blocking(result);
        });
        cx.spawn(async move |this, cx| {
            let result = rx.recv().await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                let current = view.read_draft(cx);
                if current.mode != TranslationMode::Api {
                    view.translation_message.clear();
                    cx.notify();
                    return;
                }
                if current.base_url != requested_url || current.api_key != requested_key {
                    view.models.clear();
                    view.translation_message = if discover {
                        "连接信息已修改，请重新获取"
                    } else {
                        "连接信息已修改，请重新测试"
                    }
                    .into();
                    cx.notify();
                    return;
                }
                if !discover && current.model != requested_model {
                    view.translation_message = "模型已修改，请重新测试".into();
                    cx.notify();
                    return;
                }
                match result {
                    Ok(Ok((models, text))) => {
                        if discover {
                            view.translation_message = format!("获取到 {} 个模型", models.len());
                            view.model_menu_open = !models.is_empty();
                            view.models = models;
                            view.models_source = Some((requested_url, requested_key));
                        } else {
                            view.translation_message = format!("连接正常 · {text}");
                        }
                    }
                    Ok(Err(error)) => view.translation_message = format!("失败：{error}"),
                    Err(_) => view.translation_message = "请求已中断".into(),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn model_field(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut field = div()
            .flex()
            .flex_col()
            .gap(px(CONTROL_GAP))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(theme::palette().muted))
                    .child("模型"),
            )
            .child(
                Input::new(&self.model)
                    .bg(rgb(theme::palette().input_bg))
                    .suffix(
                        input_icon_button("model-menu", "icons/chevron-down.svg", "选择模型")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.model_menu_open = !view.model_menu_open;
                                if view.model_menu_open
                                    && view.models_source.is_none()
                                    && !view.busy
                                {
                                    view.request(true, cx);
                                }
                                cx.notify();
                            })),
                    ),
            );
        if self.model_menu_open {
            let mut options = div()
                .id("model-options")
                .w_full()
                .h(px(if self.models.is_empty() {
                    40.
                } else {
                    (self.models.len().min(4) as f32) * 36.
                }))
                .flex_shrink_0()
                .overflow_y_scroll()
                .rounded(px(6.))
                .bg(rgb(theme::palette().input_bg))
                .border_1()
                .border_color(rgb(theme::palette().border))
                .flex()
                .flex_col();
            for (index, name) in self.models.clone().into_iter().enumerate() {
                let selected = self.model.read(cx).value().as_str() == name;
                options = options.child(
                    div()
                        .id(("model-option", index))
                        .h(px(36.))
                        .flex_shrink_0()
                        .px(px(12.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .bg(if selected {
                            rgba(theme::palette().select_bg)
                        } else {
                            rgba(0)
                        })
                        .hover(|s| s.bg(rgba(theme::palette().hover)))
                        .cursor_pointer()
                        .tab_stop(true)
                        .focusable()
                        .focus(focus_ring)
                        .tooltip({
                            let name = name.clone();
                            move |window, cx| {
                                gpui_component::tooltip::Tooltip::new(name.clone())
                                    .build(window, cx)
                            }
                        })
                        .child(div().flex_1().min_w(px(0.)).truncate().child(name.clone()))
                        .when(selected, |row| {
                            row.child(
                                svg()
                                    .path("icons/check.svg")
                                    .size(px(14.))
                                    .flex_shrink_0()
                                    .text_color(rgb(theme::palette().text)),
                            )
                        })
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.model
                                .update(cx, |input, cx| input.set_value(name.clone(), window, cx));
                            view.model_menu_open = false;
                            cx.notify();
                        })),
                );
            }
            if self.models.is_empty() {
                options = options.child(
                    div()
                        .h(px(40.))
                        .flex_shrink_0()
                        .px(px(12.))
                        .flex()
                        .items_center()
                        .text_size(px(12.))
                        .text_color(rgb(theme::palette().muted))
                        .child(if self.busy {
                            "正在获取模型…"
                        } else {
                            "暂无模型，可手动输入或重新获取"
                        }),
                );
            }
            field = field.child(
                div()
                    .id("model-menu-scroll-boundary")
                    .flex_shrink_0()
                    .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                    .child(options),
            );
        }
        field
    }

    fn choose_asr_directory(&mut self, cx: &mut Context<Self>) {
        let result = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择模型目录".into()),
        });
        cx.spawn(async move |this, cx| {
            let path = match result.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                Ok(Ok(None)) => return,
                Ok(Err(error)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.message = format!("选择路径失败：{error}");
                        cx.notify();
                    });
                    return;
                }
                Err(_) => {
                    let _ = this.update(cx, |view, cx| {
                        view.message = "选择路径失败：对话框未能打开".into();
                        cx.notify();
                    });
                    return;
                }
            };
            let Some(path) = path else { return };
            if let Ok(overlay) = this.read_with(cx, |view, _| view.overlay.clone()) {
                let candidate_vad = path.join(crate::asr_models::VAD_NAME);
                let existing_vad = overlay
                    .read_with(cx, |view, _| view.configuration().asr.vad_model)
                    .ok();
                let vad = if candidate_vad.is_file() {
                    candidate_vad
                } else if let Some(current) =
                    existing_vad.filter(|p| crate::models::resolve(p).is_file())
                {
                    current
                } else {
                    candidate_vad
                };
                let result = overlay.update(cx, |view, cx| view.save_asr_paths(path, vad, cx));
                let _ = this.update(cx, |view, cx| {
                    view.message = match result {
                        Ok(Ok(())) => "目录已保存".into(),
                        Ok(Err(error)) => format!("保存失败：{error}"),
                        Err(error) => format!("保存失败：{error}"),
                    };
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn path_field(
        &self,
        id: &'static str,
        label: &'static str,
        state: &Entity<InputState>,
        file: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let input = state.clone();
        div()
            .flex()
            .flex_col()
            .gap(px(CONTROL_GAP))
            .child(section(label))
            .child(Input::new(state).bg(rgb(theme::palette().input_bg)).suffix(
                input_icon_button(id, "icons/folder.svg", "浏览路径").on_click(cx.listener(
                    move |_, _, window, cx| {
                        let window = window.window_handle();
                        let result = cx.prompt_for_paths(PathPromptOptions {
                            files: file,
                            directories: !file,
                            multiple: false,
                            prompt: Some(
                                if file {
                                    "选择 VAD 文件"
                                } else {
                                    "选择模型目录"
                                }
                                .into(),
                            ),
                        });
                        let input = input.clone();
                        cx.spawn(async move |this, cx| match result.await {
                            Ok(Ok(Some(paths))) => {
                                if let Some(path) = paths.first() {
                                    let value = path.to_string_lossy().into_owned();
                                    let _ = window.update(cx, |_, window, cx| {
                                        input.update(cx, |input, cx| {
                                            input.set_value(value, window, cx)
                                        });
                                    });
                                }
                            }
                            Ok(Ok(None)) => {}
                            Ok(Err(error)) => {
                                let _ = this.update(cx, |view, cx| {
                                    view.message = format!("选择路径失败：{error}");
                                    cx.notify();
                                });
                            }
                            Err(_) => {
                                let _ = this.update(cx, |view, cx| {
                                    view.message = "选择路径失败：对话框未能打开".into();
                                    cx.notify();
                                });
                            }
                        })
                        .detach();
                    },
                )),
            ))
    }

    fn field(label: &'static str, state: &Entity<InputState>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap(px(CONTROL_GAP))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(theme::palette().muted))
                    .child(label),
            )
            .child(Input::new(state).bg(rgb(theme::palette().input_bg)))
    }
}

fn input_icon_button(id: &'static str, icon: &'static str, tooltip: &'static str) -> Stateful<Div> {
    icon_button(id, icon, tooltip)
        .size(px(22.))
        // Input reapplies its 12 px suffix padding after custom styles.
        .relative()
        .left(px(8.))
        .rounded(px(4.))
        .bg(rgba(0x00000000))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

fn icon_button(
    id: impl Into<ElementId>,
    icon: &'static str,
    tooltip: &'static str,
) -> Stateful<Div> {
    icon_button_dyn(id, icon, tooltip.to_owned())
}

fn icon_button_dyn(id: impl Into<ElementId>, icon: &'static str, tooltip: String) -> Stateful<Div> {
    div()
        .id(id)
        .size(px(32.))
        .flex_shrink_0()
        .rounded(px(7.))
        .flex()
        .items_center()
        .justify_center()
        .bg(rgba(theme::palette().chip))
        .hover(|style| style.bg(rgba(theme::palette().hover)))
        .active(|style| style.opacity(0.72))
        .cursor_pointer()
        .tab_stop(true)
        .focusable()
        .focus(focus_ring)
        .tooltip(move |window, cx| {
            gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
        })
        .child(
            svg()
                .path(icon)
                .size(px(16.))
                .text_color(rgb(theme::palette().muted)),
        )
}

fn installed_icon(id: impl Into<ElementId>, tooltip: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .size(px(32.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(tooltip).build(window, cx))
        .child(
            svg()
                .path("icons/check.svg")
                .size(px(16.))
                .text_color(rgb(ACCENT)),
        )
}

fn section(label: &'static str) -> impl IntoElement {
    div()
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(theme::palette().muted))
        .child(label)
}

fn divider() -> impl IntoElement {
    div().w_full().h(px(1.)).bg(rgb(theme::palette().line))
}

fn checkbox_row(
    id: &'static str,
    checked: bool,
    title: &'static str,
    desc: &'static str,
) -> Stateful<Div> {
    div()
        .id(id)
        .w_full()
        .min_w_0()
        .px(px(8.))
        .py(px(8.))
        .rounded(px(6.))
        .flex()
        .items_start()
        .gap(px(10.))
        .cursor_pointer()
        .tab_stop(true)
        .focusable()
        .focus(focus_ring)
        .hover(|s| s.bg(rgba(theme::palette().chip)))
        .child(
            div()
                .mt(px(2.))
                .size(px(16.))
                .flex_shrink_0()
                .rounded(px(4.))
                .border_1()
                .border_color(if checked {
                    rgb(ACCENT)
                } else {
                    rgb(theme::palette().check_border)
                })
                .bg(if checked {
                    rgb(ACCENT)
                } else {
                    rgba(0x00000000)
                })
                .flex()
                .items_center()
                .justify_center()
                .when(checked, |box_el| {
                    box_el.child(
                        svg()
                            .path("icons/check.svg")
                            .size(px(11.))
                            .text_color(rgb(ON_ACCENT)),
                    )
                }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(rgb(theme::palette().text))
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .line_height(px(16.))
                        .text_color(rgb(theme::palette().muted))
                        .child(desc),
                ),
        )
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(config) = self
            .overlay
            .read_with(cx, |view, _| view.configuration())
            .ok()
        else {
            return div().child("字幕已关闭").into_any_element();
        };
        let draft = self.read_draft(cx);
        if self
            .models_source
            .as_ref()
            .is_some_and(|(url, key)| *url != draft.base_url || *key != draft.api_key)
        {
            self.model_menu_open = false;
            self.models.clear();
            self.models_source = None;
        }
        let nav_item =
            |id: &'static str, target: &'static str, icon: &'static str, label: &'static str| {
                let active = self.page == target;
                div()
                    .id(id)
                    .h(px(30.))
                    .px(px(10.))
                    .flex_shrink_0()
                    .rounded(px(6.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .tab_stop(true)
                    .focusable()
                    .focus(focus_ring)
                    .text_size(px(12.))
                    .font_weight(if active {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(rgb(if active {
                        theme::palette().text
                    } else {
                        theme::palette().muted
                    }))
                    .bg(if active {
                        rgba(theme::palette().panel_border)
                    } else {
                        rgba(0x00000000)
                    })
                    .hover(|s| {
                        s.text_color(rgb(theme::palette().text)).bg(if active {
                            rgba(theme::palette().chip_active)
                        } else {
                            rgba(theme::palette().chip)
                        })
                    })
                    .child(svg().path(icon).size(px(13.5)).text_color(rgb(if active {
                        theme::palette().text
                    } else {
                        theme::palette().muted
                    })))
                    .child(label)
                    .on_click(cx.listener(move |view, _, _, cx| view.navigate(target, cx)))
            };
        let top_nav = div()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .px(px(12.))
            .pt(px(2.))
            .pb(px(10.))
            .bg(rgb(theme::palette().panel_top))
            .border_b_1()
            .border_color(rgb(theme::palette().line))
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(4.))
            .child(nav_item(
                "settings-tab-style",
                "style",
                "icons/sliders.svg",
                "字幕样式",
            ))
            .child(nav_item(
                "settings-tab-recognition",
                "recognition",
                "icons/microphone.svg",
                "语音识别",
            ))
            .child(nav_item(
                "settings-tab-translation",
                "translation",
                "icons/translate.svg",
                "翻译",
            ))
            .child(nav_item(
                "settings-tab-about",
                "about",
                "icons/document.svg",
                "关于",
            ));
        let header = div()
            .h(px(44.))
            .flex_shrink_0()
            .px(px(INSET))
            .bg(rgb(theme::palette().panel_top))
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("设置"),
            )
            .child(
                icon_button("settings-close", "icons/close.svg", "关闭设置")
                    .on_click(cx.listener(|view, _, _, cx| view.close(cx))),
            );

        let mut content = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(GROUP_GAP))
            .p(px(INSET));
        if self.page == "recognition" {
            content = content.child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(theme::palette().muted))
                    .child("下次开始生效"),
            );
        }
        match self.page.as_str() {
            "style" => {
                content = content.child(self.segmented(
                    "外观",
                    vec![
                        (
                            "theme-dark",
                            "深色",
                            config.theme == crate::config::ThemePreference::Dark,
                        ),
                        (
                            "theme-light",
                            "浅色",
                            config.theme == crate::config::ThemePreference::Light,
                        ),
                        (
                            "theme-system",
                            "跟随系统",
                            config.theme == crate::config::ThemePreference::System,
                        ),
                    ],
                    cx,
                ));
                content = content.child(self.segmented(
                    "显示",
                    vec![
                        (
                            "mode-zh",
                            "中文",
                            config.subtitle.mode == crate::config::SubtitleMode::ChineseOnly,
                        ),
                        (
                            "mode-bi",
                            "双语",
                            config.subtitle.mode == crate::config::SubtitleMode::Bilingual,
                        ),
                        (
                            "mode-original",
                            "原文",
                            config.subtitle.mode == crate::config::SubtitleMode::OriginalOnly,
                        ),
                    ],
                    cx,
                ));
                content = content
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(CONTROL_GAP))
                            .child(section("大小"))
                            .child(self.stepper(
                                "字号",
                                format!("{} px", config.subtitle.font_size_px),
                                "size-down",
                                "size-up",
                                cx,
                            ))
                            .child(self.stepper(
                                "背景透明度",
                                format!(
                                    "{}%",
                                    transparency_percent(config.subtitle.background_alpha)
                                ),
                                "alpha-up",
                                "alpha-down",
                                cx,
                            )),
                    )
                    .child(self.color_choices(&config, cx))
                    .child(
                        checkbox_row(
                            "live-exclude-capture",
                            config.live.exclude_from_capture,
                            "共享屏幕时隐藏字幕",
                            "开会投屏或录屏时，别人看不到悬浮字幕窗（仅自己可见）",
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.apply_setting("live-exclude-capture", cx)
                        })),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(CONTROL_GAP))
                            .child(section("预览"))
                            .child(self.preview(&config, 128.)),
                    );
            }
            "recognition" => {
                content = content.child(self.segmented(
                    "源语言",
                    vec![
                        (
                            "lang-auto",
                            "自动",
                            config.asr.source_language == crate::config::SourceLanguage::Auto,
                        ),
                        (
                            "lang-ko",
                            "韩语",
                            config.asr.source_language == crate::config::SourceLanguage::Korean,
                        ),
                        (
                            "lang-ja",
                            "日语",
                            config.asr.source_language == crate::config::SourceLanguage::Japanese,
                        ),
                        (
                            "lang-en",
                            "英语",
                            config.asr.source_language == crate::config::SourceLanguage::English,
                        ),
                    ],
                    cx,
                ));
                let (downloading_id, progress, cancelling) = self
                    .overlay
                    .read_with(cx, |view, _| view.download_snapshot())
                    .unwrap_or((None, None, false));
                let selected = crate::asr_models::selected(config.asr.model.as_deref());
                let mut model_group = div()
                    .w_full()
                    .min_w_0()
                    .px(px(2.))
                    .py(px(1.))
                    .flex()
                    .flex_col()
                    .gap(px(CONTROL_GAP))
                    .child(section("识别模型"));
                for spec in crate::asr_models::MODELS.iter() {
                    let is_selected = spec.id == selected.id;
                    let cloud = spec.engine == crate::asr_models::Engine::Api;
                    let ready = crate::asr_models::ready(&config.asr, spec);
                    let only_missing_vad =
                        !ready && !cloud && crate::asr_models::files_ready(&config.asr, spec);
                    let downloading = downloading_id.as_deref() == Some(spec.id);
                    let cancelling_row = downloading && cancelling;
                    let status = if cancelling_row {
                        "正在取消…".to_owned()
                    } else if downloading {
                        progress.map_or_else(
                            || "下载中".to_owned(),
                            |status| {
                                format!("下载中 {}% · {}", status.percent(), status.speed_label())
                            },
                        )
                    } else if cloud {
                        if ready { "在线" } else { "缺少 VAD" }.to_owned()
                    } else if ready {
                        "已下载".to_owned()
                    } else if only_missing_vad {
                        "待补 VAD".to_owned()
                    } else {
                        "未下载".to_owned()
                    };
                    let action = if cancelling_row {
                        div().into_any_element()
                    } else if downloading {
                        let source = progress
                            .and_then(|status| status.source)
                            .unwrap_or("当前源");
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                icon_button_dyn(
                                    ElementId::Name(format!("asr-switch-{}", spec.id).into()),
                                    "icons/refresh.svg",
                                    format!("切换下载源（当前 {source}）"),
                                )
                                .on_click(cx.listener(
                                    |view, _, _, cx| {
                                        let overlay = view.overlay.clone();
                                        cx.defer(move |cx| {
                                            let _ = overlay.update(cx, |overlay, cx| {
                                                overlay.switch_download_source(cx)
                                            });
                                        });
                                    },
                                )),
                            )
                            .child(
                                icon_button(
                                    ElementId::Name(format!("asr-cancel-{}", spec.id).into()),
                                    "icons/close.svg",
                                    "取消下载",
                                )
                                .on_click(cx.listener(
                                    |view, _, _, cx| {
                                        let overlay = view.overlay.clone();
                                        cx.defer(move |cx| {
                                            let _ = overlay.update(cx, |overlay, cx| {
                                                overlay.cancel_download(cx)
                                            });
                                        });
                                    },
                                )),
                            )
                            .into_any_element()
                    } else if cloud && ready {
                        div().into_any_element()
                    } else if ready {
                        installed_icon(
                            ElementId::Name(format!("asr-check-{}", spec.id).into()),
                            "已下载",
                        )
                        .into_any_element()
                    } else {
                        icon_button(
                            ElementId::Name(format!("asr-download-{}", spec.id).into()),
                            "icons/download.svg",
                            "下载此模型",
                        )
                        .on_click(cx.listener(move |view, _, _, cx| {
                            let overlay = view.overlay.clone();
                            cx.defer(move |cx| {
                                let _ = overlay
                                    .update(cx, |overlay, cx| overlay.download_models(spec, cx));
                            });
                        }))
                        .into_any_element()
                    };
                    model_group = model_group.child(
                        div()
                            .id(ElementId::Name(format!("asr-model-{}", spec.id).into()))
                            .px_2()
                            .py(px(7.))
                            .rounded(px(7.))
                            .border_1()
                            .border_color(if is_selected {
                                rgb(ACCENT)
                            } else {
                                rgba(theme::palette().panel_border)
                            })
                            .when(is_selected, |card| {
                                card.shadow(vec![BoxShadow {
                                    color: rgb(ACCENT).into(),
                                    offset: point(px(0.), px(0.)),
                                    blur_radius: px(0.),
                                    spread_radius: px(0.5),
                                }])
                            })
                            .bg(if is_selected {
                                rgba(theme::palette().select_bg)
                            } else {
                                rgba(theme::palette().card_bg)
                            })
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id(ElementId::Name(format!("asr-select-{}", spec.id).into()))
                                    .flex_1()
                                    .min_w(px(140.))
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        let overlay = view.overlay.clone();
                                        cx.defer(move |cx| {
                                            let _ = overlay.update(cx, |overlay, cx| {
                                                let _ = overlay.set_asr_model(spec.id, cx);
                                            });
                                        });
                                    }))
                                    .child(
                                        div()
                                            .size(px(10.))
                                            .flex_shrink_0()
                                            .rounded(px(5.))
                                            .border_1()
                                            .border_color(if is_selected {
                                                rgb(ACCENT)
                                            } else {
                                                rgb(theme::palette().muted)
                                            })
                                            .bg(if is_selected {
                                                rgb(ACCENT)
                                            } else {
                                                rgba(0x00000000)
                                            }),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.))
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(12.))
                                                    .child(spec.label),
                                            )
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(11.))
                                                    .text_color(rgb(theme::palette().muted))
                                                    .child(spec.note),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(11.))
                                    .text_color(rgb(if downloading {
                                        ACCENT
                                    } else {
                                        theme::palette().muted
                                    }))
                                    .child(status),
                            )
                            .child(action),
                    );
                }
                content = content.child(model_group);
                if selected.engine == crate::asr_models::Engine::Api {
                    content = content
                        .child(Self::field("识别服务 URL", &self.asr_api_url))
                        .child(Self::field("API Key", &self.asr_api_key))
                        .child(Self::field("模型 ID", &self.asr_api_model))
                        .child(self.segmented(
                            "流式输出",
                            vec![
                                ("asr-api-json", "关闭", !self.asr_api_stream),
                                ("asr-api-sse", "开启", self.asr_api_stream),
                            ],
                            cx,
                        ))
                        .child(div().text_size(px(11.)).text_color(rgb(theme::palette().muted)).child(
                            "根据 URL 和模型自动匹配接口，支持 Gemini、百灵音频对话及 OpenAI 兼容转写。流式输出仅用于转写服务。",
                        ))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    icon_button(
                                        "save-asr-api",
                                        "icons/check.svg",
                                        "保存识别 API 设置",
                                    )
                                    .on_click(cx.listener(|view, _, _, cx| view.save_asr_api(cx))),
                                )
                                .child(div().text_size(px(12.)).child("保存识别 API 设置")),
                        );
                }
                let selected_dir = crate::asr_models::model_dir(&config.asr, selected);
                let mut asr_advanced = div().flex().flex_col().gap(px(CONTROL_GAP)).child(
                    div()
                        .id("asr-advanced-toggle")
                        .flex()
                        .items_center()
                        .justify_between()
                        .py(px(4.))
                        .cursor_pointer()
                        .text_size(px(12.))
                        .text_color(rgb(theme::palette().muted))
                        .hover(|s| s.text_color(rgb(theme::palette().text)))
                        .child("高级选项（目录与切段）")
                        .child(
                            svg()
                                .path(if self.asr_advanced_open {
                                    "icons/chevron-down.svg"
                                } else {
                                    "icons/chevron-right.svg"
                                })
                                .size(px(14.))
                                .text_color(rgb(theme::palette().muted)),
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.asr_advanced_open = !view.asr_advanced_open;
                            cx.notify();
                        })),
                );
                if self.asr_advanced_open {
                    asr_advanced = asr_advanced.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(rgb(theme::palette().muted))
                                    .child(selected_dir.to_string_lossy().into_owned()),
                            )
                            .child(
                                icon_button("asr-location", "icons/folder.svg", "更改模型目录")
                                    .on_click(
                                        cx.listener(|view, _, _, cx| view.choose_asr_directory(cx)),
                                    ),
                            ),
                    );
                    if matches!(
                        selected.engine,
                        crate::asr_models::Engine::FireRedAsr | crate::asr_models::Engine::Parakeet
                    ) {
                        asr_advanced = asr_advanced.child(self.segmented(
                            "最长片段",
                            vec![
                                (
                                    "segment-3",
                                    "3 秒",
                                    (config.asr.max_segment_seconds - 3.0).abs() < 0.1,
                                ),
                                (
                                    "segment-5",
                                    "5 秒",
                                    (config.asr.max_segment_seconds - 5.0).abs() < 0.1,
                                ),
                                (
                                    "segment-8",
                                    "8 秒",
                                    (config.asr.max_segment_seconds - 8.0).abs() < 0.1,
                                ),
                            ],
                            cx,
                        ));
                    }
                }
                content = content.child(asr_advanced);
            }
            "translation" => {
                content = content
                    .child(
                        div()
                            .h(px(36.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child("启用翻译")
                            .child(
                                div()
                                    .id("translation-enabled")
                                    .w(px(38.))
                                    .h(px(22.))
                                    .rounded(px(11.))
                                    .p(px(3.))
                                    .flex()
                                    .items_center()
                                    .bg(rgb(if self.draft.enabled {
                                        ACCENT
                                    } else {
                                        theme::palette().switch_off
                                    }))
                                    .cursor_pointer()
                                    .tab_stop(true)
                                    .focusable()
                                    .focus(focus_ring)
                                    .hover(|s| s.opacity(0.85))
                                    .child(
                                        div()
                                            .size(px(16.))
                                            .rounded(px(8.))
                                            .bg(rgb(ON_ACCENT))
                                            .relative()
                                            .left(px(if self.draft.enabled { 16. } else { 0. })),
                                    )
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.toggle_translation(cx);
                                    })),
                            ),
                    )
                    .child(self.mode_segmented(cx));
                if self.draft.mode == TranslationMode::Local {
                    let directory = self.local_path.read(cx).value().trim().to_owned();
                    let directory = (!directory.is_empty()).then(|| PathBuf::from(directory));
                    let selected_id =
                        crate::translate_model::selected(self.draft.local_model.as_deref()).id;
                    let mut models = div()
                        .w_full()
                        .min_w_0()
                        .px(px(2.))
                        .py(px(1.))
                        .flex()
                        .flex_col()
                        .gap(px(6.));
                    for spec in crate::translate_model::MODELS.iter() {
                        let selected = spec.id == selected_id;
                        let ready = crate::translate_model::ready(directory.as_deref(), spec);
                        let active_control = self
                            .local_download
                            .as_ref()
                            .filter(|(id, _)| id == spec.id)
                            .map(|(_, control)| control);
                        let active = active_control.is_some();
                        let cancelling =
                            active_control.is_some_and(|control| control.is_cancelled());
                        let status = if cancelling {
                            "正在取消…".to_owned()
                        } else if active {
                            self.local_progress
                                .map(|status| {
                                    format!(
                                        "下载中 {}% · {}",
                                        status.percent(),
                                        status.speed_label()
                                    )
                                })
                                .unwrap_or_else(|| "下载中".to_owned())
                        } else if ready {
                            "已下载".to_owned()
                        } else {
                            "未下载".to_owned()
                        };
                        models =
                            models.child(
                                div()
                                    .id(ElementId::Name(format!("local-model-{}", spec.id).into()))
                                    .px_2()
                                    .py(px(7.))
                                    .rounded(px(7.))
                                    .border_1()
                                    .border_color(if selected {
                                        rgb(ACCENT)
                                    } else {
                                        rgba(theme::palette().panel_border)
                                    })
                                    .when(selected, |card| {
                                        card.shadow(vec![BoxShadow {
                                            color: rgb(ACCENT).into(),
                                            offset: point(px(0.), px(0.)),
                                            blur_radius: px(0.),
                                            spread_radius: px(0.5),
                                        }])
                                    })
                                    .bg(if selected {
                                        rgba(theme::palette().select_bg)
                                    } else {
                                        rgba(theme::palette().card_bg)
                                    })
                                    .w_full()
                                    .min_w_0()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .id(ElementId::Name(
                                                format!("local-select-{}", spec.id).into(),
                                            ))
                                            .flex_1()
                                            .min_w(px(140.))
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .cursor_pointer()
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.select_local_model(spec.id, cx)
                                            }))
                                            .child(
                                                div()
                                                    .size(px(10.))
                                                    .flex_shrink_0()
                                                    .rounded(px(5.))
                                                    .border_1()
                                                    .border_color(if selected {
                                                        rgb(ACCENT)
                                                    } else {
                                                        rgb(theme::palette().muted)
                                                    })
                                                    .bg(if selected {
                                                        rgb(ACCENT)
                                                    } else {
                                                        rgba(0x00000000)
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .flex()
                                                    .flex_col()
                                                    .gap(px(2.))
                                                    .child(
                                                        div()
                                                            .truncate()
                                                            .text_size(px(12.))
                                                            .child(spec.label),
                                                    )
                                                    .child(
                                                        div()
                                                            .truncate()
                                                            .text_size(px(11.))
                                                            .text_color(rgb(theme::palette().muted))
                                                            .child(spec.note),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(px(11.))
                                            .text_color(rgb(if active {
                                                ACCENT
                                            } else {
                                                theme::palette().muted
                                            }))
                                            .child(status),
                                    )
                                    .child(if cancelling {
                                        div().into_any_element()
                                    } else if active {
                                        let source = self
                                            .local_progress
                                            .and_then(|status| status.source)
                                            .unwrap_or("当前源");
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .child(
                                                icon_button_dyn(
                                                    ElementId::Name(
                                                        format!("local-switch-{}", spec.id).into(),
                                                    ),
                                                    "icons/refresh.svg",
                                                    format!("切换下载源（当前 {source}）"),
                                                )
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.cycle_local_source(cx)
                                                })),
                                            )
                                            .child(
                                                icon_button(
                                                    ElementId::Name(
                                                        format!("local-cancel-{}", spec.id).into(),
                                                    ),
                                                    "icons/close.svg",
                                                    "取消下载",
                                                )
                                                .on_click(cx.listener(move |view, _, _, cx| {
                                                    view.toggle_local_download(spec, cx)
                                                })),
                                            )
                                            .into_any_element()
                                    } else if ready {
                                        installed_icon(
                                            ElementId::Name(
                                                format!("local-check-{}", spec.id).into(),
                                            ),
                                            "已下载",
                                        )
                                        .into_any_element()
                                    } else {
                                        icon_button(
                                            ElementId::Name(
                                                format!("local-download-{}", spec.id).into(),
                                            ),
                                            "icons/download.svg",
                                            "下载此模型",
                                        )
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.toggle_local_download(spec, cx)
                                        }))
                                        .into_any_element()
                                    }),
                            );
                    }
                    let mut translate_advanced =
                        div().flex().flex_col().gap(px(CONTROL_GAP)).child(
                            div()
                                .id("translate-advanced-toggle")
                                .flex()
                                .items_center()
                                .justify_between()
                                .py(px(4.))
                                .cursor_pointer()
                                .text_size(px(12.))
                                .text_color(rgb(theme::palette().muted))
                                .hover(|s| s.text_color(rgb(theme::palette().text)))
                                .child("高级选项（存储位置）")
                                .child(
                                    svg()
                                        .path(if self.translate_advanced_open {
                                            "icons/chevron-down.svg"
                                        } else {
                                            "icons/chevron-right.svg"
                                        })
                                        .size(px(14.))
                                        .text_color(rgb(theme::palette().muted)),
                                )
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.translate_advanced_open = !view.translate_advanced_open;
                                    cx.notify();
                                })),
                        );
                    if self.translate_advanced_open {
                        translate_advanced = translate_advanced.child(self.path_field(
                            "local-model-browse",
                            "存储位置",
                            &self.local_path,
                            false,
                            cx,
                        ));
                    }
                    content = content
                        .child(section("翻译模型（选中即生效）"))
                        .child(models)
                        .child(translate_advanced);
                } else {
                    content = content
                        .child(Self::field("服务 URL", &self.url))
                        .child(Self::field("API Key", &self.key))
                        .child(self.model_field(cx));
                    content = content.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(CONTROL_GAP))
                            .child(
                                div()
                                    .id("discover")
                                    .h(px(30.))
                                    .px(px(10.))
                                    .rounded(px(6.))
                                    .bg(rgba(theme::palette().chip_hover))
                                    .hover(|s| s.bg(rgba(theme::palette().hover)))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .text_size(px(12.))
                                    .text_color(rgb(theme::palette().text))
                                    .child(
                                        svg()
                                            .path("icons/refresh.svg")
                                            .size(px(14.))
                                            .text_color(rgb(theme::palette().muted)),
                                    )
                                    .child("获取模型")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        if !view.busy {
                                            view.request(true, cx)
                                        }
                                    })),
                            )
                            .child(
                                div()
                                    .id("test")
                                    .h(px(30.))
                                    .px(px(10.))
                                    .rounded(px(6.))
                                    .bg(rgba(theme::palette().chip_hover))
                                    .hover(|s| s.bg(rgba(theme::palette().hover)))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .text_size(px(12.))
                                    .text_color(rgb(theme::palette().text))
                                    .child(
                                        svg()
                                            .path("icons/check.svg")
                                            .size(px(14.))
                                            .text_color(rgb(theme::palette().muted)),
                                    )
                                    .child("测试连接")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        if !view.busy {
                                            view.request(false, cx)
                                        }
                                    })),
                            )
                            .when(self.busy, |row| {
                                row.child(
                                    div()
                                        .px_2()
                                        .text_size(px(11.))
                                        .text_color(rgb(theme::palette().muted))
                                        .child("处理中"),
                                )
                            }),
                    );
                }
                content = content.child(section("术语表（可选）")).child(
                    div().w_full().min_w_0().flex().flex_col().child(
                        Input::new(&self.glossary)
                            .w_full()
                            .h(px(96.))
                            .bg(rgb(theme::palette().input_bg)),
                    ),
                );
                let save_label = if self.draft.mode == TranslationMode::Local {
                    "保存术语表与路径"
                } else {
                    "保存翻译设置"
                };
                content = content.child(
                    div().child(
                        div()
                            .id("save")
                            .h(px(32.))
                            .rounded(px(6.))
                            .bg(rgb(ACCENT))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.))
                            .text_color(rgb(ON_ACCENT))
                            .hover(|s| s.bg(rgb(ACCENT_HOVER)))
                            .cursor_pointer()
                            .tab_stop(true)
                            .focusable()
                            .focus(focus_ring)
                            .child(save_label)
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.save_translation_draft(Some("已保存"), cx);
                            })),
                    ),
                );
            }
            "about" => {
                let summary = crate::diagnostics::diagnostic_summary(&config);
                let action_btn = |id: &'static str, icon: &'static str, label: &'static str| {
                    div()
                        .id(id)
                        .h(px(30.))
                        .px(px(10.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(rgba(theme::palette().chip_active))
                        .bg(rgba(theme::palette().chip))
                        .hover(|s| s.bg(rgba(theme::palette().chip_active)))
                        .cursor_pointer()
                        .tab_stop(true)
                        .focusable()
                        .focus(focus_ring)
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_size(px(12.))
                        .text_color(rgb(theme::palette().text))
                        .child(
                            svg()
                                .path(icon)
                                .size(px(13.5))
                                .text_color(rgb(theme::palette().muted)),
                        )
                        .child(label)
                };
                let pal = theme::palette();
                let (model_total, part_count, part_bytes) = {
                    let mut extra = Vec::new();
                    if let Some(dir) = config.asr.model_dir.as_deref() {
                        extra.push(dir);
                    }
                    if let Some(dir) = self.draft.local_model_dir.as_deref() {
                        extra.push(dir);
                    }
                    crate::diagnostics::model_disk_usage(&extra)
                };
                let extra_asr_dir = config.asr.model_dir.clone();
                let extra_dir = self.draft.local_model_dir.clone();
                let _ = pal;
                let autostart = crate::shell::autostart_enabled();
                let mode_label = if crate::diagnostics::is_portable() {
                    "便携版"
                } else {
                    "普通版"
                };
                let variant_label = if cfg!(feature = "vulkan") {
                    "Vulkan 加速"
                } else {
                    "CPU 版"
                };
                content = content
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .items_baseline()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .text_size(px(16.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(theme::palette().text))
                                            .child("timf"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(rgb(theme::palette().muted))
                                            .child(format!("v{}", env!("CARGO_PKG_VERSION"))),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(rgb(theme::palette().text))
                                    .child("录音和字幕都在你电脑本地处理，不会偷偷上传。"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(theme::palette().muted))
                                    .child(format!("{mode_label} · {variant_label} · 开源协议 MIT / Apache-2.0")),
                            ),
                    )
                    .child(divider())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(section("常用选项"))
                            .child(
                                checkbox_row(
                                    "about-toggle-autostart",
                                    autostart,
                                    "开机自动启动",
                                    "登录 Windows 后自动在后台运行",
                                )
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    match crate::shell::set_autostart_enabled(!autostart) {
                                        Ok(()) => {
                                            view.message = if !autostart {
                                                "已开启开机自动启动".into()
                                            } else {
                                                "已关闭开机自动启动".into()
                                            };
                                        }
                                        Err(err) => {
                                            view.message = format!("设置失败：{err}");
                                        }
                                    }
                                    cx.notify();
                                })),
                            )
                            .child(
                                checkbox_row(
                                    "about-toggle-check-updates",
                                    config.check_updates_on_start,
                                    "启动时检查更新",
                                    "打开软件时看看有没有新版本，不上传任何数据",
                                )
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.apply_setting("toggle-check-updates", cx)
                                })),
                            ),
                    )
                    .child(divider())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .child(section("更新与空间"))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        action_btn(
                                            "about-check-update",
                                            "icons/refresh.svg",
                                            if self.update_busy {
                                                "检查中…"
                                            } else {
                                                "检查更新"
                                            },
                                        )
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            if view.update_busy {
                                                return;
                                            }
                                            view.update_busy = true;
                                            view.update_status = "正在查看有没有新版本…".into();
                                            view.update_url = None;
                                            cx.notify();
                                            let (tx, rx) = async_channel::bounded(1);
                                            std::thread::Builder::new()
                                                .name("timf-update-check".into())
                                                .spawn(move || {
                                                    let _ = tx.send_blocking(
                                                        crate::updater::check_latest(),
                                                    );
                                                })
                                                .ok();
                                            cx.spawn(async move |this, cx| {
                                                if let Ok(result) = rx.recv().await {
                                                    let _ = this.update(cx, |view, cx| {
                                                        view.update_busy = false;
                                                        match result {
                                                            Ok(Some(info)) => {
                                                                view.update_status = format!(
                                                                    "发现新版本 v{}，点右侧去下载。",
                                                                    info.version
                                                                );
                                                                view.update_url =
                                                                    Some(info.html_url);
                                                            }
                                                            Ok(None) => {
                                                                view.update_status =
                                                                    "已经是最新版本。".into();
                                                                view.update_url = None;
                                                            }
                                                            Err(err) => {
                                                                view.update_status = format!(
                                                                    "没连上更新服务器：{err}"
                                                                );
                                                                view.update_url = None;
                                                            }
                                                        }
                                                        cx.notify();
                                                    });
                                                }
                                            })
                                            .detach();
                                        })),
                                    )
                                    .when_some(self.update_url.clone(), |row, url| {
                                        row.child(
                                            action_btn(
                                                "about-open-release",
                                                "icons/arrow-right.svg",
                                                "去下载",
                                            )
                                            .on_click(cx.listener(move |_, _, _, cx| {
                                                cx.open_url(&url);
                                            })),
                                        )
                                    })
                                    .when(!self.update_status.is_empty(), |row| {
                                        row.child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(rgb(theme::palette().muted))
                                                .child(self.update_status.clone()),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(rgb(theme::palette().muted))
                                            .child(if part_count > 0 {
                                                format!(
                                                    "模型占用 {} · 另有 {} 个未完成残留（{}）",
                                                    crate::diagnostics::format_bytes(model_total),
                                                    part_count,
                                                    crate::diagnostics::format_bytes(part_bytes)
                                                )
                                            } else {
                                                format!(
                                                    "模型占用 {} · 没有未完成残留",
                                                    crate::diagnostics::format_bytes(model_total)
                                                )
                                            }),
                                    )
                                    .when(part_count > 0, |row| {
                                        row.child(
                                            action_btn(
                                                "about-clean-part",
                                                "icons/close.svg",
                                                "清理残留",
                                            )
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                let mut extra = Vec::new();
                                                if let Some(dir) = extra_asr_dir.as_deref() {
                                                    extra.push(dir);
                                                }
                                                if let Some(dir) = extra_dir.as_deref() {
                                                    extra.push(dir);
                                                }
                                                let (removed, freed) =
                                                    crate::diagnostics::cleanup_part_files(&extra);
                                                view.message = if removed > 0 {
                                                    format!(
                                                        "已清理 {removed} 个残留文件，腾出 {}",
                                                        crate::diagnostics::format_bytes(freed)
                                                    )
                                                } else {
                                                    "没有需要清理的残留文件".into()
                                                };
                                                cx.notify();
                                            })),
                                        )
                                    }),
                            ),
                    )
                    .child(divider())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(CONTROL_GAP))
                            .child(section("反馈与帮助"))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(8.))
                                    .child(
                                        action_btn(
                                            "about-copy-diag",
                                            "icons/copy.svg",
                                            "复制问题信息",
                                        )
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                summary.clone(),
                                            ));
                                            view.message = "已复制问题信息，可直接粘贴反馈".into();
                                            cx.notify();
                                        })),
                                    )
                                    .child(
                                        action_btn(
                                            "about-open-logs",
                                            "icons/folder.svg",
                                            "日志文件夹",
                                        )
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            if let Some(dir) = crate::diagnostics::logs_dir() {
                                                let _ = crate::diagnostics::open_directory(&dir);
                                            } else {
                                                view.message = "找不到日志文件夹".into();
                                                cx.notify();
                                            }
                                        })),
                                    )
                                    .child(
                                        action_btn(
                                            "about-open-data",
                                            "icons/folder.svg",
                                            "数据文件夹",
                                        )
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            if let Some(dir) = crate::diagnostics::data_dir() {
                                                let _ = crate::diagnostics::open_directory(&dir);
                                            } else {
                                                view.message = "找不到数据文件夹".into();
                                                cx.notify();
                                            }
                                        })),
                                    )
                                    .child(
                                        action_btn(
                                            "about-open-repo",
                                            "icons/document.svg",
                                            "项目主页",
                                        )
                                        .on_click(cx.listener(|_, _, _, cx| {
                                            cx.open_url("https://github.com/jonbrown66/timf");
                                        })),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .line_height(px(16.))
                                    .text_color(rgb(theme::palette().muted))
                                    .child("反馈问题时，点一下“复制问题信息”粘到描述里就行，里面不会包含你的密钥和会议内容。"),
                            ),
                    );
            }
            _ => {}
        }
        let message = if self.page == "translation" && self.message.is_empty() {
            &self.translation_message
        } else {
            &self.message
        };
        let mut footer = div()
            .flex()
            .flex_col()
            .gap_1()
            .text_size(px(11.))
            .text_color(rgb(theme::palette().muted));
        if !message.is_empty() {
            let failed = message.contains("失败")
                || message.contains("无法")
                || message.contains("中断")
                || message.contains("错误")
                || message.contains("请");
            footer = footer.child(
                div()
                    .text_color(rgb(if failed {
                        theme::palette().error
                    } else {
                        theme::palette().muted
                    }))
                    .child(message.clone()),
            );
        }
        if !message.is_empty() {
            content = content.child(footer);
        }
        let available_height = (f32::from(window.viewport_size().height) - 72.).max(100.);
        let panel = div()
            .id("settings-panel")
            .occlude()
            .w_full()
            .max_h(px(available_height))
            .min_h(px(0.))
            .overflow_hidden()
            .relative()
            .rounded(px(8.))
            .bg(rgb(theme::palette().panel))
            .border_1()
            .border_color(rgba(theme::palette().panel_border))
            .text_color(rgb(theme::palette().text))
            .font_family("Microsoft YaHei UI")
            .text_size(px(13.))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" && !event.keystroke.is_ime_in_progress() {
                    let in_input = [
                        &view.url,
                        &view.key,
                        &view.model,
                        &view.asr_api_url,
                        &view.asr_api_key,
                        &view.asr_api_model,
                        &view.local_path,
                        &view.glossary,
                        &view.color_code,
                    ]
                    .iter()
                    .any(|input| input.read(cx).focus_handle(cx).is_focused(window));
                    cx.stop_propagation();
                    if in_input {
                        view.focus.focus(window);
                    } else {
                        view.close(cx);
                    }
                }
            }))
            .flex()
            .flex_col()
            .child(header)
            .child(top_nav);
        let body = div()
            .id("settings-scroll")
            .w_full()
            .flex_1()
            .min_w(px(0.))
            .min_h(px(0.))
            .overflow_y_scroll()
            .child(content);
        let animated = div()
            .flex_1()
            .w_full()
            .min_w(px(0.))
            .min_h(px(0.))
            .flex()
            .flex_col()
            .relative()
            .child(body)
            .with_animation(
                ElementId::Name(format!("page-{}", self.page).into()),
                Animation::new(Duration::from_millis(170)).with_easing(ease_out),
                |element, delta| element.opacity(0.25 + 0.75 * delta),
            );
        panel
            .child(animated)
            .with_animation(
                ElementId::Name("settings-open".into()),
                Animation::new(Duration::from_millis(150)).with_easing(ease_out),
                |element, delta| element.opacity(0.45 + 0.55 * delta),
            )
            .into_any_element()
    }
}

fn transparency_percent(background_alpha: f32) -> u32 {
    ((1.0 - background_alpha.clamp(0.0, 1.0)) * 100.0).round() as u32
}

#[cfg(test)]
mod tests {
    use super::transparency_percent;

    #[test]
    fn converts_background_alpha_to_transparency_percent() {
        assert_eq!(transparency_percent(1.0), 0);
        assert_eq!(transparency_percent(0.45), 55);
        assert_eq!(transparency_percent(0.0), 100);
        assert_eq!(transparency_percent(1.5), 0);
        assert_eq!(transparency_percent(-0.2), 100);
    }
}
