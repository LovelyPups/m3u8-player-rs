# M3U8 播放器 · 设计文档

- 版本：v1.1（as-built）
- 日期：2026-12-14
- 技术栈：Rust + GPUI Kit + FFmpeg（LGPL 动态链接）+ cpal
- 仓库：本目录即为独立工程根（原位于 `m3u8-player/rust/`）

---

## 1. 背景与目标

将原 Electron + React/hls.js 播放器重写为原生桌面应用，目标：

1. **功能对齐**：播放列表、URL 播放、HLS 点播/直播、下载/缓存、自绘控制条。
2. **更小更轻**：无 Electron 运行时；FFmpeg 仅动态链接解码相关 DLL/so。
3. **可维护**：单 crate、模块分层、后台与 UI 经 channel 通信。

当前主验证平台为 **Windows x64**；Linux 构建依赖与打包流程已在文档与脚本中预留（见 README）。

---

## 2. 总体架构

```
┌─────────────────────────────────────────────────────────────┐
│  UI（gpui-kit）                                              │
│  Header · VideoStage · ControlBar · SidePanel · BottomBar   │
├─────────────────────────────────────────────────────────────┤
│  AppState（单一事实来源）+ RootView Actions / 快捷键          │
├────────────────────────────┬────────────────────────────────┤
│  PlayerEngine              │  DownloadManager               │
│  demux / decode / present  │  解析 · 并发下载 · 合并 · 历史  │
│  cpal 主时钟 · 预取代理     │  AES-128 · master→media        │
└────────────────────────────┴────────────────────────────────┘
```

### 2.1 模块结构

```
src/
├── main.rs              # 入口、窗口、--smoke 冒烟
├── app.rs               # 根视图、同步引擎、快捷键 Actions
├── state.rs             # 播放/列表/下载/toast 状态
├── playlist.rs          # txt 列表解析（名称,url）
├── ui/                  # 界面组件
├── player/
│   ├── engine.rs        # 打开/seek/事件；后台 open 避免卡 UI
│   ├── prefetch.rs      # 磁盘缓存 + 本地代理 + 60s/直播滑窗预取
│   ├── audio.rs         # cpal 输出 + 环形缓冲
│   ├── clock.rs         # 音频主时钟
│   └── frame.rs         # BGRA 帧
└── download/
    ├── http.rs          # 默认头、重定向、超时、解压
    ├── m3u8.rs          # master/media、EXTINF、KEY、MAP
    ├── pipeline.rs      # 下载任务管线
    └── history.rs       # downloads.json 持久化
```

### 2.2 播放线程模型

| 线程 | 职责 |
|------|------|
| UI（GPUI） | 渲染、输入；禁止同步网络/重预热 |
| player-open | 预取启动 + 会话装配（不堵 UI） |
| demux | 打开源、读包、seek/EOS；失败可回退源站 URL |
| video-decode | 解码 + swscale → BGRA |
| audio-decode | 解码 + swresample → 环形缓冲 |
| present / ticker | 按主时钟呈帧、上报 Position |
| cpal | 音频回调推进时钟 |
| prefetch-proxy / worker | 本地代理命中缓存；滑动窗口预取 |

原则：后台不直接改 UI；事件经 `async_channel` → 主线程 `notify`。

### 2.3 预取（HLS）

1. 改写 playlist：分片/KEY/MAP → `http://127.0.0.1:<port>/c/<id>.ext`。
2. master 变体 → `/p/<id>.m3u8`，请求时现拉源站。
3. 点播前瞻约 **60s**；直播约 **18s** 贴 live edge，每 **2s** 刷新 media playlist。
4. 音频欠载时预取让路，避免抢带宽。

### 2.4 直播与低延迟

- 无 `EXT-X-ENDLIST` → `duration = None`，UI 标「直播」、禁用 seek。
- 打开选项：`live_start_index=-3`。
- Esc 仅退出全屏；`F` 切换全屏。

---

## 3. 界面与交互

> v2.0 起窗口布局按参考图重构，完整设计方案见 **[PLAYER_LAYOUT_DESIGN.md](./PLAYER_LAYOUT_DESIGN.md)**。

```
┌─ TitleBar 44px（片名 · 元信息 | 侧栏/全屏）────────┐
├─ [SourceBar 52px：URL 输入 + 播放 + 打开]（按需展开）┤
├──────────────────────────────┬─ SidePanel 300px ─┤
│  VideoStage（画面铺满）        │  列表 | 下载 Tab   │
│   徽标 · 中央播放键 · 右上入口  │  搜索 / 双行条目   │
│   ── 悬浮控制条（贴底）──      │  添加 / 排序       │
│   进度条 · 播放/导航/音量/下载  │                    │
├──────────────────────────────┴───────────────────┤
└──────────────────────────────────────────────────┘
```

视觉：深色画布 `#111114`，面板 `#1c1c20`，主色 `#0a84ff`。
底栏取消，下载/缓存移入控制条；toast 改为画面右下浮动提示。

### 快捷键（`!input` 下，Esc 除外）

| 键 | 行为 |
|----|------|
| Space | 播放 / 暂停 |
| ← / → | ±5 秒（直播忽略） |
| ↑ / ↓ | 音量 ±0.1 |
| F | 切换全屏 |
| Esc | 退出全屏 |
| Ctrl+O | 打开播放列表 |
| Ctrl+F | 聚焦搜索 |

---

## 4. 下载与缓存

- 状态机：`queued → parsing → downloading → paused / merging → complete / error`。
- 并发分片、断点续传、文件名清洗；master 选最高带宽变体。
- AES-128（`#EXT-X-KEY`）下载侧解密。
- 历史：`downloads.json`（`dirs` 应用数据目录）；缓存目录幂等。

---

## 5. 构建与分发要点

| 项 | 说明 |
|----|------|
| Windows 工具链 | `stable` + `x86_64-pc-windows-gnu`（WinLibs），链接 `.dll.a` |
| Linux 工具链 | 主机默认 `stable`；系统 FFmpeg / X11·Wayland 开发包 |
| `build.rs` | Windows 将 FFmpeg DLL 复制到 `target/<profile>/` |
| 打包 | `scripts/package-windows.ps1` / `scripts/package-linux.sh` |
| 许可 | 分发须附带 FFmpeg LGPL 许可文本 |

详细环境与命令见 [README.md](./README.md)。

---

## 6. 验收关注点

- [ ] 点播 m3u8 可播；进度条、seek、音量正常
- [ ] 直播：无 seek、有直播标识、滑窗可持续刷新
- [ ] 大 playlist 回车不卡死 UI（后台 open）
- [ ] 预取命中后弱网拖动更顺；欠载时预取让路
- [ ] 下载/暂停/重试/缓存与 toast 正确
- [ ] 全屏隐藏侧栏/顶栏/底栏；Esc 退出全屏
- [ ] `--smoke <url> [秒]` 无界面冒烟返回 0

---

## 7. 决策记录（摘要）

| 决策 | 结论 |
|------|------|
| 播放内核 | FFmpeg 库内解码 + cpal，不用 mpv/WebView |
| UI | GPUI Kit，自绘控制条 |
| 预取 | 本地代理 + 磁盘缓存，不改深解码队列 |
| 打开源 | 预取在后台线程，避免 UI 未响应 |
| 许可 | FFmpeg LGPL 动态链接 |
