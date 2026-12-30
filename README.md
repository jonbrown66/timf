# timf

[![CI](https://github.com/jonbrown66/timf/actions/workflows/ci.yml/badge.svg)](https://github.com/jonbrown66/timf/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/jonbrown66/timf?include_prereleases)](https://github.com/jonbrown66/timf/releases)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-0078D6.svg)](#build-and-package)

Real-time bilingual subtitle overlay and meeting transcription tool for Windows — built with Rust, GPUI, `sherpa-onnx`, and `llama.cpp`. Local speech recognition (FireRedASR2 / Parakeet TDT v3 / Qwen3-ASR), local HY-MT1.5 translation, optional cloud APIs, CAM++ speaker attribution, and Markdown / SRT / VTT export.

[中文文档 (README.zh-CN.md)](README.zh-CN.md) · [Landing Page](https://jonbrown66.github.io/timf/) · [Models & APIs](docs/models-and-apis.md) · [FAQ & Troubleshooting](docs/faq-and-troubleshooting.md) · [Privacy](PRIVACY.md)

<!-- Real screenshots captured from the desktop app -->
![Subtitle style settings](docs/images/settings-style.png)
![Speech recognition models](docs/images/settings-asr.png)
![Translation settings](docs/images/settings-translate.png)
![Settings tour GIF](docs/images/demo-tour.gif)

## Key Features

- **Live Subtitle Overlay**: Always-on-top, lockable transparent window with bilingual / translated / original-only modes, customizable typography/opacity/color, and optional screen-share hiding (`WDA_EXCLUDEFROMCAPTURE` on Windows 10 2004+).
- **Meeting Workbench**: Dual WASAPI capture (system loopback + microphone) with independent VAD, timeline records, pause/resume, atomic session persistence, search, inline retry/edit, history management, and Markdown / SRT / VTT export helpers.
- **Speech Recognition & Speakers**:
  - **Local ASR** via **TEN-VAD** (324 KB): **FireRedASR2 CTC INT8** (~740 MB, default zh/en), **Parakeet TDT 0.6B v3** (~640 MB, fast EN/EU with punctuation), or **Qwen3-ASR 0.6B / 1.7B** (multilingual & Chinese dialects).
  - **Custom Recognition API**: OpenAI-compatible `/v1/audio/transcriptions` (optional streaming), Gemini-compatible endpoints (including local loopback proxies), or audio-chat models. API keys stay in **Windows Credential Manager**.
  - **Speaker Attribution**: Optional local **3D-Speaker CAM++** (~27 MB, `sherpa-onnx`), anonymous and session-local, with rename, reassign, and merge support.
- **Translation & Meeting Notes**:
  - **Online API**: OpenAI Chat Completions compatible, SSE streaming, up to 50 glossary entries (`source=target`), HTTPS enforced for non-local hosts, keys stored in Windows Credential Manager (or `TIMF_API_KEY`).
  - **Local Translation**: **Tencent HY-MT1.5 1.8B** (`Q4_K_M` / `Q6_K` / `Q8_0` GGUF) via `llama.cpp` with native glossary/context support and optional Vulkan GPU acceleration with CPU fallback.
  - **Meeting Summary**: Chunked summaries covering key points, decisions, action items, and open questions using your configured translation API.
- **Diagnostics & Opt-in Updates**: Rolling daily logs under `%APPDATA%\timf\logs\`, crash capture to `crash.log`, sanitized diagnostic copy, and manual GitHub Releases version checking (never checks silently in the background by default).

## Download & SmartScreen Note

Prebuilt binaries will be published on the [Releases page](https://github.com/jonbrown66/timf/releases) without bundled models. Models download on demand inside Settings with fixed sizes, mirror probing, resume support, and SHA-256 verification.

Verify integrity after downloading:

```powershell
Get-FileHash .\timf.exe -Algorithm SHA256
```

> Unsigned single-file Rust binaries may trigger a **Windows Defender SmartScreen** warning on first launch. Verify the hash matches `SHA256SUMS.txt` from the release page, then select **More info → Run anyway**.

## Data Paths

All actions (start/stop, pause/resume, show/hide Live, lock/unlock, quit) are available from the main toolbar and the **system tray icon** menu. Global hotkeys have been removed to keep the app simple and avoid conflicts.

- Config: `%APPDATA%\timf\config.toml` (atomic write; invalid files backed up to `.corrupt.bak`)
- Sessions: `%APPDATA%\timf\sessions\<id>.json`
- Logs & crash report: `%APPDATA%\timf\logs\` (7 daily log files retained)
- Default model directory: `%APPDATA%\timf\models\` (development builds also detect `./models/`)

## Build and Package

**Runtime**: Windows 10 (1809 / Build 17763+) or Windows 11 x64 (`WDA_EXCLUDEFROMCAPTURE` requires Windows 10 2004+).
**Build requirements**: Rust stable 1.88+ (`x86_64-pc-windows-msvc`), CMake, `libclang` (`python -m pip install --user libclang`), and `git config --global core.longpaths true`.

```powershell
# Run app or jump directly to a settings tab (style / recognition / translation / about)
cargo run
cargo run -- --settings=translation

# Quality checks
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --all-targets --locked

# Package single-file CPU executable to dist/timf.exe
powershell -ExecutionPolicy Bypass -File scripts/package.ps1

# Package single-file Vulkan GPU executable (requires Vulkan SDK at build time)
powershell -ExecutionPolicy Bypass -File scripts/package.ps1 -Vulkan -VulkanSdk <path-to-vulkan-sdk>
```

> Vulkan builds accelerate Qwen3-ASR and local HY-MT1.5 translation using the system driver's Vulkan loader while remaining a single `timf.exe`. If no Vulkan loader/GPU is available or initialization fails, it falls back to CPU. Set `TIMF_CPU_ONLY=1` to force CPU mode when troubleshooting drivers.

**Developer benchmark flags**: `timf.exe --asr-bench=<wav>` and `timf.exe --translate-bench=<lines.txt>` write timing outputs to `<input>.out`. See [docs/models-and-apis.md](docs/models-and-apis.md) for details.

## License, Privacy & Security

- **Source code**: Dual-licensed under `MIT OR Apache-2.0` — see [LICENSE](LICENSE).
- **Third-party libraries & models**: Subject to their respective upstream licenses — see [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
- **Privacy**: Local-first design with no telemetry — see [PRIVACY.md](PRIVACY.md).
- **Security**: Please report vulnerabilities privately via GitHub Security Advisories — see [SECURITY.md](SECURITY.md).
- **Contributing**: See [CONTRIBUTING.md](CONTRIBUTING.md) and [ARCHITECTURE.md](ARCHITECTURE.md).
