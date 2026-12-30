# Privacy Policy / 隐私声明

`timf` is designed to be **local-first** with **no telemetry, no analytics, and no hidden network traffic**.

## What Stays on Your Device

- **Audio & transcripts**: Captured WASAPI audio (system output and/or microphone) is processed in memory and never uploaded unless you explicitly configure a cloud ASR or translation API.
- **Speaker embeddings**: Optional CAM++ voiceprint vectors stay in memory for the current meeting session only. Speaker labels are anonymous (`Speaker 1`, `Speaker 2`, ...) and do not identify real-world individuals.
- **Saved data**: Configuration (`config.toml`), meeting sessions (`sessions/*.json`), downloaded models (`models/`), and local logs (`logs/`) are stored under `%APPDATA%\timf\`.
- **API keys**: Stored outside TOML configuration files in **Windows Credential Manager** (`timf/asr/api_key` and `timf/translation/api_key`). They are never written to logs or diagnostic summaries.

## When `timf` Connects to the Network

Network requests happen **only** on explicit user action or opt-in configuration:

1. **Model downloads**: Clicking download in Settings fetches pinned files from Hugging Face, hf-mirror, ModelScope, or GitHub Releases, verifying exact file size and SHA-256 hash.
2. **Custom cloud APIs**: When you configure an online ASR, translation, or summary service, only the audio/text needed for that request is sent to the URL you entered. Non-local endpoints must use HTTPS, and redirects are disabled so credentials are never forwarded.
3. **Update checks**: Clicking **Check for updates** under Settings → About queries `api.github.com/repos/jonbrown66/timf/releases/latest`. No background update check runs silently by default.

## Logs & Diagnostics

Because release builds hide the console window, daily logs (`timf-d*.log`, max 7 files) and unexpected panic records (`crash.log`) are written locally to `%APPDATA%\timf\logs\`. They do not intentionally include API keys or full audio payloads.

## Removing Your Data

To fully remove local data after closing `timf`:
1. Delete `%APPDATA%\timf\`.
2. Open **Windows Credential Manager → Windows Credentials** and remove any entries starting with `timf/`.
