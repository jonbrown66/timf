# Roadmap

公开演进计划（按优先级分层，欢迎在 [Discussions](https://github.com/jonbrown66/timf/discussions) 反馈或投票）：

## v0.1.0（首发）

- 实时双语字幕悬浮窗与会议工作台（Windows 10/11 x64）
- 本地 ASR（FireRedASR2 / Parakeet TDT v3 / Qwen3-ASR 0.6B & 1.7B）、TEN-VAD、HY-MT1.5 翻译与 CAM++ 声纹聚类
- 固定 SHA-256 的 ModelScope / HF 镜像 / GitHub 代理下载与磁盘空间预检
- 滚动日志、崩溃捕获、脱敏诊断摘要与手动版本检查
- 便携模式（同级 `portable` 标记文件）、开机自启开关、模型 `.part` 清理与副屏断开窗口回拉
- Markdown / SRT / VTT 导出与防共享屏幕隐藏（`WDA_EXCLUDEFROMCAPTURE`）
- CPU / Vulkan 双构建草稿 Release CI、来源证明与 `cargo-deny` 检查

## v0.2.x（公开期体验）

- 首次启动三步引导向导（选本地或云端 → 下载模型 → 采集与隐私告知）
- 音频设备热插拔监听与自动重连（`MMNotificationClient`）
- 单个模型删除与自定义目录迁移 UI
- 应用内一键恢复默认配置 / 清空本地数据（含凭据清理提醒）
- SignPath.io 免费开源代码签名申请与 WinGet / Scoop 清单收录

## 长期方向

- UI 国际化（中 / 英词表抽离）
- 浅色 / 跟随系统主题、高对比度与完整键盘导航
- 可复现多硬件性能基准页（RTF、首字延迟、内存/显存）
- 核心大模块拆分（`pipeline.rs`、`meeting_view.rs`、`settings.rs`、`overlay.rs`）
- 应用内自动下载 + 哈希校验 + 重启替换更新（需配套代码签名）
