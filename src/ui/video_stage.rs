//! 视频画面区：画面铺满 + 叠加层（徽标 / 中央播放键 / 右上入口 / toast / 控制条）。
//!
//! 参考图的关键：画面是主角，控制条贴底悬浮而不是另占一行。
//! 所有叠加元素用 absolute 定位在同一 relative 容器里，绘制顺序即命中顺序：
//! 越靠后的 child 越在上层，因此控制条最后绘制以保证可点击。

use gpui_kit::base::ElementExt;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::app::RootView;
use crate::state::PlaybackSource;

use super::{ACCENT, ACCENT_SOFT, CANVAS, ERROR, PLACEHOLDER, RAISED, TEXT, TEXT_MUTED};

pub fn render(view: &RootView, cx: &mut Context<RootView>) -> Div {
    let video_bounds = view.video_bounds.clone();
    div()
        .relative()
        .flex_1()
        .min_w(px(0.))
        .bg(rgb(CANVAS))
        .on_prepaint(move |prepainted, _, _| video_bounds.set(prepainted))
        .child(frame_layer(view))
        .child(top_badges(view))
        .child(error_overlay(view, cx))
        .child(center_button(view, cx))
        .child(top_actions(view, cx))
        .child(super::bottom_bar::toast_overlay(view))
        .child(super::control_bar::render(view, cx))
}

/// 画面本身：有帧绘制帧，否则按错误 / 加载 / 无视频 / 空源给出占位。
fn frame_layer(view: &RootView) -> Div {
    div()
        .absolute()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgb(0x000000))
        .child(content(view))
}

fn content(view: &RootView) -> Div {
    let state = &view.state;

    if view.play_error.is_some() {
        return div(); // 错误文案与重试在单独叠加层，避免与画面抢占命中
    }

    if let Some(frame) = &view.video_frame {
        return div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                img(frame.clone())
                    .object_fit(ObjectFit::Contain)
                    .size_full(),
            );
    }

    match &state.source {
        PlaybackSource::None => div()
            .text_size(px(16.))
            .text_color(rgb(PLACEHOLDER))
            .child("打开播放列表或输入 m3u8 链接开始播放"),
        _ if view.loading => div()
            .text_size(px(13.))
            .text_color(rgb(TEXT_MUTED))
            .child("正在加载视频…"),
        _ if !view.has_video => div()
            .text_size(px(13.))
            .text_color(rgb(TEXT_MUTED))
            .child("无视频画面（仅音频）"),
        _ => div()
            .text_size(px(13.))
            .text_color(rgb(TEXT_MUTED))
            .child("正在解码…"),
    }
}

/// 左上角徽标 + 文件名：徽标表达真实可知的流类型，不伪造编码/分辨率元数据。
fn top_badges(view: &RootView) -> Div {
    let state = &view.state;
    let has_source = !matches!(state.source, PlaybackSource::None);

    let badges = if !has_source {
        div()
    } else if state.is_live {
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(super::badge("HLS", ACCENT_SOFT, ACCENT))
            .child(super::badge("直播", RAISED, ERROR))
    } else {
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(super::badge("HLS", ACCENT_SOFT, ACCENT))
            .child(super::badge("点播", RAISED, TEXT_MUTED))
    };

    div()
        .absolute()
        .top(px(16.))
        .left(px(18.))
        .w(relative(0.5))
        .flex()
        .items_center()
        .gap(px(10.))
        .child(badges)
        .when(has_source, |this| {
            this.child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(TEXT))
                    .text_ellipsis()
                    .child(state.current_name().unwrap_or_default()),
            )
        })
}

/// 中央圆形播放键：全尺寸透明命中层做居中，按钮本体固定 52px。
/// 播放中降低不透明度，暂停时更突出；与参考图一致。
fn center_button(view: &RootView, cx: &mut Context<RootView>) -> Div {
    let has_source = !matches!(view.state.source, PlaybackSource::None);
    if !has_source || view.play_error.is_some() {
        return div();
    }

    let glyph = if view.state.playing { "⏸" } else { "▶" };
    let opacity = if view.state.playing { 0.65 } else { 0.95 };

    div()
        .absolute()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .id("stage-play")
                .flex()
                .items_center()
                .justify_center()
                .w(px(52.))
                .h(px(52.))
                .rounded(px(26.))
                .bg(rgb(RAISED))
                .text_color(rgb(TEXT))
                .text_size(px(20.))
                .cursor_pointer()
                .opacity(opacity)
                .hover(|style| style.bg(rgb(super::RAISED_HOVER)))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.state.toggle_play();
                    this.sync_player(cx);
                }))
                .child(glyph),
        )
}

/// 右上角悬浮入口：打开媒体源、锁定控制条。
/// 两个按钮在中央命中层之后绘制，保证可点击。
fn top_actions(view: &RootView, cx: &mut Context<RootView>) -> Div {
    div()
        .absolute()
        .top(px(16.))
        .right(px(18.))
        .flex()
        .items_center()
        .gap(px(8.))
        .child(
            super::round_button("stage-open-source", "⊕").on_click(cx.listener(|this, _, _, cx| {
                this.source_bar_open = !this.source_bar_open;
                cx.notify();
            })),
        )
        .child(
            super::round_button("stage-lock", if view.controls_locked { "🔒" } else { "🔓" })
                .on_click(cx.listener(|this, _, _, cx| {
                    this.controls_locked = !this.controls_locked;
                    cx.notify();
                })),
        )
}

/// 播放错误覆盖层：说明原因 + 明确的重试入口。
/// 单独暴露给 app 使用；平时 video_stage 只在有错误时调用。
pub fn error_overlay(view: &RootView, cx: &mut Context<RootView>) -> Div {
    let Some(err) = &view.play_error else {
        return div();
    };

    div()
        .absolute()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(14.))
        .px(px(24.))
        .child(
            div()
                .text_size(px(14.))
                .text_color(rgb(ERROR))
                .text_center()
                .child(format!("播放失败：{err}")),
        )
        .child(
            div()
                .id("stage-retry")
                .flex()
                .items_center()
                .justify_center()
                .h(px(34.))
                .px(px(18.))
                .rounded(px(6.))
                .bg(rgb(ACCENT))
                .text_color(rgb(0xffffff))
                .text_size(px(13.))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(super::ACCENT_HOVER)))
                .on_click(cx.listener(|this, _, _, cx| this.retry_playback(cx)))
                .child("重试"),
        )
}
