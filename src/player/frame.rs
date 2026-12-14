//! 视频帧：swscale 输出的紧凑 BGRA8 数据（DESIGN §3.4/§5.4）。
//!
//! 直接使用 BGRA 是为了省掉 GPUI 绘制前的一次通道交换（GPUI 内部即 BGRA）。

/// 一帧视频画面（BGRA8，行间无 padding）。
#[derive(Debug, Clone)]
pub struct VideoFrame {
    /// 像素数据，长度 = width * height * 4。
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// 相对流起点的时间（秒）。
    pub pts: f64,
}

impl VideoFrame {
    /// 包装为 GPUI 可绘制的图像（零拷贝：数据直接移交 buffer）。
    pub fn into_render_image(self) -> Option<std::sync::Arc<gpui_kit::RenderImage>> {
        let buffer = image::RgbaImage::from_raw(self.width, self.height, self.data)?;
        let frame = image::Frame::new(buffer);
        Some(std::sync::Arc::new(gpui_kit::RenderImage::new(vec![frame])))
    }
}
