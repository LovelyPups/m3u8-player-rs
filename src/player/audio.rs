//! 音频输出：cpal 设备回调 + 环形缓冲（DESIGN §3.2 音频链路）。
//!
//! 解码线程把重采样后的 f32 交错样本压入环形缓冲；cpal 回调按设备格式
//! 转换后写出，并推进主时钟。缓冲容量固定约 3 秒（立体声 48k）。

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SizedSample};

use super::engine::Shared;

/// 环形缓冲（f32 交错样本，始终双声道；设备多声道时由回调映射/补零）。
pub struct AudioRing {
    inner: Mutex<VecDeque<f32>>,
    /// 容量（样本数）。
    cap: usize,
}

impl AudioRing {
    /// `seconds` 秒容量，按 48000 采样/秒 * 2 声道估算。
    pub fn new(seconds: usize) -> Self {
        Self {
            inner: Mutex::new(VecDeque::with_capacity(seconds * 48000 * 2)),
            cap: seconds * 48000 * 2,
        }
    }

    pub fn clear(&self) {
        self.inner.lock().unwrap().clear();
    }

    /// 当前缓冲样本数（诊断用）。
    pub fn level(&self) -> usize {
        self.inner.lock().unwrap().len()
    }

    /// 写入尽量多的样本，返回写入数量。
    pub fn push_some(&self, data: &[f32]) -> usize {
        let mut inner = self.inner.lock().unwrap();
        let space = self.cap.saturating_sub(inner.len());
        let n = space.min(data.len());
        inner.extend(data[..n].iter().copied());
        n
    }

    /// 填充输出缓冲：先取已有数据，不足补零；返回实际取出的样本数。
    pub fn fill(&self, out: &mut [f32]) -> usize {
        let mut inner = self.inner.lock().unwrap();
        let n = inner.len().min(out.len());
        for slot in out.iter_mut().take(n) {
            *slot = inner.pop_front().unwrap_or(0.0);
        }
        for slot in out.iter_mut().skip(n) {
            *slot = 0.0;
        }
        n
    }
}

/// 音频设备参数（解码线程据此创建重采样器）。
#[derive(Debug, Clone, Copy)]
pub struct AudioParams {
    pub sample_rate: u32,
    pub channels: u16,
}

/// 在后台线程构建并启动输出流，返回设备参数。
///
/// 线程持有 `cpal::Stream`（其可能非 Send），直到 `stop` 置位。
/// 设备初始化失败/超时返回 Err，调用方可降级为无声视频播放。
pub fn start(shared: Arc<Shared>, ring: Arc<AudioRing>) -> Result<AudioParams, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("audio-output".into())
        .spawn(move || {
            let result = build_stream(shared.clone(), ring);
            match result {
                Ok((params, stream)) => {
                    let _ = tx.send(Ok(params));
                    if let Err(e) = stream.play() {
                        eprintln!("cpal 启动失败: {e}");
                    }
                    while !shared.stop.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e));
                }
            }
        })
        .map_err(|e| format!("无法创建音频线程: {e}"))?;

    match rx.recv_timeout(Duration::from_secs(2)) {
        Ok(Ok(params)) => Ok(params),
        Ok(Err(e)) => Err(e),
        Err(_) => Err("音频设备初始化超时".into()),
    }
}

fn build_stream(
    shared: Arc<Shared>,
    ring: Arc<AudioRing>,
) -> Result<(AudioParams, cpal::Stream), String> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| "未找到音频输出设备".to_string())?;
    let supported = device
        .default_output_config()
        .map_err(|e| format!("获取默认音频配置失败: {e}"))?;
    let sample_format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();
    let channels = config.channels;
    let rate = config.sample_rate.0;

    let stream = match sample_format {
        cpal::SampleFormat::I8 => build::<i8>(&device, &config, &shared, &ring),
        cpal::SampleFormat::I16 => build::<i16>(&device, &config, &shared, &ring),
        cpal::SampleFormat::I24 => build::<cpal::I24>(&device, &config, &shared, &ring),
        cpal::SampleFormat::I32 => build::<i32>(&device, &config, &shared, &ring),
        cpal::SampleFormat::I64 => build::<i64>(&device, &config, &shared, &ring),
        cpal::SampleFormat::U8 => build::<u8>(&device, &config, &shared, &ring),
        cpal::SampleFormat::U16 => build::<u16>(&device, &config, &shared, &ring),
        cpal::SampleFormat::U32 => build::<u32>(&device, &config, &shared, &ring),
        cpal::SampleFormat::U64 => build::<u64>(&device, &config, &shared, &ring),
        cpal::SampleFormat::F32 => build::<f32>(&device, &config, &shared, &ring),
        cpal::SampleFormat::F64 => build::<f64>(&device, &config, &shared, &ring),
        _ => return Err(format!("不支持的音频采样格式: {sample_format}")),
    }
    .map_err(|e| format!("创建输出流失败: {e}"))?;

    Ok((
        AudioParams {
            sample_rate: rate,
            channels,
        },
        stream,
    ))
}

fn build<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    shared: &Arc<Shared>,
    ring: &Arc<AudioRing>,
) -> Result<cpal::Stream, cpal::BuildStreamError>
where
    T: SizedSample + FromSample<f32>,
{
    // 环形缓冲内始终是立体声交错样本
    let channels = config.channels.max(1) as usize;
    let shared = shared.clone();
    let ring = ring.clone();
    let mut scratch: Vec<f32> = Vec::new();

    device.build_output_stream(
        config,
        move |out: &mut [T], _| {
            if shared.paused.load(Ordering::Relaxed)
                || shared.prebuffering.load(Ordering::Relaxed)
            {
                for s in out.iter_mut() {
                    *s = T::from_sample(0.0);
                }
                return;
            }
            if scratch.len() < out.len() {
                scratch.resize(out.len(), 0.0);
            }
            let got = ring.fill(&mut scratch[..out.len()]);
            if got < out.len() {
                // 音频数据不足（欠载）：记一笔诊断，仍按真实时间推进时钟。
                shared.audio_underruns.fetch_add(1, Ordering::Relaxed);
            }
            let vol = f32::from_bits(shared.volume.load(Ordering::Relaxed));
            let frames = out.len() / channels;

            for (frame, chunk) in out.chunks_mut(channels).enumerate() {
                // 源为立体声：单声道设备取 L/R 平均，多声道设备前两声道取 L/R、其余补平均
                let (l, r) = if channels == 1 {
                    let base = frame * 2;
                    let l = scratch.get(base).copied().unwrap_or(0.0);
                    let r = scratch.get(base + 1).copied().unwrap_or(0.0);
                    let m = (l + r) / 2.0;
                    (m, m)
                } else {
                    let l = scratch.get(frame * 2).copied().unwrap_or(0.0);
                    let r = scratch.get(frame * 2 + 1).copied().unwrap_or(0.0);
                    (l, r)
                };
                for (ci, s) in chunk.iter_mut().enumerate() {
                    let v = match ci {
                        0 => l,
                        1 if channels > 1 => r,
                        _ => (l + r) / 2.0,
                    };
                    *s = T::from_sample(v * vol);
                }
            }

            // 主时钟：按声卡真实输出的帧数推进（含补零的静音段）。
            //
            // 关键：不能只累计「有数据的帧」。一旦某个回调没取到数据，时钟就会停住；
            // 时钟停住 → 视频按 PTS 等待 → 视频解码不再消费视频包 → 解复用阻塞在视频
            // 队列上、读不出后面的音频包 → 音频永远补不上来，形成永久死锁（实测
            // HLS 流播到 15s 就彻底卡死）。声卡是实时消耗的，时间线就该按实时走。
            shared.clock.advance_samples(frames as u64);
        },
        |e: cpal::StreamError| eprintln!("音频流错误: {e}"),
        None,
    )
}
