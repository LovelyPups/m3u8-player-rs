//! 视频画面区（原版 .video-area：黑底 + 居中占位）。
//!
//! M2：有帧 → GPUI `img` 绘制 BGRA 帧；播放错误 → 居中错误文案 + 重试；
//! 无播放源 → 原版占位文案；加载中 → 加载提示（DESIGN §3.4 / §5.1）。

use gpui_kit::*;

use crate::app::RootView;
use crate::state::PlaybackSource;

use super::{ERROR, PLACEHOLDER};

pub fn render(view: &RootView, cx: &mut Context<RootView>) -> Div {
    div()
        .flex_1()
        .min_w(px(0.))
        .flex()
        .items_center()
        .justify_center()
        .bg(rgb(0x000000))
        .child(content(view, cx))
}

fn content(view: &RootView, cx: &mut Context<RootView>) -> Div {
    let state = &view.state;

    if let Some(err) = &view.play_error {
        return error_view(cx, err);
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
            .text_size(px(18.))
            .text_color(rgb(PLACEHOLDER))
            .child("选择一个视频开始播放"),
        _ if view.loading => div()
            .text_size(px(14.))
            .text_color(rgb(0x999999))
            .child("正在加载视频…"),
        _ if !view.has_video => div()
            .text_size(px(14.))
            .text_color(rgb(0x999999))
            .child("无视频画面（仅音频）"),
        _ => div()
            .text_size(px(14.))
            .text_color(rgb(0x999999))
            .child("正在解码…"),
    }
}

/// 播放错误：红色文案 + 重试按钮（修复原版 2.3 第 4 条无错误提示缺陷）。
fn error_view(cx: &mut Context<RootView>, err: &str) -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(14.))
        .px(px(24.))
        .child(
            div()
                .text_size(px(15.))
                .text_color(rgb(ERROR))
                .text_center()
                .max_w(px(560.))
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
                .rounded(px(5.))
                .bg(rgb(super::ACCENT))
                .text_color(rgb(0xffffff))
                .text_size(px(14.))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(super::ACCENT_HOVER)))
                .on_click(cx.listener(|this, _, _, cx| this.retry_playback(cx)))
                .child("重试"),
        )
}
