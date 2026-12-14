//! 根视图：实体状态、事件订阅与整体布局（DESIGN §4.2）。
//!
//! 布局：title_bar / [source_bar] / (video_stage[+control_bar+toast] | side_panel)。
//! 详见 PLAYER_LAYOUT_DESIGN.md。
use std::cell::Cell;
use std::io::Write;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::slider::{SliderEvent, SliderState, SliderValue};
use gpui_kit::component::VirtualListScrollHandle;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::download::{DownloadEvent, DownloadManager, DownloadTask, TaskStatus};
use crate::player::{PlayerEngine, PlayerEvent};
use crate::state::{AppState, PlaybackSource, ToastKind, UrlPlayResult, format_time};
use crate::ui;

// 全局快捷键动作（DESIGN §11：Space 播放/暂停、←/→ ±5s、↑/↓ 音量、F 全屏、
// Esc 退出全屏、Ctrl+O 打开文件、Ctrl+F 聚焦搜索）。
//
// 绑定在 RootView::new，处理在 RootView::render（元素级 InteractiveElement::on_action，
// layout 阶段注册，按键分发时于 bubble 阶段回调）。
actions!(m3u8_player, [
    TogglePlayback,
    SeekBackward,
    SeekForward,
    VolumeUp,
    VolumeDown,
    ToggleFullscreen,
    ExitFullscreen,
    OpenPlaylist,
    FocusSearch,
]);

pub struct RootView {
    /// 播放/列表状态（纯逻辑，见 state.rs）
    pub state: AppState,
    /// 根视图焦点：快捷键 `on_action` 必须挂在焦点链上；无焦点时 GPUI
    /// 只从窗口根分发，进不了本视图的动作处理器（全屏后 Esc 失效的根因）。
    pub focus_handle: FocusHandle,
    /// 顶部 URL 输入
    pub url_input: Entity<InputState>,
    /// 播放列表搜索框
    pub search_input: Entity<InputState>,
    /// 音量滑块
    pub volume: Entity<SliderState>,
    /// 进度条最近一次绘制的窗口坐标（点击进度换算用）
    pub seek_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// 画面区最近一次布局尺寸（逻辑像素；× DPI 后交给引擎缩放）
    pub video_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// 播放列表虚拟滚动句柄（`ScrollBounce`/`Scrollbar` 共享；滚轮滚动由
    /// `ScrollBounce` 负责把增量转为偏移，裸 `VirtualList` 只声明占有不移动）
    pub playlist_scroll: VirtualListScrollHandle,
    /// 播放引擎（FFmpeg + cpal，M2）
    pub player: Arc<PlayerEngine>,
    /// 当前引擎正在播放的 URL（与 state.source 同步；变化才 open）
    playing_url: Option<String>,
    /// 最近一帧（BGRA → GPUI RenderImage）
    pub video_frame: Option<Arc<RenderImage>>,
    /// 是否包含视频流（无视频流时画面区显示占位）
    pub has_video: bool,
    /// 播放加载中（open 后等待 Opened/首帧）
    pub loading: bool,
    /// 播放错误（打开/解码失败）
    pub play_error: Option<String>,
    /// EOS 后引擎解复用已退出；再次播放/seek 需重开源
    stream_ended: bool,
    /// 下载管理器（M3）
    pub downloads: Arc<DownloadManager>,
    /// 下载历史/任务快照（最新在前，由事件泵维护）
    pub download_tasks: Vec<DownloadTask>,
    /// 缓存进行中（阻塞式按钮交互：禁用 + "缓存中..."）
    pub cache_busy: bool,
    /// 底部栏下载按钮正在跟踪的任务 ID（原版点击后按钮禁用到该任务结束）
    pub download_watch: Option<u32>,
    /// SourceBar 是否展开（标题栏 ⊕ / 控制条 ⋯ 切换，默认收起以还原参考图）
    pub source_bar_open: bool,
    /// 右侧媒体面板是否折叠（标题栏 ☰ / 面板 ‹ 切换）
    pub sidebar_collapsed: bool,
    /// 控制条锁定：禁用播放/导航/进度/下载等命中，防止误触
    pub controls_locked: bool,
    /// 引擎事件泵（持有则持续接收；实体释放即退出）
    _event_pump: Task<()>,
    /// 下载事件泵
    _download_pump: Task<()>,
    /// 订阅需持有，否则立即取消
    _subscriptions: Vec<Subscription>,
}

impl RootView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // tab_stop(false)：根容器可程序化聚焦以承接快捷键，但不参与 Tab 循环。
        let focus_handle = cx.focus_handle().tab_stop(false);
        focus_handle.focus(window, cx);

        let url_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("输入 m3u8 链接，回车播放"));
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("搜索视频..."));
        let volume = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(1.0)
                .step(0.1)
                .default_value(1.0)
        });

        let mut _subscriptions = Vec::new();

        // URL 回车播放；成功后清空输入框（原版 handlePlayUrl）
        _subscriptions.push(cx.subscribe_in(
            &url_input,
            window,
            |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.handle_url_play(window, cx);
                }
            },
        ));

        // 搜索过滤（原版 handleSearch：小写 includes）
        _subscriptions.push(cx.subscribe(&search_input, |this, input, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.state.query = input.read(cx).value().to_string();
                cx.notify();
            }
        }));

        // 音量（原版 0~1、步长 0.1；实时下发到引擎）
        _subscriptions.push(cx.subscribe(&volume, |this, _, event, cx| {
            if let SliderEvent::Change(value) | SliderEvent::Release(value) = event
                && let SliderValue::Single(v) = value
            {
                this.state.volume = *v;
                this.player.set_volume(*v);
                cx.notify();
            }
        }));

        // 全屏会卸掉顶栏/侧栏；若焦点还在被卸掉的输入框上，窗口会落入「无焦点」，
        // 快捷键只从窗口根分发，RootView 的 on_action（含 Esc）接不到。仅在全屏时
        // 抢回焦点，避免干扰对话框等其它焦点恢复。
        _subscriptions.push(cx.on_focus_lost(window, |this, window, cx| {
            if window.is_fullscreen() {
                this.focus_handle.focus(window, cx);
            }
        }));

        // 引擎事件泵：channel → 主线程更新状态 → 重绘
        let (player, events) = PlayerEngine::new();
        let _event_pump = cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                if this
                    .update(cx, |this, cx| this.handle_player_event(event, cx))
                    .is_err()
                {
                    break; // 实体已释放
                }
            }
        });

        // 下载管理器 + 事件泵（启动即载入历史；进度事件在主线程更新列表）
        let (downloads, download_events) = DownloadManager::new();
        let download_tasks = downloads.history();
        let _download_pump = cx.spawn(async move |this, cx| {
            while let Ok(event) = download_events.recv().await {
                if this
                    .update(cx, |this, cx| this.handle_download_event(event, cx))
                    .is_err()
                {
                    break;
                }
            }
        });

        let mut view = Self {
            state: AppState::new(),
            focus_handle,
            url_input,
            search_input,
            volume,
            seek_bounds: Rc::new(Cell::new(Bounds::default())),
            video_bounds: Rc::new(Cell::new(Bounds::default())),
            playlist_scroll: VirtualListScrollHandle::new(),
            player,
            playing_url: None,
            video_frame: None,
            has_video: true,
            loading: false,
            play_error: None,
            stream_ended: false,
            downloads: Arc::new(downloads),
            download_tasks,
            cache_busy: false,
            download_watch: None,
            source_bar_open: false,
            sidebar_collapsed: false,
            controls_locked: false,
            _event_pump,
            _download_pump,
            _subscriptions,
        };
        // 开发/回归用：M3U8_AUTOPLAY=<url> 启动即播放（免交互验证 GUI 渲染链路）。
        if let Some(url) = std::env::var("M3U8_AUTOPLAY").ok().filter(|u| !u.is_empty()) {
            if matches!(view.state.play_url(&url), UrlPlayResult::Started) {
                view.sync_player(cx);
            }
        }
        // 开发/回归用：M3U8_AUTOLOAD_TXT=<path> 启动即载入该 txt 播放列表。
        // 只载入列表不触发网络播放，用于免交互验证大列表渲染（如「播放列表 (73536)」
        // 但只渲染第 1 条」的回归：item_sizes 长度须等于过滤后条目数）。
        if let Some(path) = std::env::var("M3U8_AUTOLOAD_TXT")
            .ok()
            .filter(|p| !p.is_empty())
            && let Ok(content) = std::fs::read_to_string(&path)
        {
            view.state.load_playlist_txt(&content);
        }
        // 开发/回归用：M3U8_SCROLL_TEST=<index> 启动后 8s 程序化滚动到第 <index> 项，
        // 验证虚拟列表滚动链路（scroll_to_item → 偏移变化 → 可见区刷新）。
        // 配合 M3U8_TRACE_LIST=1 看 %TEMP%\m3u8_list.log 的 offset/range 变化。
        if let Some(idx) =
            std::env::var("M3U8_SCROLL_TEST").ok().and_then(|s| s.parse::<usize>().ok())
        {
            let handle = view.playlist_scroll.clone();
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(8))
                    .await;
                let _ = this.update(cx, |_, cx| {
                    handle.scroll_to_item(idx, ScrollStrategy::Top);
                    cx.notify();
                });
            })
            .detach();
        }
        // 开发/回归用：M3U8_TAB=downloads 直接停在下载 Tab；
        // M3U8_AUTODL=<url> 启动即把当前播放源加入下载队列（验证下载 UI 与流水线）。
        if std::env::var("M3U8_TAB").is_ok_and(|v| v == "downloads") {
            view.state.tab = 1;
        }
        if let Some(url) = std::env::var("M3U8_AUTODL").ok().filter(|u| !u.is_empty())
            && let Some(name) = view.state.current_name()
        {
            let id = view.downloads.enqueue(name, url);
            view.download_tasks = view.downloads.history();
            view.download_watch = Some(id);
            view.state
                .show_toast("加入队列", crate::state::ToastKind::Progress);
        }
        // 全局快捷键（DESIGN §11）：context "!input" 表示输入框聚焦时不触发，
        // 避免 Space/方向键与 URL 输入、搜索框的光标编辑冲突。
        cx.bind_keys([
            KeyBinding::new("space", TogglePlayback, Some("!input")),
            KeyBinding::new("left", SeekBackward, Some("!input")),
            KeyBinding::new("right", SeekForward, Some("!input")),
            KeyBinding::new("up", VolumeUp, Some("!input")),
            KeyBinding::new("down", VolumeDown, Some("!input")),
            KeyBinding::new("f", ToggleFullscreen, Some("!input")),
            // Esc：仅退出全屏（非全屏时无操作）；无 !input，全屏时随时可退。
            KeyBinding::new("escape", ExitFullscreen, None),
            KeyBinding::new("ctrl-o", OpenPlaylist, Some("!input")),
            KeyBinding::new("ctrl-f", FocusSearch, Some("!input")),
        ]);
        view
    }

    /// 标题栏副行元信息：只展示引擎/状态真实可知的内容。
    /// 参考图里的编码、码率、采样率需要 PlayerEvent 上报，本期不伪造。
    pub fn media_meta(&self) -> String {
        if self.state.is_live {
            return "直播 · 实时流".to_string();
        }
        let kind = match &self.state.source {
            PlaybackSource::Url(_) => "手动输入",
            PlaybackSource::Item(_) => "播放列表",
            PlaybackSource::None => "未载入媒体",
        };
        if self.state.duration > 0.0 {
            format!("{kind} · {}", format_time(self.state.duration))
        } else {
            kind.to_string()
        }
    }

    /// URL 播放（DESIGN §5.3）：空输入静默返回；无效显示红色错误 toast；
    /// 成功后清空输入框并开始播放。
    pub fn handle_url_play(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.url_input.read(cx).value().to_string();
        match self.state.play_url(&raw) {
            UrlPlayResult::Started => {
                self.url_input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.sync_player(cx);
            }
            UrlPlayResult::Invalid => {
                self.state
                    .show_toast("请输入有效的 m3u8 链接", ToastKind::Error);
                cx.notify();
            }
            UrlPlayResult::Empty => {}
        }
    }

    /// 打开文件对话框（后台线程弹出，读取 txt）并载入播放列表。
    pub fn open_playlist(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let content = cx
                .background_executor()
                .spawn(async {
                    // rfd FileDialog 阻塞且需 COM 自初始化 → 独立线程执行
                    std::thread::spawn(|| {
                        let path = rfd::FileDialog::new()
                            .add_filter("视频列表", &["txt"])
                            .add_filter("所有文件", &["*"])
                            .pick_file()?;
                        std::fs::read_to_string(path).ok()
                    })
                    .join()
                    .unwrap_or(None)
                })
                .await;

            if let Some(content) = content {
                let _ = this.update(cx, |this, cx| {
                    // 解析为空时保持现有列表（与原版一致）
                    if this.state.load_playlist_txt(&content) {
                        this.sync_player(cx);
                    } else {
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    /// 把当前 `state.source` 同步到引擎：URL 变化 → open；否则同步暂停/音量。
    pub fn sync_player(&mut self, cx: &mut Context<Self>) {
        // EOS 后引擎 demux 已退出；再次播放需强制重开源
        if self.stream_ended && self.state.playing {
            self.playing_url = None;
            self.stream_ended = false;
        }
        let url = self.state.current_url();
        if url != self.playing_url {
            self.playing_url = url.clone();
            self.video_frame = None;
            self.play_error = None;
            self.has_video = true;
            self.state.position = 0.0;
            self.state.buffered_ranges.clear();
            match url {
                Some(u) => {
                    self.loading = true;
                    self.player.open(&u, self.state.volume);
                }
                None => {
                    self.loading = false;
                    self.player.stop();
                }
            }
        } else {
            self.player.set_paused(!self.state.playing);
            self.player.set_volume(self.state.volume);
        }
        cx.notify();
    }

    /// 失败重试：强制重开当前源。
    pub fn retry_playback(&mut self, cx: &mut Context<Self>) {
        if self.state.current_url().is_some() {
            self.playing_url = None;
            self.stream_ended = false;
            self.sync_player(cx);
        }
    }

    /// 点击/拖动进度（秒）。
    pub fn seek_to(&mut self, secs: f64, cx: &mut Context<Self>) {
        if self.state.is_live {
            return;
        }
        // EOS 后 seek：先重开源，再排队 seek（引擎 demux 已退出）
        if self.stream_ended {
            self.playing_url = None;
            self.stream_ended = false;
            self.state.playing = true;
            self.sync_player(cx);
            self.player.seek(secs);
            return;
        }
        self.state.seek(secs);
        self.player.seek(secs);
        cx.notify();
    }

    /// 音量 ±delta（快捷键 ↑/↓，步长 0.1，夹取 0~1）。
    pub fn adjust_volume(&mut self, delta: f32, cx: &mut Context<Self>) {
        let next = ((self.state.volume + delta) * 10.0).round() / 10.0;
        let next = next.clamp(0.0, 1.0);
        self.state.volume = next;
        self.player.set_volume(next);
        cx.notify();
    }

    /// 处理引擎事件（主线程）。
    fn handle_player_event(&mut self, event: PlayerEvent, cx: &mut Context<Self>) {
        match event {
            PlayerEvent::Opened { duration, has_video } => {
                self.loading = false;
                self.play_error = None;
                self.has_video = has_video;
                self.stream_ended = false;
                self.state.playing = true;
                self.state.position = 0.0;
                self.state.buffered_ranges = self.player.buffered_ranges();
                match duration {
                    Some(d) => {
                        self.state.duration = d;
                        self.state.is_live = false;
                    }
                    None => {
                        self.state.duration = 0.0;
                        self.state.is_live = true;
                    }
                }
            }
            PlayerEvent::Position(pos) => {
                self.state.position = pos;
                let underruns = self.player.debug_audio_underruns();
                self.player.hint_prefetch(pos, underruns);
                self.state.buffered_ranges = self.player.buffered_ranges();
            }
            PlayerEvent::Ended => {
                self.state.playing = false;
                self.stream_ended = true;
                if !self.state.is_live && self.state.duration > 0.0 {
                    self.state.position = self.state.duration;
                }
            }
            PlayerEvent::FrameReady => {
                self.pull_frame();
            }
            PlayerEvent::Error(msg) => {
                self.play_error = Some(msg);
                self.loading = false;
                self.state.playing = false;
            }
        }
        cx.notify();
    }

    /// 下载当前视频（原版 `downloadBtn.onclick`）：按钮禁用到该任务结束。
    pub fn start_download(&mut self, cx: &mut Context<Self>) {
        if self.download_watch.is_some() {
            return;
        }
        let (Some(name), Some(url)) = (self.state.current_name(), self.state.current_url()) else {
            return;
        };
        let id = self.downloads.enqueue(name, url);
        self.download_tasks = self.downloads.history();
        self.download_watch = Some(id);
        self.state.show_toast("加入队列", ToastKind::Progress);
        cx.notify();
    }

    /// 缓存当前视频（原版阻塞式交互：按钮禁用 + "缓存中..."，完成/失败后恢复）。
    pub fn start_cache(&mut self, cx: &mut Context<Self>) {
        if self.cache_busy {
            return;
        }
        let (Some(name), Some(url)) = (self.state.current_name(), self.state.current_url()) else {
            return;
        };
        self.cache_busy = true;
        self.downloads.cache(name, url);
        self.state.show_toast("缓存中...", ToastKind::Progress);
        cx.notify();
    }

    pub fn pause_download(&mut self, id: u32, cx: &mut Context<Self>) {
        self.downloads.pause(id);
        cx.notify();
    }

    pub fn retry_download(&mut self, id: u32, cx: &mut Context<Self>) {
        self.downloads.retry(id);
        cx.notify();
    }

    /// 刷新全部（原版：所有非完成态任务逐个重跑）。
    pub fn refresh_all_downloads(&mut self, cx: &mut Context<Self>) {
        let pending: Vec<u32> = self
            .download_tasks
            .iter()
            .filter(|task| task.status != TaskStatus::Complete)
            .map(|task| task.id)
            .collect();
        if pending.is_empty() {
            return;
        }
        for id in &pending {
            self.downloads.retry(*id);
        }
        self.state
            .show_toast(format!("刷新 {} 个任务", pending.len()), ToastKind::Progress);
        cx.notify();
    }

    /// 清空历史（不取消进行中任务，已下载文件保留）。
    pub fn clear_downloads(&mut self, cx: &mut Context<Self>) {
        self.downloads.clear();
        self.download_tasks.clear();
        cx.notify();
    }

    /// 处理下载事件（主线程）：更新任务快照与底部 toast。
    fn handle_download_event(&mut self, event: DownloadEvent, cx: &mut Context<Self>) {
        match event {
            DownloadEvent::Update(update) => {
                if update.ephemeral {
                    // 缓存进度只影响底部 toast（原版缓存任务不进下载列表）
                    if self.cache_busy {
                        self.state.show_toast(update.message, ToastKind::Progress);
                    }
                } else {
                    if let Some(task) = self
                        .download_tasks
                        .iter_mut()
                        .find(|task| task.id == update.id)
                    {
                        task.status = update.status;
                        if let Some(current) = update.current {
                            task.current = current;
                        }
                        if let Some(total) = update.total {
                            task.total = total;
                        }
                        if let Some(path) = &update.file_path {
                            task.file_path = path.clone();
                        }
                    } else {
                        self.download_tasks = self.downloads.history();
                    }
                    if self.download_watch == Some(update.id) {
                        match update.status {
                            TaskStatus::Complete => {
                                self.download_watch = None;
                                self.state.show_toast("✓ 完成", ToastKind::Success);
                            }
                            TaskStatus::Error => {
                                self.download_watch = None;
                                self.state
                                    .show_toast(format!("✗ {}", update.message), ToastKind::Error);
                            }
                            _ => self.state.show_toast(update.message, ToastKind::Progress),
                        }
                    }
                }
            }
            DownloadEvent::CacheFinished {
                success,
                message,
                path,
            } => {
                self.cache_busy = false;
                if success {
                    let path = path.unwrap_or_else(|| "缓存目录".to_string());
                    self.state
                        .show_toast(format!("✓ 缓存完成: {path}"), ToastKind::Success);
                } else {
                    self.state
                        .show_toast(format!("✗ {message}"), ToastKind::Error);
                }
            }
        }
        cx.notify();
    }

    fn pull_frame(&mut self) {
        if let Some(frame) = self.player.take_frame() {
            self.video_frame = frame.into_render_image();
        }
    }

    /// 切换全屏并确保根视图持有焦点。
    ///
    /// 进入全屏会卸掉顶栏/侧栏（含已聚焦的输入框）；若不先抢焦点，窗口会落入
    ///「无焦点」状态，Esc/`F` 等 `on_action` 快捷键不再沿焦点链分发。
    pub fn toggle_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        window.toggle_fullscreen();
        cx.notify();
    }
}

impl Focusable for RootView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for RootView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 快捷键动作（DESIGN §11）：绑定在根元素上（`InteractiveElement::on_action`，
        // layout 阶段注册，闭包在按键分发时于 bubble 阶段回调）；
        // 绑定带 "!input" context，输入框聚焦时不触发。
        // 必须 `.track_focus`：无焦点时 GPUI 只从窗口根节点分发，本层监听不到。
        let root = cx.entity();

        // 全屏：只留画面 + 悬浮控制条；隐藏标题栏 / SourceBar / 侧栏。
        let fullscreen = window.is_fullscreen();

        // 画面区 backing 尺寸 → 引擎缩放目标（不超过源、不无谓升采样）。
        {
            let b = self.video_bounds.get();
            let w = f32::from(b.size.width);
            let h = f32::from(b.size.height);
            if w > 1.0 && h > 1.0 {
                let scale = window.scale_factor();
                self.player.set_display_size(
                    (w * scale).round() as u32,
                    (h * scale).round() as u32,
                );
            }
        }

        // 先分块构造再装配：避免多个 when 闭包同时借用 cx。
        // 标题栏类型是 TitleBar，与空 div 不同，故用 AnyElement 统一。
        let title_bar: Option<AnyElement> = if fullscreen {
            None
        } else {
            Some(ui::title_bar::render(self, cx).into_any_element())
        };
        let source_bar = if !fullscreen && self.source_bar_open {
            ui::header::render(self, cx)
        } else {
            div()
        };
        let side_panel = if !fullscreen && !self.sidebar_collapsed {
            ui::side_panel::render(self, cx)
        } else {
            div()
        };

        div()
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(ui::BG))
            .text_color(rgb(0xffffff))
            .on_action({
                let root = root.clone();
                move |_: &TogglePlayback, _window, app| {
                    key_trace("Space");
                    let _ = app.update_entity(&root, |this, cx| {
                        this.state.toggle_play();
                        this.sync_player(cx);
                    });
                }
            })
            .on_action({
                let root = root.clone();
                move |_: &SeekBackward, _window, app| {
                    key_trace("Left");
                    let _ = app.update_entity(&root, |this, cx| {
                        let pos = this.state.position;
                        this.seek_to(pos - 5.0, cx);
                    });
                }
            })
            .on_action({
                let root = root.clone();
                move |_: &SeekForward, _window, app| {
                    key_trace("Right");
                    let _ = app.update_entity(&root, |this, cx| {
                        let pos = this.state.position;
                        this.seek_to(pos + 5.0, cx);
                    });
                }
            })
            .on_action({
                let root = root.clone();
                move |_: &VolumeUp, _window, app| {
                    key_trace("Up");
                    let _ = app.update_entity(&root, |this, cx| {
                        this.adjust_volume(0.1, cx);
                    });
                }
            })
            .on_action({
                let root = root.clone();
                move |_: &VolumeDown, _window, app| {
                    key_trace("Down");
                    let _ = app.update_entity(&root, |this, cx| {
                        this.adjust_volume(-0.1, cx);
                    });
                }
            })
            .on_action({
                let root = root.clone();
                move |_: &ToggleFullscreen, window, app| {
                    key_trace("F");
                    let _ = app.update_entity(&root, |this, cx| {
                        this.toggle_fullscreen(window, cx);
                    });
                }
            })
            .on_action({
                let root = root.clone();
                move |_: &ExitFullscreen, window, app| {
                    if window.is_fullscreen() {
                        key_trace("Esc");
                        let _ = app.update_entity(&root, |this, cx| {
                            this.toggle_fullscreen(window, cx);
                        });
                    }
                }
            })
            .on_action({
                let root = root.clone();
                move |_: &OpenPlaylist, _window, app| {
                    key_trace("Ctrl+O");
                    let _ = app.update_entity(&root, |this, cx| this.open_playlist(cx));
                }
            })
            .on_action({
                let root = root.clone();
                move |_: &FocusSearch, window, app| {
                    key_trace("Ctrl+F");
                    let _ = app.update_entity(&root, |this, cx| {
                        let handle = this.search_input.focus_handle(cx);
                        handle.focus(window, cx);
                    });
                }
            })
            .children(title_bar)
            .child(source_bar)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h(px(0.))
                    .child(ui::video_stage::render(self, cx))
                    .child(side_panel),
            )
    }
}

/// 开发/回归用：`M3U8_TRACE_KEYS=1` 时把每个快捷键动作追加到 `%TEMP%\m3u8_keys.log`，
/// 便于无头验证快捷键绑定确实被分发（与 `M3U8_AUTOPLAY` / `SMOKE_TRACE` 同一惯例）。
fn key_trace(key: &str) {
    if std::env::var_os("M3U8_TRACE_KEYS").is_none() {
        return;
    }
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(std::env::temp_dir().join("m3u8_keys.log"))
        .and_then(|mut file| writeln!(file, "{}", key));
}
