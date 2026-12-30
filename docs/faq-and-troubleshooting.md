# FAQ & Troubleshooting

## Windows SmartScreen warns about an unrecognized app

Because `timf.exe` is currently an unsigned single-file Rust binary, Windows Defender SmartScreen may block it on first launch.

1. Verify the download matches `SHA256SUMS.txt` from the GitHub Release:
   ```powershell
   Get-FileHash .\timf.exe -Algorithm SHA256
   ```
2. Click **More info → Run anyway**.

## No subtitles appear when audio plays

- Check that the right audio source (**System audio / Loopback** and/or **Microphone**) is enabled and matches your active playback/input device.
- If you switched Bluetooth headsets or output devices while running, stop and restart capture (hot-plug auto-reconnect is planned for a future release).
- Verify your selected ASR model shows as ready in **Settings → Speech Recognition**, or test your custom API connection.

## Live overlay appears in Zoom / Teams / OBS screen sharing

Open **Settings → Subtitle Style** and turn on **Hide subtitles when sharing screen (Live)** (uses Windows `WDA_EXCLUDEFROMCAPTURE`, requires Windows 10 2004 / Build 19041 or newer).

## Vulkan build falls back to CPU or crashes

- Make sure your GPU driver is up to date (NVIDIA / AMD / Intel drivers provide `vulkan-1.dll`).
- To force CPU mode and confirm whether a driver issue is the cause:
  ```powershell
  $env:TIMF_CPU_ONLY = "1"
  .\timf.exe
  ```
- Open **Settings → About & Diagnostics** and copy the sanitized diagnostic summary along with the latest file in `%APPDATA%\timf\logs\` when opening an Issue.

## Model downloads are slow or fail

- Use the built-in mirror switcher during download (Hugging Face / hf-mirror / ModelScope).
- Check free disk space on the target drive (large models require 1–3 GB plus temporary overhead).
- Note: `TEN-VAD` falls back to `gh-proxy.com`, and `CAM++` supports `hf-mirror.com`, `GitHub`, and `Hugging Face` with SHA-256 verification.

## How do I control capture and the overlay?

Use the main toolbar buttons or right-click the **system tray icon** menu. Global hotkeys are intentionally not registered to avoid conflicts with other software.

## How do I completely uninstall or reset `timf`?

1. Quit `timf` from the system tray.
2. Delete `timf.exe` (and any local `models/` folder you placed next to it).
3. Delete `%APPDATA%\timf\` to remove config, saved meeting sessions, logs, and downloaded models.
4. *(Optional)* Remove saved API keys from **Windows Credential Manager → Windows Credentials** (`timf/asr/api_key` and `timf/translation/api_key`).
