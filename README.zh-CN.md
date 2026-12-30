<div align="center">

<img src="assets/app-icon.png" alt="timf 图标" width="76" />

# timf

Windows 实时双语字幕悬浮窗与会议转写工具，音频默认留在本机。

[![CI](https://github.com/jonbrown66/timf/actions/workflows/ci.yml/badge.svg)](https://github.com/jonbrown66/timf/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/jonbrown66/timf?include_prereleases)](https://github.com/jonbrown66/timf/releases)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-0078D6.svg)](#构建与打包)

[English](README.md) · [落地页](https://jonbrown66.github.io/timf/) · [模型与 API 指南](docs/models-and-apis.md) · [常见问题](docs/faq-and-troubleshooting.md) · [隐私声明](PRIVACY.md) · [路线图](ROADMAP.md)

</div>

## 界面预览

| 操作演示 | 字幕样式 | 语音识别 | 翻译设置 |
| :---: | :---: | :---: | :---: |
| <img src="docs/images/demo-tour.gif" alt="timf 操作演示" width="210" /> | <img src="docs/images/settings-style.png" alt="字幕样式设置" width="210" /> | <img src="docs/images/settings-asr.png" alt="语音识别设置" width="210" /> | <img src="docs/images/settings-translate.png" alt="翻译设置" width="210" /> |

## 核心功能

- **实时双语字幕悬浮窗**：置顶、可锁定位置与尺寸，支持中文/双语/原文切换、字号与**背景透明度**调节、自定义文字颜色，以及共享屏幕时隐藏字幕（Windows 10 2004+）。
- **深浅色与跟随系统主题**：在「设置 → 字幕样式」实时切换**深色 / 浅色 / 跟随系统**，顶部横向标签栏自适应不同窗口宽度。
- **语音识别**：
  - **本地模型**（搭配 324 KB **TEN-VAD**）：**FireRedASR2 CTC INT8**（约 740 MB，中英口音默认推荐）、**Parakeet TDT 0.6B v3**（约 640 MB，英文/欧语极速自带标点）或 **Qwen3-ASR 0.6B / 1.7B**（多语/方言最高精度）。
  - **自定义识别 API**：支持 OpenAI 兼容 `/v1/audio/transcriptions`、Gemini 兼容接口（含本机回环代理）与音频对话模型，Key 存在 **Windows 凭据管理器**。
- **翻译与导出**：
  - **在线 API**：兼容 OpenAI Chat Completions，SSE 流式输出，支持术语表（最多 50 条，`原文=译文`），非本地地址强制 HTTPS。
  - **本地翻译**：内置 **Tencent HY-MT1.5 1.8B**（`Q4_K_M` / `Q6_K` / `Q8_0` GGUF）via `llama.cpp`，Vulkan 构建支持 GPU 加速并在异常时回退 CPU。
  - **会议工作台**：WASAPI 系统声 + 麦克风双路采集、原子持久化、搜索编辑、可选声纹归属（CAM++ 约 27 MB，仅会话内匿名聚类）、会后纪要与 Markdown / SRT / VTT 导出。
- **桌面体验与排障**：保留任务栏窗口图标、切到 Live 时最小化到任务栏、副屏断开自动拉回主屏、开机自动启动开关、便携模式（同级放 `portable` 文件）、滚动日志与崩溃捕获、模型体积统计与 `.part` 残留清理、可选启动检查更新。

## 控制方式

所有操作（开始/停止、暂停/继续、显示/隐藏 Live、锁定/解锁位置、退出）均通过主界面工具栏或右下角系统托盘菜单完成。为避免与其他软件冲突，已移除全局快捷键。

## 下载与校验

发布包可在 [Releases](https://github.com/jonbrown66/timf/releases) 获取（不含模型）。模型在设置页按需下载，锁定版本与 SHA-256，支持 `ModelScope` / `hf-mirror` / `GitHub` / `Hugging Face` 多源测速与断点续传。

```powershell
Get-FileHash .\timf.exe -Algorithm SHA256
```

> 未签名的单文件程序首次运行可能触发 **Windows Defender SmartScreen**。核对 `SHA256SUMS.txt` 一致后，点「更多信息 → 仍要运行」即可。

## 数据目录

- 配置文件：`%APPDATA%\timf\config.toml`（原子写入，损坏自动备份为 `.corrupt.bak`）
- 会议记录：`%APPDATA%\timf\sessions\<id>.json`
- 日志与崩溃记录：`%APPDATA%\timf\logs\`（保留 7 天日日志与 `crash.log`）
- 模型目录：`%APPDATA%\timf\models\`（开发期也会检测 `./models/`）
- 便携模式：在 `timf.exe` 同级创建名为 `portable` 的空文件，全部数据将存放在 `.\data\`

## 构建与打包

**运行环境**：Windows 10 (1809+) / Windows 11 x64（防共享屏幕隐藏需 Windows 10 2004+）。
**构建依赖**：Rust stable 1.88+（`x86_64-pc-windows-msvc`）、CMake、`libclang`（`python -m pip install --user libclang`），并开启 `git config --global core.longpaths true`。

```powershell
# 运行 / 直接打开指定设置页（style / recognition / translation / about）
cargo run
cargo run -- --settings=translation

# 检查与测试
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --all-targets --locked

# 打包 CPU 单文件版（输出到 dist/timf.exe）
powershell -ExecutionPolicy Bypass -File scripts/package.ps1

# 打包 Vulkan GPU 单文件版（构建端需要官方 Vulkan SDK）
powershell -ExecutionPolicy Bypass -File scripts/package.ps1 -Vulkan -VulkanSdk <Vulkan SDK 路径>
```

> 排查显卡驱动问题时可设置 `TIMF_CPU_ONLY=1` 强制使用 CPU。基准测试参数：`--asr-bench=<wav>` 与 `--translate-bench=<lines.txt>`，详见 [docs/models-and-apis.md](docs/models-and-apis.md)。

## 许可、隐私与安全

- **开源协议**：`MIT OR Apache-2.0` 双许可，详见 [LICENSE](LICENSE) 与 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。
- **隐私政策**：本地优先、零遥测，详见 [PRIVACY.md](PRIVACY.md)。
- **安全反馈**：通过 GitHub Security Advisories 私下提交漏洞，详见 [SECURITY.md](SECURITY.md)。
- **参与贡献**：见 [CONTRIBUTING.md](CONTRIBUTING.md) 与 [ARCHITECTURE.md](ARCHITECTURE.md)。
