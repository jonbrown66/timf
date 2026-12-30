# timf

[![CI](https://github.com/jonbrown66/timf/actions/workflows/ci.yml/badge.svg)](https://github.com/jonbrown66/timf/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/jonbrown66/timf?include_prereleases)](https://github.com/jonbrown66/timf/releases)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-0078D6.svg)](#构建与打包)

Windows 实时双语字幕与会议记录工具：内置本地语音识别（FireRedASR2 / Parakeet TDT v3 / Qwen3-ASR）、本地 HY-MT1.5 翻译与 CAM++ 声纹聚类，可选自定义云端识别和翻译 API，支持会中搜索、单句重试编辑、会议纪要与 Markdown / SRT / VTT 导出。

[English (README.md)](README.md) · [落地页](https://jonbrown66.github.io/timf/) · [模型与 API 指南](docs/models-and-apis.md) · [常见问题与排查](docs/faq-and-troubleshooting.md) · [隐私声明](PRIVACY.md)

<!-- 实机录屏截图与演示动图 -->
![字幕样式设置](docs/images/settings-style.png)
![语音识别模型](docs/images/settings-asr.png)
![翻译设置](docs/images/settings-translate.png)
![操作演示动图](docs/images/demo-tour.gif)

---

## 核心特性

- **Live 实时字幕**：独立置顶、可锁定位置与尺寸的透明字幕窗，支持双语/纯中文/纯原文模式、自定义字号/不透明度/颜色、多行回显，以及共享屏幕时隐藏字幕开关（Windows 10 2004+）。
- **会议工作台**：WASAPI Loopback（电脑声音）+ 麦克风双路独立 VAD 采集，按时间轴汇总、暂停/继续、原子持久化、历史管理（重开、单条删除、清空）与纪要生成。
- **语音识别与声纹**：
  - **本地识别**：**TEN-VAD** 低延迟切段（324 KB），可选 **FireRedASR2 CTC INT8**（约 740 MB，中英口音默认推荐）、**Parakeet TDT 0.6B v3**（约 640 MB，英文/欧语极速自带标点）或 **Qwen3-ASR 0.6B / 1.7B**（多语/方言最高精度）。
  - **自定义识别 API**：在「设置 → 语音识别」填写服务 URL、模型 ID 与可选 API Key，自动匹配 Gemini 兼容接口（含本机回环代理）、音频对话模型或 OpenAI 兼容 `/v1/audio/transcriptions` 服务；Key 存于 Windows 凭据管理器。
  - **说话人归属**：可选 **3D-Speaker CAM++ 中英高级版**（约 27 MB，`sherpa-onnx` 本地推理），仅在当前会话内匿名聚类，支持改名、单条修正与合并。
- **翻译与纪要**：
  - **在线 API**：兼容 OpenAI Chat Completions，SSE 流式输出，支持术语表（最多 50 条，`原文=译文`）；非本地/局域网地址强制 HTTPS，API Key 存于 Windows 凭据管理器（也支持 `TIMF_API_KEY` 环境变量）。
  - **本地翻译**：内置 **Tencent HY-MT1.5 1.8B**（`Q4_K_M` / `Q6_K` / `Q8_0` GGUF）via `llama.cpp`，原生支持术语表与上下文翻译，Vulkan 构建按需使用 GPU 并在异常时回退 CPU。
  - **会后纪要**：基于已配置的翻译 API 自动分块整理要点、决定、待办与未决问题。
- **可排查性与按需更新**：滚动日志文件与崩溃捕获位于 `%APPDATA%\timf\logs\`；「设置 → 关于与诊断」支持手动检查 GitHub Releases 更新、复制脱敏诊断信息与快捷打开数据/日志目录（默认不后台静默联网）。

---

## 模型、数据路径与校验

发布包不含模型，可在设置中按需点击下载（固定尺寸与 SHA-256 校验、磁盘空间预检、断点续传与测速换源，不后台静默联网）。

- 配置文件：`%APPDATA%\timf\config.toml`（原子写入，损坏自动备份为 `.corrupt.bak`）
- 会议记录：`%APPDATA%\timf\sessions\<id>.json`
- 日志与崩溃记录：`%APPDATA%\timf\logs\`（最多保留 7 天日日志 + `crash.log`）
- 默认模型目录：`%APPDATA%\timf\models\`（开发期也可放在项目 `models/`）

**控制方式**：所有常用操作（开始/停止、暂停/继续、显示/隐藏 Live、锁定/解锁位置、退出）均可通过主界面或系统托盘菜单操作（已移除全局快捷键，避免与其他软件冲突）。

> **SmartScreen 提示**：未签名的单文件可执行程序首次运行可能触发 Windows Defender SmartScreen。请先用 `Get-FileHash .\timf.exe -Algorithm SHA256` 核对 `SHA256SUMS.txt`，确认一致后点击「更多信息 → 仍要运行」。

---

## 构建与打包

**运行要求**：Windows 10 (1809 / Build 17763+) / Windows 11 x64（防共享屏幕隐藏需 Windows 10 2004+）。
**构建依赖**：Rust stable 1.88+ (`x86_64-pc-windows-msvc`)、CMake、`libclang`（`python -m pip install --user libclang`），并启用 `git config --global core.longpaths true`。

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

# 打包 Vulkan GPU 单文件版（构建端需要官方 Vulkan SDK；运行端使用显卡驱动自带 Vulkan）
powershell -ExecutionPolicy Bypass -File scripts/package.ps1 -Vulkan -VulkanSdk <你的 Vulkan SDK 路径>
```

Vulkan 版本会为 Qwen3-ASR 与本地翻译（HY-MT1.5 1.8B）自动启用可用 GPU；无 Vulkan loader、无可用显卡或初始化失败时回退 CPU。排查驱动或显存问题时可设置 `TIMF_CPU_ONLY=1` 强制走 CPU。

> **开发基准参数**：`timf.exe --asr-bench=<wav>` 与 `timf.exe --translate-bench=<lines.txt>` 会将耗时与结果写入 `<input>.out`，详见 [docs/models-and-apis.md](docs/models-and-apis.md)。

---

## 许可、隐私与安全

- **源码**：`MIT OR Apache-2.0` 双许可，详见 [LICENSE](LICENSE)。
- **第三方与模型**：静态链接依赖及按需下载模型受各自原许可约束，详见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。
- **隐私政策**：无遥测、本地优先，详见 [PRIVACY.md](PRIVACY.md)。
- **安全反馈**：请通过 GitHub Security Advisories 私下提交漏洞，详见 [SECURITY.md](SECURITY.md)。
- **参与贡献**：见 [CONTRIBUTING.md](CONTRIBUTING.md) 与 [ARCHITECTURE.md](ARCHITECTURE.md)。
