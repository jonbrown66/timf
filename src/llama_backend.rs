//! Process-wide llama.cpp backend shared by translation and ASR models.
//!
//! The GPU backend is Vulkan: it adds no redistributable DLLs, because the
//! loader and driver are already installed with the graphics driver. CUDA was
//! rejected for delivery size: Windows has no static cuBLAS, so it would add
//! roughly 770 MB to the package.

use std::sync::{Mutex, OnceLock};

use anyhow::{Context as _, Result};
use llama_cpp_2::llama_backend::LlamaBackend;

fn cpu_only_env() -> bool {
    std::env::var_os("TIMF_CPU_ONLY").is_some_and(|value| {
        let trimmed = value.to_string_lossy();
        let trimmed = trimmed.trim();
        !trimmed.is_empty() && trimmed != "0" && !trimmed.eq_ignore_ascii_case("false")
    })
}

/// GPU is optional: a missing loader, missing GPU or CPU-only diagnostics all
/// fall back to the CPU backend.
pub(crate) fn gpu_enabled() -> bool {
    if !cfg!(feature = "vulkan") || cpu_only_env() {
        return false;
    }
    llama_cpp_2::list_llama_ggml_backend_devices()
        .iter()
        .any(|device| {
            device.backend == "Vulkan"
                && matches!(
                    device.device_type,
                    llama_cpp_2::LlamaBackendDeviceType::Gpu
                        | llama_cpp_2::LlamaBackendDeviceType::IntegratedGpu
                )
        })
}

#[cfg(feature = "vulkan")]
fn prepare_vulkan() -> Result<()> {
    use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    use windows::core::w;

    unsafe extern "C" {
        fn _putenv_s(name: *const std::ffi::c_char, value: *const std::ffi::c_char) -> i32;
    }

    let cpu_only = cpu_only_env();
    // The loader is delay-loaded, so probe the system copy before ggml builds
    // its static backend registry. The handle stays for the process lifetime.
    // SAFETY: `vulkan-1.dll` is loaded from System32 only as a read-only availability probe.
    let loader_available = !cpu_only
        && unsafe { LoadLibraryExW(w!("vulkan-1.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
            .is_ok();
    if !loader_available {
        // ggml reads getenv through the static CRT, not Rust's Win32 environment.
        // SAFETY: both arguments are static NUL-terminated C string literals.
        let status = unsafe { _putenv_s(c"GGML_DISABLE_VULKAN".as_ptr(), c"1".as_ptr()) };
        anyhow::ensure!(status == 0, "无法禁用 Vulkan 后端：{status}");
        tracing::info!(cpu_only, "Vulkan unavailable; using CPU backend");
    }
    Ok(())
}

/// llama.cpp can only be initialized once; workers created while a previous
/// generation is shutting down reuse the handle.
pub(crate) fn shared() -> Result<&'static LlamaBackend> {
    static BACKEND: OnceLock<LlamaBackend> = OnceLock::new();
    static LOCK: Mutex<()> = Mutex::new(());
    if let Some(backend) = BACKEND.get() {
        return Ok(backend);
    }
    let _guard = LOCK.lock().unwrap();
    if let Some(backend) = BACKEND.get() {
        return Ok(backend);
    }
    #[cfg(feature = "vulkan")]
    prepare_vulkan()?;
    let backend = LlamaBackend::init().context("初始化 llama.cpp 后端失败")?;
    Ok(BACKEND.get_or_init(|| backend))
}
