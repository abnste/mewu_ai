# MewuAI 1.3.0

- 修复贴图窗口关闭后仍占用名额的问题。单个异常对象不再影响其余贴图显示，视频读取与图片加载分开处理。
- 无痕提取后可接着框选下一处，已提取的对象仍可移动。
- 录屏预览区分已播放、保留和裁掉的片段，增强播放指针的对比度。
- 翻译时合并同一张图中的重复文本，保留各自位置，改善进度反馈和译文解析。
- 优化 Agent 的连接复用和错误提示。仅在建立连接失败且尚未发送请求时重试一次。
- 修正 Windows 高缩放下共享选区的物理坐标处理。

保留现有配置、会话与插件数据。

## Downloads

- Windows x64: installer or portable ZIP.
- macOS Apple Silicon: DMG; the app archive is used by automatic updates.
- Linux x64: AppImage.

## Changes

- Reclaim stale pin slots, isolate invalid objects and keep video transfers from blocking image loads.
- Keep seamless extraction active for consecutive selections.
- Improve contrast for played, retained and trimmed video ranges and the playhead.
- Translate repeated text once per image, preserve its positions and improve progress reporting and response parsing.
- Reuse Agent connections and clarify errors. Retry once only if connection establishment fails before dispatch.
- Correct shared region coordinates on scaled Windows displays.

Existing settings, conversations and plugin data are retained.
