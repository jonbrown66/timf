<div align="center">

<img src="assets/app-icon.png" alt="timf icon" width="76" />

# timf

Real-time bilingual subtitle overlay and meeting transcription tool for Windows.

[![CI](https://github.com/jonbrown66/timf/actions/workflows/ci.yml/badge.svg)](https://github.com/jonbrown66/timf/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/jonbrown66/timf?include_prereleases)](https://github.com/jonbrown66/timf/releases)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-0078D6.svg)](#build-and-package)

[中文文档](README.zh-CN.md) · [Landing Page](https://jonbrown66.github.io/timf/) · [Models & APIs](docs/models-and-apis.md) · [FAQ](docs/faq-and-troubleshooting.md) · [Privacy](PRIVACY.md) · [Roadmap](ROADMAP.md)

</div>

## Preview

| Live Tour | Subtitle Style | Speech Recognition | Translation |
| :---: | :---: | :---: | :---: |
| <img src="docs/images/demo-tour.gif" alt="timf UI tour" width="210" /> | <img src="docs/images/settings-style.png" alt="Subtitle style settings" width="210" /> | <img src="docs/images/settings-asr.png" alt="Speech recognition settings" width="210" /> | <img src="docs/images/settings-translate.png" alt="Translation settings" width="210" /> |

## Features

- **Live Subtitle Overlay**: Always-on-top, lockable transparent window with bilingual / translated / original-only modes, customizable font size, **background transparency**, text color, and optional screen-share hiding (`WDA_EXCLUDEFROMCAPTURE` on Windows 10 2004+).
- **Light, Dark & System Themes**: Switch instantly between Dark, Light, and System appearance under **Settings → Subtitle Style**, with an adaptive top-tab layout.
- **Speech Recognition**:
  - **Local ASR** with **TEN-VAD** (324 KB): **FireRedASR2 CTC INT8** (~740 MB, default zh/en), **Parakeet TDT 0.6B v3** (~640 MB, fast EN/EU with punctuation), or **Qwen3-ASR 0.6B / 1.7B** (multilingual & dialects).
  - **Custom API**: OpenAI-compatible `/v1/audio/transcriptions` (optional streaming), Gemini-compatible endpoints (including local loopback proxies), or audio-chat models. API keys stay in **Windows Credential Manager**.
- **Translation & Export**:
  - **Online API**: OpenAI Chat Completions compatible with SSE streaming, up to 50 glossary entries (`source=target`), HTTPS enforced for non-local hosts.
  - **Local Translation**: **Tencent HY-MT1.5 1.8B** (`Q4_K_M` / `Q6_K` / `Q8_0` GGUF) via `llama.cpp` with optional Vulkan acceleration and CPU fallback.
  - **Meeting Workbench**: Dual WASAPI capture (system loopback + microphone), atomic session persistence, search, inline edit/retry, optional CAM++ speaker attribution (~27 MB, session-local), summaries, and Markdown / SRT / VTT export.
- **Desktop Friendly & Diagnostics**: Taskbar button preserved when minimizing or switching to Live, runtime monitor-disconnect clamping, optional launch on startup, portable mode (place a `portable` file next to `timf.exe`), daily rolling logs, crash capture, disk usage & `.part` cleanup, and opt-in update checks.

## Controls

All actions (start/stop, pause/resume, show/hide Live, lock/unlock, quit) are available directly from the main toolbar and the **system tray menu**. Global hotkeys are intentionally removed to avoid conflicts with other software.

## Download & Integrity

Prebuilt binaries are published on [Releases](https://github.com/jonbrown66/timf/releases) without bundled models. Models download on demand inside Settings with pinned revisions, verified mirrors (`ModelScope` / `hf-mirror` / `GitHub` / `Hugging Face`), disk space checks, resume support, and SHA-256 verification.

```powershell
Get-FileHash .\timf.exe -Algorithm SHA256
```

> Unsigned single-file Rust binaries may trigger **Windows Defender SmartScreen** on first launch. Verify the hash matches `SHA256SUMS.txt` from the release page, then choose **More info → Run anyway**.

## Data Paths

- Config: `%APPDATA%\timf\config.toml` (atomic write, `.corrupt.bak` backup on parse failure)
- Sessions: `%APPDATA%\timf\sessions\<id>.json`
- Logs & crash capture: `%APPDATA%\timf\logs\` (7 daily log files retained)
- Models: `%APPDATA%\timf\models\` (development builds also detect `./models/`)
- Portable mode: create an empty file named `portable` next to `timf.exe` to store all data in `.\data\`

## Build and Package

**Runtime**: Windows 10 (1809+) or Windows 11 x64 (`WDA_EXCLUDEFROMCAPTURE` requires Windows 10 2004+).
**Build requirements**: Rust stable 1.88+ (`x86_64-pc-windows-msvc`), CMake, `libclang` (`python -m pip install --user libclang`), and `git config --global core.longpaths true`.

```powershell
# Run or open a specific settings tab (style / recognition / translation / about)
cargo run
cargo run -- --settings=translation

# Quality checks
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --all-targets --locked

# Package single-file CPU executable (dist/timf.exe)
powershell -ExecutionPolicy Bypass -File scripts/package.ps1

# Package single-file Vulkan GPU executable (requires Vulkan SDK at build time)
powershell -ExecutionPolicy Bypass -File scripts/package.ps1 -Vulkan -VulkanSdk <path-to-vulkan-sdk>
```

> Set `TIMF_CPU_ONLY=1` to force CPU inference when troubleshooting GPU drivers. Benchmark flags: `--asr-bench=<wav>` and `--translate-bench=<lines.txt>` — see [docs/models-and-apis.md](docs/models-and-apis.md).

## License, Privacy & Security

- **License**: Dual-licensed under `MIT OR Apache-2.0` — see [LICENSE](LICENSE) and [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
- **Privacy**: Local-first, zero telemetry — see [PRIVACY.md](PRIVACY.md).
- **Security**: Report vulnerabilities privately via GitHub Security Advisories — see [SECURITY.md](SECURITY.md).
- **Contributing**: See [CONTRIBUTING.md](CONTRIBUTING.md) and [ARCHITECTURE.md](ARCHITECTURE.md).
