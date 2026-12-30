# Architecture Overview

`timf` is a single-binary Windows desktop application written in Rust with GPUI (`gpui-component`).

## Audio & Data Pipeline

```text
WASAPI (System Loopback + Mic)
  └─> src/audio.rs            (capture + resample to 16 kHz mono)
        └─> src/segmenter.rs  (TEN-VAD segmentation)
              └─> src/pipeline.rs
                    ├─> src/asr.rs / asr_api.rs / gemini.rs / ant_ling.rs  (transcription)
                    ├─> src/speaker.rs                                      (optional CAM++ clustering)
                    ├─> src/translator.rs / translator_local.rs             (translation)
                    └─> src/ui/overlay.rs ──> src/ui/live.rs & src/ui/meeting_view.rs
                                                └─> src/meeting.rs (atomic JSON snapshots + export)
```

## Module Map

| Area | Key Files | Responsibility |
| --- | --- | --- |
| Entry & Lifecycle | `src/main.rs`, `src/app.rs`, `src/shell.rs` | Single-instance mutex, window bounds & Win32 styles, `WDA_EXCLUDEFROMCAPTURE`, tray icon (`TaskbarCreated`), global hotkeys |
| Config & Secrets | `src/config.rs`, `src/credentials.rs` | Atomic TOML config with `schema_version`, legacy migration, Windows Credential Manager storage |
| Models & Downloads | `src/download.rs`, `src/asr_models.rs`, `src/translate_model.rs`, `src/speaker.rs`, `src/models.rs` | Multi-connection resumable downloader, mirror probing, disk-space pre-check, SHA-256 verification |
| Audio & Inference | `src/audio.rs`, `src/segmenter.rs`, `src/asr.rs`, `src/llama_backend.rs`, `src/translator_local.rs`, `src/pipeline.rs` | WASAPI capture, TEN-VAD, `sherpa-onnx` ASR/CAM++, `llama.cpp` Qwen3-ASR & HY-MT1.5 (CPU/Vulkan) |
| Cloud Backends | `src/asr_api.rs`, `src/gemini.rs`, `src/ant_ling.rs`, `src/cloud_audio.rs`, `src/translator.rs` | HTTPS-enforced, redirect-disabled streaming API clients with shared SSE & WAV helpers |
| Sessions & Export | `src/meeting.rs`, `src/ui/session.rs` | Atomic session snapshots, chunked meeting summaries, Markdown / SRT / VTT export |
| UI Views | `src/ui/overlay.rs`, `src/ui/live.rs`, `src/ui/meeting_view.rs`, `src/ui/settings.rs` | Coordinator overlay state, floating Live caption window, meeting workbench, Settings & About/Diagnostics |
| Observability & Updates | `src/diagnostics.rs`, `src/updater.rs` | Rolling daily file logs, panic hook (`crash.log`), sanitized diagnostic summary, opt-in GitHub Releases check |

## Threading & Safety Notes

- UI runs on the GPUI main thread; audio capture, inference, downloads, meeting summaries, and update checks run on dedicated worker threads communicating through bounded `async-channel` queues.
- Win32 FFI (`unsafe`) is concentrated in `src/shell.rs`, `src/app.rs`, `src/credentials.rs`, `src/main.rs`, and `src/download.rs`.
- Several UI/pipeline modules (`pipeline.rs`, `meeting_view.rs`, `settings.rs`, `overlay.rs`, `download.rs`) are large; future PRs should prefer extracting cohesive helpers rather than expanding monolithic functions.
