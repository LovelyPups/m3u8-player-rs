//! 悬浮控制条：贴画面底部，两行——进度条 + 紧凑操作行。
//!
//! 参考图把控制条叠在画面上而不是独立占一行；下载/缓存从原底栏移到这里，
//! 使窗口不再需要一条常驻状态栏。

use gpui_kit::base::ElementExt;
use gpui_kit::component::slider::Slider;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::app::RootView;
use crate::state::{AppState, PlaybackSource, format_time};

use super::{
    ACCENT, CANVAS, CONTROL_BTN, CONTROL_BTN_HOVER, ERROR, RAISED, RAISED_HOVER, TEXT_MUTED,
};

/// 控制条图标按钮：28px 圆形命中区，比旧版 34×30 更接近参考图的紧凑密度。
fn ctl_button(id: &'static str, glyph: &'static str) -> Stateful<Div> {
    super::button(id, glyph, CONTROL_BTN, CONTROL_BTN_HOVER)
        .w(px(28.))
        .h(px(28.))
        .px(px(0.))
        .text_size(px(13.))
}

pub fn render(view: &RootView, cx: &mut Context<RootView>) -> Div {
    let state = &view.state;
    let has_source = !matches!(state.source, PlaybackSource::None);
    let locked = view.controls_locked;
    let frac = if state.duration > 0.0 {
        ((state.position / state.duration) as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };

    div()
        .absolute()
        .bottom(px(0.))
        .left(px(0.))
        .right(px(0.))
        .flex()
        .flex_col()
        .gap(px(8.))
        .px(px(18.))
        .py(px(12.))
        .bg(rgb(CANVAS))
        .border_t_1()
        .border_color(rgb(super::BORDER))
        .child(seek_row(view, cx, frac, state.is_live, locked))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(nav_group(view, cx, has_source, locked))
                .child(volume(view))
                .child(div().flex_1().min_w(px(0.)))
                .child(time_label(state))
                .child(right_group(view, cx, has_source, locked)),
        )
}

/// 进度行：轨道 + 缓冲层 + 当前时间气泡。
/// 气泡代替参考图的悬停预览卡：显示真实播放时间，不需要额外鼠标事件。
fn seek_row(
    view: &RootView,
    cx: &mut Context<RootView>,
    frac: f32,
    is_live: bool,
    locked: bool,
) -> Stateful<Div> {
    let duration = view.state.duration;
    let mut bar = div()
        .id("seek-bar")
        .relative()
        .flex_1()
        .h(px(6.))
        .rounded(px(3.))
        .bg(rgb(0x3a3a44));

    if is_live {
        return bar
            .child(
                div()
                    .absolute()
                    .right(px(0.))
                    .top(px(-3.))
                    .w(px(3.))
                    .h(px(12.))
                    .rounded(px(1.))
                    .bg(rgb(ERROR)),
            )
            .opacity(0.55)
            .cursor_default();
    }

    if duration > 0.0 {
        for (i, range) in view.state.buffered_ranges.iter().enumerate() {
            let start = (range.start / duration).clamp(0.0, 1.0) as f32;
            let end = (range.end / duration).clamp(0.0, 1.0) as f32;
            let width = (end - start).max(0.0);
            if width <= 0.0 {
                continue;
            }
            bar = bar.child(
                div()
                    .id(SharedString::from(format!("buf-{i}")))
                    .absolute()
                    .top(px(0.))
                    .left(relative(start))
                    .h_full()
                    .rounded(px(3.))
                    .bg(rgb(0x5a5a66))
                    .w(relative(width)),
            );
        }
    }

    bar = bar.child(
        div()
            .h_full()
            .rounded(px(3.))
            .bg(rgb(ACCENT))
            .w(relative(frac)),
    );

    // 当前时间气泡：left 用同一个 frac，保证与进度端点共用一条定位脊线。
    bar = bar.child(
        div()
            .absolute()
            .left(relative(frac))
            .top(px(-26.))
            .px(px(6.))
            .py(px(3.))
            .rounded(px(4.))
            .bg(rgb(RAISED))
            .text_color(rgb(TEXT_MUTED))
            .text_size(px(10.))
            .child(format_time(view.state.position)),
    );

    if locked {
        return bar.cursor_default();
    }

    bar.cursor_pointer()
        .on_click(cx.listener(|this, event, _, cx| {
            if let ClickEvent::Mouse(mouse) = event {
                let bounds = this.seek_bounds.get();
                let width = f32::from(bounds.size.width);
                if width > 0.0 {
                    let dx = f32::from(mouse.up.position.x) - f32::from(bounds.origin.x);
                    let ratio = (dx / width).clamp(0.0, 1.0) as f64;
                    this.seek_to(ratio * this.state.duration, cx);
                }
            }
        }))
        .on_prepaint({
            let bounds = view.seek_bounds.clone();
            move |prepainted, _, _| bounds.set(prepainted)
        })
}

/// 左侧播放控制组。
fn nav_group(
    view: &RootView,
    cx: &mut Context<RootView>,
    has_source: bool,
    locked: bool,
) -> Div {
    let playing = view.state.playing;
    let can_prev = view.state.can_prev();
    let can_next = view.state.can_next();

    let row = div().flex().items_center().gap(px(4.));

    let row = if locked || !has_source {
        row.child(ctl_button("play-pause", if playing { "⏸" } else { "▶" }).opacity(0.45))
    } else {
        row.child(
            ctl_button("play-pause", if playing { "⏸" } else { "▶" })
                .hover(|style| style.bg(rgb(RAISED_HOVER)))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.state.toggle_play();
                    this.sync_player(cx);
                })),
        )
    };

    let row = row
        .child(nav(cx, "prev", "⏮", can_prev && !locked, AppState::prev))
        .child(nav(cx, "next", "⏭", can_next && !locked, AppState::next));

    if locked || !has_source {
        row.child(ctl_button("restart", "↺").opacity(0.45))
            .child(ctl_button("retry", "↻").opacity(0.45))
    } else {
        row.child(
            ctl_button("restart", "↺").on_click(cx.listener(|this, _, _, cx| {
                this.seek_to(0.0, cx);
            })),
        )
        .child(
            ctl_button("retry", "↻").on_click(cx.listener(|this, _, _, cx| {
                this.retry_playback(cx);
            })),
        )
    }
}

fn nav(
    cx: &mut Context<RootView>,
    id: &'static str,
    glyph: &'static str,
    enabled: bool,
    action: fn(&mut AppState),
) -> Stateful<Div> {
    let button = ctl_button(id, glyph).when(!enabled, |this| this.opacity(0.35));
    if enabled {
        button.on_click(cx.listener(move |this, _, _, cx| {
            action(&mut this.state);
            this.sync_player(cx);
        }))
    } else {
        button
    }
}

/// 音量图标 + 滑块（0~1，步长 0.1）。
fn volume(view: &RootView) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(6.))
        .child(div().text_size(px(13.)).text_color(rgb(TEXT_MUTED)).child("🔊"))
        .child(Slider::new(&view.volume).w(px(72.)))
}

/// 时长标签：点播 `当前 / 总时长`；直播红点 +「直播」。
fn time_label(state: &AppState) -> Div {
    if state.is_live {
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(div().w(px(7.)).h(px(7.)).rounded(px(4.)).bg(rgb(ERROR)))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(ERROR))
                    .child("直播"),
            )
    } else {
        div()
            .text_size(px(11.))
            .text_color(rgb(TEXT_MUTED))
            .child(format!(
                "{} / {}",
                format_time(state.position),
                format_time(state.duration)
            ))
    }
}

/// 右侧操作组：下载 / 缓存 / 全屏 / 打开媒体。
/// 全部是应用命令，使用图标 Button；语义与快捷键见 DESIGN 文档。
fn right_group(
    view: &RootView,
    cx: &mut Context<RootView>,
    has_source: bool,
    locked: bool,
) -> Div {
    let download_enabled = has_source && view.download_watch.is_none() && !locked;
    let cache_enabled = has_source && !view.cache_busy && !locked;
    let cache_glyph = if view.cache_busy { "⌛" } else { "⌁" };

    // 禁用态不挂 on_click：避免按钮「看起来能点却没反应」。
    let download = if download_enabled {
        ctl_button("ctl-download", "⬇")
            .on_click(cx.listener(|this, _, _, cx| this.start_download(cx)))
    } else {
        ctl_button("ctl-download", "⬇").opacity(0.35)
    };
    let cache = if cache_enabled {
        ctl_button("ctl-cache", cache_glyph)
            .on_click(cx.listener(|this, _, _, cx| this.start_cache(cx)))
    } else {
        ctl_button("ctl-cache", cache_glyph).opacity(0.35)
    };

    div()
        .flex()
        .items_center()
        .gap(px(4.))
        .child(download)
        .child(cache)
        .child(
            ctl_button("ctl-fullscreen", "⛶").on_click(cx.listener(|this, _, window, cx| {
                this.toggle_fullscreen(window, cx);
            })),
        )
        .child(
            ctl_button("ctl-source", "⋯").on_click(cx.listener(|this, _, _, cx| {
                this.source_bar_open = !this.source_bar_open;
                cx.notify();
            })),
        )
}
