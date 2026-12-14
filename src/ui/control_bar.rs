//! 自绘控制条（DESIGN §5.1 单行布局，对应原版 React 控制条 + 侧栏按钮）：
//! `⏮ ▶/⏸ ⏭ — 进度条 — 当前/总时长 — 🔊 音量 — ⛶ — 📁`。

use gpui_kit::base::ElementExt;
use gpui_kit::component::slider::Slider;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::app::RootView;
use crate::state::{AppState, PlaybackSource, format_time};

use super::{ACCENT, CONTROL_BTN, CONTROL_BTN_HOVER, PANEL};

/// 控制条按钮统一尺寸（原版 .control-buttons button：pad 8/15、16px、#3a3a3a、radius 5）。
fn ctl_button(id: &'static str, glyph: &'static str) -> Stateful<Div> {
    super::button(id, glyph, CONTROL_BTN, CONTROL_BTN_HOVER)
        .text_size(px(16.))
        .h(px(34.))
        .px(px(15.))
        .rounded(px(5.))
}

pub fn render(view: &RootView, cx: &mut Context<RootView>) -> Div {
    let state = &view.state;
    let has_source = !matches!(state.source, PlaybackSource::None);
    let frac = if state.duration > 0.0 {
        ((state.position / state.duration) as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };

    div()
        .flex()
        .items_center()
        .gap(px(12.))
        .p(px(15.))
        .bg(rgb(PANEL))
        .child(nav_button(
            cx,
            "prev",
            "⏮",
            !state.can_prev(),
            AppState::prev,
        ))
        .child(play_button(view, cx, has_source))
        .child(nav_button(
            cx,
            "next",
            "⏭",
            !state.can_next(),
            AppState::next,
        ))
        .child(seek_bar(view, cx, frac, state.is_live))
        .child(time_label(state))
        .child(volume(view))
        .child(
            ctl_button("fullscreen", "⛶").on_click(cx.listener(|this, _, window, cx| {
                // 先抢根焦点再切全屏，避免卸掉输入框后窗口无焦点导致 Esc 失效。
                this.toggle_fullscreen(window, cx);
            })),
        )
        .child(
            ctl_button("open-file-ctl", "📁")
                .on_click(cx.listener(|this, _, _, cx| this.open_playlist(cx))),
        )
}

/// ⏮ / ⏭：边界禁用（原版 `disabled` + opacity 0.4）。
fn nav_button(
    cx: &mut Context<RootView>,
    id: &'static str,
    glyph: &'static str,
    disabled: bool,
    action: fn(&mut AppState),
) -> Stateful<Div> {
    let button = ctl_button(id, glyph).when(disabled, |this| this.opacity(0.4));
    if disabled {
        button
    } else {
        button.on_click(cx.listener(move |this, _, _, cx| {
            action(&mut this.state);
            this.sync_player(cx);
        }))
    }
}

/// ▶ / ⏸：无播放源时禁用。
fn play_button(view: &RootView, cx: &mut Context<RootView>, enabled: bool) -> Stateful<Div> {
    let glyph = if view.state.playing { "⏸" } else { "▶" };
    let button = ctl_button("play-pause", glyph).when(!enabled, |this| this.opacity(0.4));
    if enabled {
        button.on_click(cx.listener(|this, _, _, cx| {
            this.state.toggle_play();
            this.sync_player(cx);
        }))
    } else {
        button
    }
}

/// 时长标签：点播 `当前 / 总时长`；直播红点 +「直播」（不可 seek）。
fn time_label(state: &AppState) -> Div {
    if state.is_live {
        div()
            .min_w(px(72.))
            .flex()
            .items_center()
            .gap(px(6.))
            .child(
                div()
                    .w(px(8.))
                    .h(px(8.))
                    .rounded(px(2.))
                    .bg(rgb(0xE24B4A)),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(0xE24B4A))
                    .child("直播"),
            )
    } else {
        div()
            .min_w(px(100.))
            .text_size(px(12.))
            .text_color(rgb(0x888888))
            .child(format!(
                "{} / {}",
                format_time(state.position),
                format_time(state.duration)
            ))
    }
}

/// 进度条：轨道 #444 + 主题色填充；点击按窗口坐标换算进度。
/// 填充宽度用 `relative(fraction)` 按百分比设宽（DESIGN §5.1）。
/// 直播流（`is_live`）：禁用点击，右侧 live edge 标记，不画缓冲/进度填充。
fn seek_bar(view: &RootView, cx: &mut Context<RootView>, frac: f32, is_live: bool) -> Stateful<Div> {
    let duration = view.state.duration;
    let mut bar = div()
        .id("seek-bar")
        .relative()
        .flex_1()
        .h(px(6.))
        .rounded(px(3.))
        .bg(rgb(0x444444));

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
                    .bg(rgb(0xE24B4A)),
            )
            .opacity(0.55)
            .cursor_default();
    }

    // 已缓冲区间（浅色，画在进度填充之下）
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
                    .bg(rgb(0x666666))
                    .w(relative(width)),
            );
        }
    }

    bar.child(
        div()
            .h_full()
            .rounded(px(3.))
            .bg(rgb(ACCENT))
            .w(relative(frac)),
    )
    .cursor_pointer()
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

/// 🔊 + 音量滑块（原版 0~1、步长 0.1、宽 80）。
fn volume(view: &RootView) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(5.))
        .child(div().text_size(px(14.)).child("🔊"))
        .child(Slider::new(&view.volume).w(px(80.)))
}
