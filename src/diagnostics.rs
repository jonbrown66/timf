//! Local diagnostic logging, panic capture, and sanitized environment summary.
//! No telemetry is transmitted; all files stay under `%APPDATA%\timf\logs\`.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LOG_FILES: usize = 7;

pub fn data_dir() -> Option<PathBuf> {
    if let Some(dir) = portable_data_dir() {
        return Some(dir);
    }
    std::env::var_os("APPDATA")
        .filter(|value| !value.is_empty())
        .map(|dir| PathBuf::from(dir).join("timf"))
}

/// Portable mode activates when a `portable` marker file sits next to `timf.exe`.
pub fn is_portable() -> bool {
    portable_data_dir().is_some()
}

fn portable_data_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    portable_dir_for_exe(dir)
}

fn portable_dir_for_exe(exe_dir: &Path) -> Option<PathBuf> {
    if exe_dir.join("portable").is_file() {
        Some(exe_dir.join("data"))
    } else {
        None
    }
}

pub fn models_dir() -> Option<PathBuf> {
    data_dir().map(|dir| dir.join("models"))
}

/// Collect directories that may hold downloaded models (managed, custom, or local `models/`).
fn managed_model_dirs(extra_dirs: &[&Path]) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push_unique = |candidate: PathBuf| {
        if !candidate.is_dir() {
            return;
        }
        let key = candidate
            .canonicalize()
            .unwrap_or_else(|_| candidate.clone());
        if !dirs.iter().any(|existing: &PathBuf| {
            existing.canonicalize().unwrap_or_else(|_| existing.clone()) == key
        }) {
            dirs.push(candidate);
        }
    };
    if let Some(dir) = models_dir() {
        push_unique(dir);
    }
    for extra in extra_dirs {
        push_unique(extra.to_path_buf());
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        push_unique(parent.join("models"));
    }
    push_unique(crate::models::resolve(Path::new("models")));
    dirs
}

/// Calculate `(total_bytes, part_file_count, part_bytes)` across known model folders.
pub fn model_disk_usage(extra_dirs: &[&Path]) -> (u64, usize, u64) {
    let mut total_bytes = 0u64;
    let mut part_files = 0usize;
    let mut part_bytes = 0u64;
    for dir in managed_model_dirs(extra_dirs) {
        scan_dir_usage(&dir, &mut total_bytes, &mut part_files, &mut part_bytes);
    }
    (total_bytes, part_files, part_bytes)
}

fn scan_dir_usage(dir: &Path, total_bytes: &mut u64, part_files: &mut usize, part_bytes: &mut u64) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let path = entry.path();
        if meta.is_dir() {
            scan_dir_usage(&path, total_bytes, part_files, part_bytes);
        } else if meta.is_file() {
            let len = meta.len();
            *total_bytes += len;
            if is_part_file(&path) {
                *part_files += 1;
                *part_bytes += len;
            }
        }
    }
}

fn is_part_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("part"))
}

/// Remove incomplete `*.part` downloads under managed model directories.
pub fn cleanup_part_files(extra_dirs: &[&Path]) -> (usize, u64) {
    let mut removed_files = 0usize;
    let mut freed_bytes = 0u64;
    for dir in managed_model_dirs(extra_dirs) {
        remove_part_files(&dir, &mut removed_files, &mut freed_bytes);
    }
    (removed_files, freed_bytes)
}

fn remove_part_files(dir: &Path, removed_files: &mut usize, freed_bytes: &mut u64) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            remove_part_files(&path, removed_files, freed_bytes);
        } else if meta.is_file() && is_part_file(&path) && fs::remove_file(&path).is_ok() {
            *removed_files += 1;
            *freed_bytes += meta.len();
        }
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * MIB;
    if bytes as f64 >= GIB {
        format!("{:.2} GB", bytes as f64 / GIB)
    } else if bytes as f64 >= MIB {
        format!("{:.1} MB", bytes as f64 / MIB)
    } else if bytes >= 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

pub fn logs_dir() -> Option<PathBuf> {
    data_dir().map(|dir| dir.join("logs"))
}

pub fn build_variant() -> &'static str {
    if cfg!(feature = "vulkan") {
        "Vulkan"
    } else {
        "CPU"
    }
}

/// Initialize tracing with optional daily file output under `%APPDATA%\timf\logs\`.
/// Falls back cleanly to stderr/stdout if the log directory cannot be opened.
pub fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("timf=info,info"));

    if let Some(dir) = logs_dir()
        && let Ok(writer) = open_daily_log(&dir)
    {
        prune_old_logs(&dir, MAX_LOG_FILES);
        let shared = Arc::new(Mutex::new(writer));
        let make_writer = move || SharedWriter(Arc::clone(&shared));
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_ansi(false)
            .with_target(false)
            .compact()
            .with_writer(make_writer)
            .try_init();
        return;
    }

    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .compact()
        .try_init();
}

/// Append unexpected panics to `crash.log` so release users (no console window)
/// can attach actionable context when filing an issue.
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(dir) = logs_dir() {
            let _ = fs::create_dir_all(&dir);
            let crash_path = dir.join("crash.log");
            if let Ok(mut file) = OpenOptions::new()
                .create(true)
                .append(true)
                .open(crash_path)
            {
                let stamp = unix_day_and_seconds();
                let location = info
                    .location()
                    .map(|loc| format!("{}:{}", loc.file(), loc.line()))
                    .unwrap_or_else(|| "unknown".to_owned());
                let payload = info
                    .payload()
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
                    .unwrap_or("non-string panic payload");
                let _ = writeln!(
                    file,
                    "[{} timf v{} ({})] panic at {}: {}",
                    stamp.1,
                    env!("CARGO_PKG_VERSION"),
                    build_variant(),
                    location,
                    payload
                );
            }
        }
        previous(info);
    }));
}

/// Build a sanitized plain-text summary safe to paste into a public GitHub issue.
/// Deliberately excludes API keys, endpoint query strings, and meeting content.
pub fn diagnostic_summary(config: &crate::config::AppConfig) -> String {
    let asr_spec = crate::asr_models::selected(config.asr.model.as_deref());
    let asr_ready = crate::asr_models::ready(&config.asr, asr_spec);
    let tr_spec = crate::translate_model::selected(config.translate.local_model.as_deref());
    let tr_ready =
        crate::translate_model::ready(config.translate.local_model_dir.as_deref(), tr_spec);
    let speaker_ready = crate::speaker::ready();
    let vulkan_forced_cpu = std::env::var_os("TIMF_CPU_ONLY").is_some();

    format!(
        "timf v{} ({}, portable={})\nOS: {} ({})\nASR: {} (ready={})\nTranslation: {:?} (local={}, ready={})\nSpeaker CAM++: ready={}\nTIMF_CPU_ONLY: {}\nConfig schema: {}\n",
        env!("CARGO_PKG_VERSION"),
        build_variant(),
        is_portable(),
        std::env::consts::OS,
        std::env::consts::ARCH,
        asr_spec.id,
        asr_ready,
        config.translate.mode,
        tr_spec.id,
        tr_ready,
        speaker_ready,
        vulkan_forced_cpu,
        config.schema_version,
    )
}

/// Open a local directory in Windows Explorer.
#[cfg(windows)]
#[allow(dead_code)]
pub fn open_directory(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    std::process::Command::new("explorer.exe")
        .arg(path)
        .spawn()
        .map(|_| ())
}

#[cfg(not(windows))]
#[allow(dead_code)]
pub fn open_directory(_path: &Path) -> io::Result<()> {
    Ok(())
}

fn open_daily_log(dir: &Path) -> io::Result<fs::File> {
    fs::create_dir_all(dir)?;
    let (day_key, _) = unix_day_and_seconds();
    let path = dir.join(format!("timf-{day_key}.log"));
    OpenOptions::new().create(true).append(true).open(path)
}

fn prune_old_logs(dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut logs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("timf-") && n.ends_with(".log"))
        })
        .collect();
    logs.sort();
    while logs.len() > keep {
        let oldest = logs.remove(0);
        let _ = fs::remove_file(oldest);
    }
}

fn unix_day_and_seconds() -> (String, u64) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = secs / 86_400;
    (format!("d{days}"), secs)
}

struct SharedWriter(Arc<Mutex<fs::File>>);

impl Write for SharedWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut guard = self
            .0
            .lock()
            .map_err(|_| io::Error::other("log mutex poisoned"))?;
        guard.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut guard = self
            .0
            .lock()
            .map_err(|_| io::Error::other("log mutex poisoned"))?;
        guard.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_summary_never_leaks_api_keys() {
        let mut config = crate::config::AppConfig::default();
        config.translate.api_key = Some("sk-secret-value-12345".to_owned());
        let summary = diagnostic_summary(&config);
        assert!(summary.contains(env!("CARGO_PKG_VERSION")));
        assert!(!summary.contains("sk-secret-value-12345"));
    }

    #[test]
    fn prunes_oldest_daily_logs() {
        let dir = std::env::temp_dir().join(format!("timf-log-prune-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for i in 10..15 {
            fs::write(dir.join(format!("timf-d{i}.log")), "ok").unwrap();
        }
        prune_old_logs(&dir, 3);
        let mut remaining: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        remaining.sort();
        assert_eq!(
            remaining,
            vec!["timf-d12.log", "timf-d13.log", "timf-d14.log"]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_portable_marker_and_cleans_part_files() {
        let dir = std::env::temp_dir().join(format!("timf-portable-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(portable_dir_for_exe(&dir), None);
        fs::write(dir.join("portable"), "").unwrap();
        assert_eq!(portable_dir_for_exe(&dir), Some(dir.join("data")));

        let models = dir.join("models");
        fs::create_dir_all(models.join("sub")).unwrap();
        fs::write(models.join("keep.onnx"), vec![0u8; 100]).unwrap();
        fs::write(models.join("sub").join("stale.part"), vec![0u8; 250]).unwrap();
        let mut total = 0;
        let mut parts = 0;
        let mut part_bytes = 0;
        scan_dir_usage(&models, &mut total, &mut parts, &mut part_bytes);
        assert_eq!((total, parts, part_bytes), (350, 1, 250));

        let mut removed = 0;
        let mut freed = 0;
        remove_part_files(&models, &mut removed, &mut freed);
        assert_eq!((removed, freed), (1, 250));
        assert!(models.join("keep.onnx").is_file());
        let _ = fs::remove_dir_all(&dir);
    }
}
