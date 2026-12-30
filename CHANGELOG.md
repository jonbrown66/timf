# Changelog

All notable changes to `timf` will be documented in this file.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added
- Bilingual documentation (`README.md` and `README.zh-CN.md`), `PRIVACY.md`, `SECURITY.md`, `CONTRIBUTING.md`, `CODE_OF_CONDUCT.md`, `ARCHITECTURE.md`, and `docs/`.
- Local rolling file logging (`%APPDATA%\timf\logs\`, 7 daily files) and panic capture (`crash.log`) in `src/diagnostics.rs`.
- Opt-in GitHub Releases version checker in `src/updater.rs` (manual trigger only by default).
- Settings **About & Diagnostics** tab (`src/ui/settings.rs`) with version/build info, update check, sanitized diagnostic copy, and quick links to logs/data folders.
- Optional **Hide Live overlay from screen sharing** toggle (`WDA_EXCLUDEFROMCAPTURE` on Windows 10 2004+).
- Subtitle export helpers `export_srt` and `export_vtt` in `src/meeting.rs`.
- Pre-download disk-space check (`GetDiskFreeSpaceExW`) in `src/download.rs`.
- `schema_version` field on `AppConfig` for future safe config migrations.
- Static landing page (`site/`) and GitHub Release workflow (`.github/workflows/release.yml`).

### Changed
- Neutralized local proxy naming and messages in `src/gemini.rs` to avoid coupling to any personal proxy tool.
- Replaced hardcoded `"timf/0.1"` download `User-Agent` headers with `CARGO_PKG_VERSION`.
- Aligned `app.rc` product metadata casing to `timf`.

## [0.1.0] - Initial Open-Source Release

- Real-time bilingual subtitle overlay and dual-channel WASAPI meeting workbench for Windows.
- Local ASR (TEN-VAD + FireRedASR2 / Parakeet TDT v3 / Qwen3-ASR 0.6B & 1.7B) and optional custom ASR APIs.
- Local translation (Tencent HY-MT1.5 1.8B GGUF via `llama.cpp`, CPU / Vulkan) and OpenAI-compatible online APIs.
- Session-local CAM++ speaker attribution and Markdown export / meeting summaries.
