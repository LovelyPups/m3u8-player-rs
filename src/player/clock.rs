//! 主时钟（DESIGN §3.2：音频主时钟，无音频时退化为系统时钟）。
//!
//! - 音频模式（`rate > 0`）：位置 = 基准 + 已播放样本数 / 采样率；
//!   样本数由 cpal 输出回调推进（`advance_samples`）。
//! - 系统模式（`rate == 0`）：位置 = 基准 + 播放经过的墙钟时间。

use std::sync::Mutex;
use std::time::Instant;

pub struct Clock {
    inner: Mutex<Inner>,
}

struct Inner {
    /// 播放位置基准（秒）。
    base: f64,
    /// 自基准起累计播放的样本数（仅音频模式）。
    samples: u64,
    /// 采样率；0 表示系统时钟模式。
    rate: u32,
    playing: bool,
    /// 系统时钟模式的基准时刻。
    started: Instant,
}

impl Clock {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                base: 0.0,
                samples: 0,
                rate: 0,
                playing: false,
                started: Instant::now(),
            }),
        }
    }

    /// 当前播放位置（秒）。
    pub fn position(&self) -> f64 {
        let g = self.inner.lock().unwrap();
        if g.rate > 0 {
            g.base + g.samples as f64 / g.rate as f64
        } else if g.playing {
            g.base + g.started.elapsed().as_secs_f64()
        } else {
            g.base
        }
    }

    /// 是否处于播放状态（预缓冲/暂停时为 false）。
    pub fn playing(&self) -> bool {
        self.inner.lock().unwrap().playing
    }

    /// 设置音频采样率（0 切回系统时钟模式）。切换时折叠当前进度到基准。
    pub fn set_audio_rate(&self, rate: u32) {
        let mut g = self.inner.lock().unwrap();
        let now = if g.rate > 0 {
            g.base + g.samples as f64 / g.rate as f64
        } else if g.playing {
            g.base + g.started.elapsed().as_secs_f64()
        } else {
            g.base
        };
        g.base = now;
        g.samples = 0;
        g.rate = rate;
        g.started = Instant::now();
    }

    /// cpal 回调每输出 `n` 个样本调用一次（音频模式、播放中才累加）。
    pub fn advance_samples(&self, n: u64) {
        let mut g = self.inner.lock().unwrap();
        if g.rate > 0 && g.playing {
            g.samples += n;
        }
    }

    /// 播放/暂停。暂停时把当前进度折叠进基准。
    pub fn set_playing(&self, playing: bool) {
        let mut g = self.inner.lock().unwrap();
        if g.playing == playing {
            return;
        }
        let now = if g.rate > 0 {
            g.base + g.samples as f64 / g.rate as f64
        } else if g.playing {
            g.base + g.started.elapsed().as_secs_f64()
        } else {
            g.base
        };
        g.base = now;
        g.samples = 0;
        g.playing = playing;
        g.started = Instant::now();
    }

    /// 重置到指定位置（打开/seek 时），保留播放/暂停状态。
    pub fn reset(&self, secs: f64) {
        let mut g = self.inner.lock().unwrap();
        g.base = secs.max(0.0);
        g.samples = 0;
        g.started = Instant::now();
    }
}

impl Default for Clock {
    fn default() -> Self {
        Self::new()
    }
}
