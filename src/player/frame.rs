//! 视频帧：swscale 输出的紧凑 BGRA8 数据（DESIGN §3.4/§5.4）。
//!
//! 直接使用 BGRA 是为了省掉 GPUI 绘制前的一次通道交换（GPUI 内部即 BGRA）。
//! `FramePool` 复用缓冲区，稳态下解码侧尽量零分配。

use std::sync::Mutex;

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

/// 帧缓冲区池：present/覆盖丢弃时还回，解码时取用。
pub struct FramePool {
    inner: Mutex<Vec<Vec<u8>>>,
}

impl FramePool {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Vec::with_capacity(4)),
        }
    }

    /// 取一块至少 `need` 容量的缓冲（长度清零，capacity 保留）。
    pub fn take(&self, need: usize) -> Vec<u8> {
        let mut pool = self.inner.lock().unwrap();
        while let Some(mut buf) = pool.pop() {
            if buf.capacity() >= need {
                buf.clear();
                return buf;
            }
        }
        Vec::with_capacity(need)
    }

    /// 还回缓冲（清空内容）；池满则丢弃。
    pub fn give(&self, mut buf: Vec<u8>) {
        buf.clear();
        let mut pool = self.inner.lock().unwrap();
        if pool.len() < 8 {
            pool.push(buf);
        }
    }
}

impl Default for FramePool {
    fn default() -> Self {
        Self::new()
    }
}

/// 从 swscale 输出拷入紧凑 BGRA：`stride == width*4` 时单次拷贝。
pub fn copy_bgra_plane(
    data0: &[u8],
    stride: usize,
    width: u32,
    height: u32,
    pool: &FramePool,
) -> Option<Vec<u8>> {
    let row_bytes = width as usize * 4;
    let need = row_bytes.checked_mul(height as usize)?;
    let mut out = pool.take(need);
    out.resize(need, 0);
    if stride == row_bytes {
        if data0.len() < need {
            pool.give(out);
            return None;
        }
        out.copy_from_slice(&data0[..need]);
    } else {
        for y in 0..height as usize {
            let start = y * stride;
            let end = start + row_bytes;
            if end > data0.len() {
                pool.give(out);
                return None;
            }
            let dst = y * row_bytes;
            out[dst..dst + row_bytes].copy_from_slice(&data0[start..end]);
        }
    }
    Some(out)
}
