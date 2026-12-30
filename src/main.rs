#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ant_ling;
mod app;
mod asr;
mod asr_api;
mod asr_models;
mod assets;
mod audio;
mod cloud_audio;
mod config;
mod diagnostics;
mod download;
mod gemini;
mod llama_backend;
mod meeting;
mod models;
mod pipeline;
mod segmenter;
mod shell;
mod speaker;
mod subtitle;
mod translate_model;
mod translator;
mod translator_local;
mod ui;
mod updater;

use gpui::Application;

fn main() {
    diagnostics::init_tracing();
    diagnostics::install_panic_hook();

    if let Some(path) = std::env::args().find_map(|arg| {
        arg.strip_prefix("--translate-bench=")
            .map(std::borrow::ToOwned::to_owned)
    }) {
        run_translate_bench(&path);
        return;
    }
    if let Some(path) = std::env::args().find_map(|arg| {
        arg.strip_prefix("--asr-bench=")
            .map(std::borrow::ToOwned::to_owned)
    }) {
        run_asr_bench(&path);
        return;
    }

    let _instance_guard = match acquire_single_instance() {
        Some(guard) => guard,
        None => {
            tracing::info!("another timf instance is already running; focusing existing window");
            shell::notify_existing_instance();
            return;
        }
    };

    let config = config::AppConfig::load_or_default();
    tracing::info!(
        path = ?config::AppConfig::path(),
        "timf starting"
    );

    let initial_theme = config.theme;
    Application::new()
        .with_assets(assets::Assets)
        .run(move |cx| {
            gpui_component::init(cx);
            let appearance = cx.window_appearance();
            ui::theme::apply(initial_theme, appearance, cx);
            app::init(cx, config);
        });
}

/// Development-only benchmark: `timf.exe --asr-bench=<wav>` writes
/// `<wav>.out` with the selected ASR engine's transcript and timings.
fn run_asr_bench(path: &str) {
    let result = (|| -> anyhow::Result<String> {
        let config = config::AppConfig::load_or_default();
        let spec = asr_models::selected(config.asr.model.as_deref());
        anyhow::ensure!(
            asr_models::ready(&config.asr, spec),
            "selected ASR model is not downloaded"
        );
        let wave = sherpa_onnx::Wave::read(path).ok_or_else(|| anyhow::anyhow!("read wav"))?;
        anyhow::ensure!(wave.sample_rate() == 16000, "wav must be 16 kHz mono");
        let language = match config.asr.source_language {
            config::SourceLanguage::Auto => None,
            config::SourceLanguage::Korean => Some("ko".to_owned()),
            config::SourceLanguage::Japanese => Some("ja".to_owned()),
            config::SourceLanguage::English => Some("en".to_owned()),
        };
        let hotwords: Vec<String> = config
            .translate
            .glossary
            .iter()
            .map(|entry| entry.source.trim().to_owned())
            .filter(|source| !source.is_empty())
            .collect();
        let load_started = std::time::Instant::now();
        let recognizer = asr::Recognizer::new(
            spec,
            &config.asr,
            config.asr.num_threads,
            language,
            hotwords,
        )?;
        let load_ms = load_started.elapsed().as_millis();
        let started = std::time::Instant::now();
        let text = recognizer.transcribe(wave.samples())?;
        let decode_ms = started.elapsed().as_millis();
        let audio_seconds = wave.samples().len() as f64 / 16_000.0;
        Ok(format!(
            "# {} | {}\nload_ms={load_ms} decode_ms={decode_ms} audio_s={audio_seconds:.2} rtf={:.3}\n{text}\n",
            spec.id,
            spec.label,
            decode_ms as f64 / 1000.0 / audio_seconds
        ))
    })();
    let out_path = format!("{path}.out");
    match result {
        Ok(out) => {
            let _ = std::fs::write(&out_path, out);
        }
        Err(error) => {
            let _ = std::fs::write(&out_path, format!("error: {error:#}\n"));
        }
    }
}

/// Development-only benchmark: `timf.exe --translate-bench=<lines.txt>` writes
/// `<lines.txt>.out` with one `ms<TAB>source<TAB>translation` line per input.
fn run_translate_bench(path: &str) {
    let result = (|| -> anyhow::Result<String> {
        let config = config::AppConfig::load_or_default();
        let spec = translate_model::selected(config.translate.local_model.as_deref());
        let model = translate_model::model_path(config.translate.local_model_dir.as_deref(), spec);
        let text = std::fs::read_to_string(path)?;
        let lines: Vec<String> = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect();
        anyhow::ensure!(!lines.is_empty(), "no input lines");
        let started = std::time::Instant::now();
        let results = translator_local::translate_lines(
            &model,
            &config.translate.target_language,
            &config.translate.glossary,
            &lines,
        )?;
        let mut out = String::new();
        out.push_str(&format!(
            "# {}\n# {} lines in {} ms\n",
            model.display(),
            lines.len(),
            started.elapsed().as_millis()
        ));
        for (line, (translation, ms)) in lines.iter().zip(results) {
            out.push_str(&format!("{ms}\t{line}\t{translation}\n"));
        }
        Ok(out)
    })();
    let out_path = format!("{path}.out");
    match result {
        Ok(out) => {
            let _ = std::fs::write(&out_path, out);
        }
        Err(error) => {
            let _ = std::fs::write(&out_path, format!("error: {error:#}\n"));
        }
    }
}

#[cfg(windows)]
mod single_instance {
    use std::ffi::c_void;
    use std::ptr;

    const ERROR_ALREADY_EXISTS: u32 = 183;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateMutexW(
            attributes: *const c_void,
            initial_owner: i32,
            name: *const u16,
        ) -> *mut c_void;
        fn GetLastError() -> u32;
        fn CloseHandle(object: *mut c_void) -> i32;
    }

    pub struct Guard(*mut c_void);

    impl Drop for Guard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is an owned mutex handle returned by `CreateMutexW`.
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    pub fn acquire() -> Option<Guard> {
        let name: Vec<u16> = "Local\\timf_single_instance_v1"
            .encode_utf16()
            .chain(Some(0))
            .collect();
        // SAFETY: `name` is a NUL-terminated UTF-16 string and security attrs are null (defaults).
        let handle = unsafe { CreateMutexW(ptr::null(), 0, name.as_ptr()) };
        if handle.is_null() {
            // If mutex creation unexpectedly fails, allow startup rather than locking out the user.
            return Some(Guard(ptr::null_mut()));
        }
        // SAFETY: reads thread-local last error set by `CreateMutexW` immediately above.
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            // SAFETY: closes the duplicate handle before exiting.
            unsafe { CloseHandle(handle) };
            return None;
        }
        Some(Guard(handle))
    }
}

#[cfg(windows)]
fn acquire_single_instance() -> Option<single_instance::Guard> {
    single_instance::acquire()
}

#[cfg(not(windows))]
fn acquire_single_instance() -> Option<()> {
    Some(())
}
