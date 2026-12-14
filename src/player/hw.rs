//! 硬件解码：按平台尝试 VAAPI / D3D11VA / VideoToolbox，失败则软解。
//!
//! 当前路径仍会 `av_hwframe_transfer_data` 回系统内存再 swscale→BGRA，
//! 主要降低解码 CPU；零拷贝纹理交给 GPUI 属于后续工程。

use ffmpeg_next as ffmpeg;
use ffmpeg::ffi::*;
use ffmpeg::format::Pixel;
use ffmpeg::util::frame::video::Video as VideoRaw;

/// 尝试为解码器挂上硬件设备；返回设备类型名（诊断用）。失败保持软解。
pub fn try_attach_hwaccel(ctx: &mut ffmpeg::codec::context::Context) -> Option<&'static str> {
    let candidates: &[AVHWDeviceType] = {
        #[cfg(target_os = "linux")]
        {
            &[
                AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
                AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA,
            ]
        }
        #[cfg(target_os = "windows")]
        {
            &[
                AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA,
                AVHWDeviceType::AV_HWDEVICE_TYPE_DXVA2,
            ]
        }
        #[cfg(target_os = "macos")]
        {
            &[AVHWDeviceType::AV_HWDEVICE_TYPE_VIDEOTOOLBOX]
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
        {
            &[]
        }
    };

    for &ty in candidates {
        unsafe {
            let mut hw_device: *mut AVBufferRef = std::ptr::null_mut();
            let err = av_hwdevice_ctx_create(
                &mut hw_device,
                ty,
                std::ptr::null(),
                std::ptr::null_mut(),
                0,
            );
            if err < 0 || hw_device.is_null() {
                continue;
            }
            let avctx = ctx.as_mut_ptr();
            if !(*avctx).hw_device_ctx.is_null() {
                av_buffer_unref(&mut (*avctx).hw_device_ctx);
            }
            (*avctx).hw_device_ctx = av_buffer_ref(hw_device);
            av_buffer_unref(&mut hw_device);
            if (*avctx).hw_device_ctx.is_null() {
                continue;
            }
            return Some(hw_type_name(ty));
        }
    }
    None
}

fn hw_type_name(ty: AVHWDeviceType) -> &'static str {
    match ty {
        AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI => "vaapi",
        AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA => "cuda",
        AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA => "d3d11va",
        AVHWDeviceType::AV_HWDEVICE_TYPE_DXVA2 => "dxva2",
        AVHWDeviceType::AV_HWDEVICE_TYPE_VIDEOTOOLBOX => "videotoolbox",
        _ => "hw",
    }
}

/// 若 `frame` 在 GPU 上，下载到系统内存帧；否则原样返回。
pub fn download_if_hw(frame: VideoRaw) -> VideoRaw {
    unsafe {
        let raw_fmt = (*frame.as_ptr()).format;
        let fmt = Pixel::from(std::mem::transmute::<i32, AVPixelFormat>(raw_fmt));
        let is_hw = matches!(
            fmt,
            Pixel::VAAPI
                | Pixel::CUDA
                | Pixel::DXVA2_VLD
                | Pixel::D3D11
                | Pixel::D3D11VA_VLD
                | Pixel::VIDEOTOOLBOX
                | Pixel::QSV
                | Pixel::VULKAN
        );
        if !is_hw {
            return frame;
        }
        let mut sw = VideoRaw::empty();
        let err = av_hwframe_transfer_data(sw.as_mut_ptr(), frame.as_ptr(), 0);
        if err < 0 {
            return frame;
        }
        (*sw.as_mut_ptr()).pts = (*frame.as_ptr()).pts;
        (*sw.as_mut_ptr()).pkt_dts = (*frame.as_ptr()).pkt_dts;
        (*sw.as_mut_ptr()).time_base = (*frame.as_ptr()).time_base;
        (*sw.as_mut_ptr()).color_range = (*frame.as_ptr()).color_range;
        (*sw.as_mut_ptr()).color_primaries = (*frame.as_ptr()).color_primaries;
        (*sw.as_mut_ptr()).color_trc = (*frame.as_ptr()).color_trc;
        (*sw.as_mut_ptr()).colorspace = (*frame.as_ptr()).colorspace;
        sw
    }
}
