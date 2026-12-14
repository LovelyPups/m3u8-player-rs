//! 音频输出：cpal 设备回调 + 无锁 SPSC 环形缓冲（DESIGN §3.2 音频链路）。
//!
//! 解码线程持有 `AudioProducer`，cpal 回调持有 `AudioConsumer`；两侧互不抢 Mutex。
//! 写入/读取用 `write_chunk` / `read_chunk` + `as_slices` 批量拷贝。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SizedSample};
use rtrb::RingBuffer;

use super::engine::Shared;

/// 解码侧写入端（仅音频解码线程持有）。
pub struct AudioProducer {
    producer: rtrb::Producer<f32>,
    level: Arc<AtomicUsize>,
    flush: Arc<AtomicBool>,
    space: Arc<(Mutex<()>, Condvar)>,
    cap: usize,
}

/// 声卡回调读取端（仅 cpal 回调持有）。
pub struct AudioConsumer {
    consumer: rtrb::Consumer<f32>,
    level: Arc<AtomicUsize>,
    flush: Arc<AtomicBool>,
    space: Arc<(Mutex<()>, Condvar)>,
}

/// 供 ticker / 预缓冲查询水位（无锁）。
#[derive(Clone)]
pub struct AudioLevel(Arc<AtomicUsize>);

impl AudioLevel {
    pub fn get(&self) -> usize {
        self.0.load(Ordering::Relaxed)
    }
}

/// 创建 SPSC 环：容量按 `seconds` 秒立体声 48k 估算。
pub fn split_ring(seconds: usize) -> (AudioProducer, AudioConsumer, AudioLevel) {
    let cap = seconds * 48000 * 2;
    let (producer, consumer) = RingBuffer::new(cap);
    let level = Arc::new(AtomicUsize::new(0));
    let flush = Arc::new(AtomicBool::new(false));
    let space = Arc::new((Mutex::new(()), Condvar::new()));
    (
        AudioProducer {
            producer,
            level: level.clone(),
            flush: flush.clone(),
            space: space.clone(),
            cap,
        },
        AudioConsumer {
            consumer,
            level: level.clone(),
            flush,
            space,
        },
        AudioLevel(level),
    )
}

impl AudioProducer {
    /// seek 时请求消费者排空环（无锁侧只置位）。
    pub fn request_flush(&self) {
        self.flush.store(true, Ordering::Release);
        self.space.1.notify_all();
    }

    /// 写入尽量多的样本；环满时 Condvar 等待消费者腾出空间。
    /// 返回写入数量；stop/seek flush 中断时可能少于 `data.len()`。
    pub fn push_some(&mut self, data: &[f32], shared: &Shared) -> usize {
        let mut offset = 0usize;
        while offset < data.len() {
            if shared.stop.load(Ordering::Relaxed) || shared.seeking.load(Ordering::Relaxed) {
                break;
            }
            if self.flush.load(Ordering::Acquire) {
                // 等消费者排空后再写
                let (lock, cv) = &*self.space;
                let guard = lock.lock().unwrap();
                let _ = cv
                    .wait_timeout(guard, Duration::from_millis(4))
                    .unwrap();
                continue;
            }
            let space = self.producer.slots();
            if space == 0 {
                if shared.paused.load(Ordering::Relaxed) {
                    let (lock, cv) = &*self.space;
                    let guard = lock.lock().unwrap();
                    let _ = cv
                        .wait_timeout(guard, Duration::from_millis(50))
                        .unwrap();
                    continue;
                }
                let (lock, cv) = &*self.space;
                let guard = lock.lock().unwrap();
                let _ = cv
                    .wait_timeout(guard, Duration::from_millis(4))
                    .unwrap();
                continue;
            }
            let n = space.min(data.len() - offset);
            match self.producer.write_chunk(n) {
                Ok(mut chunk) => {
                    let (a, b) = chunk.as_mut_slices();
                    let mid = a.len();
                    a.copy_from_slice(&data[offset..offset + mid]);
                    if !b.is_empty() {
                        b.copy_from_slice(&data[offset + mid..offset + n]);
                    }
                    chunk.commit_all();
                    self.level.fetch_add(n, Ordering::Relaxed);
                    offset += n;
                }
                Err(_) => {
                    let (lock, cv) = &*self.space;
                    let guard = lock.lock().unwrap();
                    let _ = cv
                        .wait_timeout(guard, Duration::from_millis(4))
                        .unwrap();
                }
            }
        }
        offset
    }

    #[allow(dead_code)]
    pub fn capacity(&self) -> usize {
        self.cap
    }
}

impl AudioConsumer {
    /// 填充输出缓冲：批量 `as_slices` 拷贝；不足补零。返回实际取出的样本数。
    pub fn fill(&mut self, out: &mut [f32]) -> usize {
        if self.flush.swap(false, Ordering::AcqRel) {
            // seek 排空：丢掉环内全部样本
            while let Ok(chunk) = self.consumer.read_chunk(self.consumer.slots().max(1)) {
                let n = chunk.len();
                chunk.commit_all();
                self.level.fetch_sub(n.min(self.level.load(Ordering::Relaxed)), Ordering::Relaxed);
                if self.consumer.slots() == 0 {
                    break;
                }
            }
            self.level.store(0, Ordering::Relaxed);
            self.space.1.notify_all();
            for s in out.iter_mut() {
                *s = 0.0;
            }
            return 0;
        }

        let available = self.consumer.slots().min(out.len());
        if available == 0 {
            for s in out.iter_mut() {
                *s = 0.0;
            }
            return 0;
        }
        let n = match self.consumer.read_chunk(available) {
            Ok(chunk) => {
                let (a, b) = chunk.as_slices();
                let mid = a.len();
                out[..mid].copy_from_slice(a);
                if !b.is_empty() {
                    out[mid..mid + b.len()].copy_from_slice(b);
                }
                let got = chunk.len();
                chunk.commit_all();
                got
            }
            Err(_) => 0,
        };
        if n > 0 {
            self.level
                .fetch_sub(n.min(self.level.load(Ordering::Relaxed)), Ordering::Relaxed);
            self.space.1.notify_all();
        }
        for s in out.iter_mut().skip(n) {
            *s = 0.0;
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
/// `AudioConsumer` 被移入回调，仅实时线程使用。
pub fn start(
    shared: Arc<Shared>,
    consumer: AudioConsumer,
) -> Result<AudioParams, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("audio-output".into())
        .spawn(move || {
            let result = build_stream(shared.clone(), consumer);
            match result {
                Ok((params, stream)) => {
                    let _ = tx.send(Ok(params));
                    if let Err(e) = stream.play() {
                        eprintln!("cpal 启动失败: {e}");
                    }
                    // 停播：Condvar 等待 stop，避免固定间隔空转。
                    let mut guard = shared.wake_lock.lock().unwrap();
                    while !shared.stop.load(Ordering::Relaxed) {
                        let (g, _) = shared
                            .wake_cv
                            .wait_timeout(guard, Duration::from_millis(200))
                            .unwrap();
                        guard = g;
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
    consumer: AudioConsumer,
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
        cpal::SampleFormat::I8 => build::<i8>(&device, &config, &shared, consumer),
        cpal::SampleFormat::I16 => build::<i16>(&device, &config, &shared, consumer),
        cpal::SampleFormat::I24 => build::<cpal::I24>(&device, &config, &shared, consumer),
        cpal::SampleFormat::I32 => build::<i32>(&device, &config, &shared, consumer),
        cpal::SampleFormat::I64 => build::<i64>(&device, &config, &shared, consumer),
        cpal::SampleFormat::U8 => build::<u8>(&device, &config, &shared, consumer),
        cpal::SampleFormat::U16 => build::<u16>(&device, &config, &shared, consumer),
        cpal::SampleFormat::U32 => build::<u32>(&device, &config, &shared, consumer),
        cpal::SampleFormat::U64 => build::<u64>(&device, &config, &shared, consumer),
        cpal::SampleFormat::F32 => build::<f32>(&device, &config, &shared, consumer),
        cpal::SampleFormat::F64 => build::<f64>(&device, &config, &shared, consumer),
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
    mut consumer: AudioConsumer,
) -> Result<cpal::Stream, cpal::BuildStreamError>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels.max(1) as usize;
    let shared = shared.clone();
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
            let got = consumer.fill(&mut scratch[..out.len()]);
            if got < out.len() {
                shared.audio_underruns.fetch_add(1, Ordering::Relaxed);
            }
            let vol = f32::from_bits(shared.volume.load(Ordering::Relaxed));
            let frames = out.len() / channels;

            for (frame, chunk) in out.chunks_mut(channels).enumerate() {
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

            shared.clock.advance_samples(frames as u64);
        },
        |e: cpal::StreamError| eprintln!("音频流错误: {e}"),
        None,
    )
}
