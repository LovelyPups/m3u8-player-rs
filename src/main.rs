#![windows_subsystem = "windows"]

use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::*;
use std::time::{Duration, Instant};

mod app;
mod download;
mod playlist;
mod player;
mod state;
mod ui;

use app::RootView;
use player::{PlayerEngine, PlayerEvent};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|a| a == "--smoke") {
        if let Some(url) = args.get(pos + 1) {
            let secs: u64 = args.get(pos + 2).and_then(|s| s.parse().ok()).unwrap_or(12);
            std::process::exit(smoke(url, secs));
        }
    }

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            // 使用任何 gpui-component 功能前必须调用
            gpui_kit::init(cx);
            // 深色主题：Input / Slider / TabBar 的文字色与背景贴合原版深色 UI
            Theme::change(ThemeMode::Dark, None, cx);

            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::centered(
                        None,
                        size(px(1200.), px(800.)),
                        cx,
                    )),
                    titlebar: Some(TitlebarOptions {
                        title: Some("M3U8 播放器".into()),
                        appears_transparent: false,
                        traffic_light_position: None,
                    }),
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| RootView::new(window, cx)),
            )
            .detach_and_log_err(cx);
        });
}

/// 无界面冒烟测试：`m3u8-player.exe --smoke <url> [秒]`。
///
/// 直接驱动播放引擎（demux → 解码 → swscale → 时钟 → 事件），
/// 用于不依赖 GUI 的管线验证；返回码 0 表示收到过视频帧。
fn smoke(url: &str, secs: u64) -> i32 {
    let (player, rx) = PlayerEngine::new();
    println!("打开: {url}");
    player.open(url, 0.0);

    let start = Instant::now();
    let mut frames = 0u64;
    let mut bytes = 0usize;
    let mut last_pos = 0.0f64;
    let mut duration: Option<f64> = None;
    let mut ended = false;
    let mut errors: Vec<String> = Vec::new();
    // 可选 seek 验证：SMOKE_SEEK=<目标秒>，在开播后 10s 跳转一次。
    let seek_target: Option<f64> = std::env::var("SMOKE_SEEK").ok().and_then(|s| s.parse().ok());
    let mut seek_done = false;

    loop {
        while let Ok(event) = rx.try_recv() {
            match event {
                PlayerEvent::Opened {
                    duration: d,
                    has_video: v,
                } => {
                    duration = d;
                    println!(
                        "Opened: duration={:?}s has_video={v} ({}s)",
                        d,
                        start.elapsed().as_secs_f32().round()
                    );
                }
                PlayerEvent::Position(p) => {
                    last_pos = p;
                    if std::env::var_os("SMOKE_TRACE").is_some() {
                        println!("[{:.2}s] pos={:.2}s", start.elapsed().as_secs_f64(), p);
                    }
                }
                PlayerEvent::FrameReady => {
                    frames += 1;
                    if let Some(frame) = player.take_frame() {
                        bytes = frame.data.len();
                    }
                }
                PlayerEvent::Ended => ended = true,
                PlayerEvent::Error(e) => errors.push(e),
            }
        }

        if let Some(t) = seek_target {
            if !seek_done && last_pos > 0.0 && start.elapsed() >= Duration::from_secs(10) {
                println!("seek → {t}s");
                player.seek(t);
                seek_done = true;
            }
        }
        if start.elapsed() >= Duration::from_secs(secs) || ended {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    println!(
        "帧数={frames} 帧字节={bytes} 位置={last_pos:.2}s duration={:?}s ended={ended} 墙钟={:.1}s",
        duration,
        start.elapsed().as_secs_f64()
    );
    let audio_rate = player.debug_audio_rate();
    let audio_samples = player.debug_audio_samples();
    println!("音频采样率={audio_rate}Hz 已产出音频样本={audio_samples}");
    let (dropped, decoded, presented, dup) = player.debug_video_stats();
    println!(
        "视频诊断：丢包={dropped} 解码帧={decoded} 展示帧={presented} 重复/乱序pts={dup} 音频欠载={}",
        player.debug_audio_underruns()
    );
    for e in &errors {
        println!("错误: {e}");
    }

    let ok = frames > 0 && bytes > 0 && errors.is_empty();
    println!("结果: {}", if ok { "PASS" } else { "FAIL" });
    std::thread::sleep(Duration::from_millis(200)); // 让 Drop 清理线程
    if ok { 0 } else { 1 }
}

#[cfg(test)]
mod shortcut_tests {
    use crate::app::{
        ExitFullscreen, FocusSearch, OpenPlaylist, SeekBackward, SeekForward, ToggleFullscreen,
        TogglePlayback, VolumeDown, VolumeUp,
    };
    use gpui_kit::KeyBinding;

    /// 快捷键绑定字符串必须全部可解析（DESIGN §11）。
    ///
    /// 注意：本测试不能放进 `app.rs`——该文件含 `actions!` 宏，同文件的 `#[test]`
    /// 会让 rustc 在类型检查阶段栈溢出（`0xc00000fd`，见 DESIGN §12-20）。
    /// `KeyBinding::new` 在 keystroke 或 key context 解析失败时内部 `unwrap()` panic，
    /// 因此本测试捕获拼写错误（如 `!input` 谓词、`space`/`left`/`ctrl-o` 名称）。
    #[test]
    fn all_shortcut_bindings_parse() {
        // 逐个构造（不能把 action 放进元组数组：各动作类型不同，数组首元素会
        // 统一推断成 TogglePlayback）。KeyBinding::new 解析失败即 panic。
        let ctx: Option<&str> = Some("!input");
        let _bindings: [KeyBinding; 9] = [
            KeyBinding::new("space", TogglePlayback, ctx),
            KeyBinding::new("left", SeekBackward, ctx),
            KeyBinding::new("right", SeekForward, ctx),
            KeyBinding::new("up", VolumeUp, ctx),
            KeyBinding::new("down", VolumeDown, ctx),
            KeyBinding::new("f", ToggleFullscreen, ctx),
            KeyBinding::new("escape", ExitFullscreen, None),
            KeyBinding::new("ctrl-o", OpenPlaylist, ctx),
            KeyBinding::new("ctrl-f", FocusSearch, ctx),
        ];
    }
}
