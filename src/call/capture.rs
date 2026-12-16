//! Camera / screen capture into LiveKit, and remote video into frames the UI
//! can paint.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use futures::StreamExt as _;
use livekit::webrtc::{
    desktop_capturer::{DesktopCaptureSourceType, DesktopCapturer, DesktopCapturerOptions},
    native::yuv_helper,
    prelude::RtcVideoTrack,
    video_frame::{I420Buffer, VideoBuffer, VideoFrame, VideoRotation},
    video_source::native::NativeVideoSource,
    video_stream::native::NativeVideoStream,
};

/// Latest decoded frame, BGRA, plus a generation counter for repaint checks.
#[derive(Clone, Debug)]
pub struct VideoFrameRgba {
    pub width: u32,
    pub height: u32,
    pub bgra: Arc<Vec<u8>>,
}

#[derive(Clone, Debug, Default)]
pub struct FrameSlot {
    inner: Arc<Mutex<Option<VideoFrameRgba>>>,
    generation: Arc<AtomicU64>,
}

impl FrameSlot {
    pub fn set(&self, frame: VideoFrameRgba) {
        if let Ok(mut g) = self.inner.lock() {
            *g = Some(frame);
        }
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    pub fn get(&self) -> Option<VideoFrameRgba> {
        self.inner.lock().ok().and_then(|g| g.clone())
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }
}

pub struct CaptureHandle {
    stop: Arc<AtomicBool>,
}

impl CaptureHandle {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for CaptureHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Convert an I420 frame to BGRA for display (downscaled to at most 960px wide).
fn i420_to_bgra(buffer: &I420Buffer) -> VideoFrameRgba {
    let (w, h) = (buffer.width(), buffer.height());
    let (sy, su, sv) = buffer.strides();
    let (y, u, v) = buffer.data();
    let mut out = vec![0u8; (w * h * 4) as usize];
    // libyuv "ARGB" is B,G,R,A in memory on little-endian, i.e. BGRA bytes.
    yuv_helper::i420_to_argb(y, sy, u, su, v, sv, &mut out, w * 4, w as i32, h as i32);
    VideoFrameRgba { width: w, height: h, bgra: Arc::new(out) }
}

/// Read frames from a remote video track into a slot (max ~15 fps for UI).
pub fn spawn_remote_video(track: RtcVideoTrack) -> FrameSlot {
    let slot = FrameSlot::default();
    let out = slot.clone();
    tokio::spawn(async move {
        let mut stream = NativeVideoStream::new(track);
        let mut last = Instant::now() - Duration::from_secs(1);
        while let Some(frame) = stream.next().await {
            if last.elapsed() < Duration::from_millis(66) {
                continue;
            }
            last = Instant::now();
            let mut i420 = frame.buffer.to_i420();
            if i420.width() > 960 {
                let scale = 960.0 / i420.width() as f32;
                i420 = i420.scale(960, (i420.height() as f32 * scale) as i32 & !1);
            }
            out.set(i420_to_bgra(&i420));
        }
    });
    slot
}

fn push_bgra(source: &NativeVideoSource, bgra: &[u8], stride: u32, width: u32, height: u32, start: Instant) {
    let w = width & !1;
    let h = height & !1;
    let mut buffer = I420Buffer::new(w, h);
    let (sy, su, sv) = buffer.strides();
    let (y, u, v) = buffer.data_mut();
    yuv_helper::argb_to_i420(bgra, stride, y, sy, u, su, v, sv, w as i32, h as i32);
    let mut frame = VideoFrame::new(VideoRotation::VideoRotation0, buffer);
    frame.timestamp_us = start.elapsed().as_micros() as i64;
    source.capture_frame(&frame);
}

fn preview_from_bgra(bgra: &[u8], stride: u32, width: u32, height: u32) -> VideoFrameRgba {
    // Keep a tightly-packed copy for display.
    let mut out = Vec::with_capacity((width * height * 4) as usize);
    for row in 0..height {
        let start = (row * stride) as usize;
        out.extend_from_slice(&bgra[start..start + (width * 4) as usize]);
    }
    VideoFrameRgba { width, height, bgra: Arc::new(out) }
}

pub fn list_cameras() -> Vec<String> {
    match nokhwa::query(nokhwa::utils::ApiBackend::Auto) {
        Ok(list) => list.into_iter().map(|c| c.human_name()).collect(),
        Err(_) => vec![],
    }
}

pub fn start_camera(name: Option<String>, source: NativeVideoSource, preview: FrameSlot) -> Result<CaptureHandle> {
    use nokhwa::{
        Camera,
        pixel_format::RgbAFormat,
        utils::{CameraIndex, RequestedFormat, RequestedFormatType},
    };
    let cameras = nokhwa::query(nokhwa::utils::ApiBackend::Auto).map_err(|e| anyhow!("カメラを列挙できません: {e}"))?;
    let info = match &name {
        Some(n) => cameras.iter().find(|c| &c.human_name() == n).or(cameras.first()),
        None => cameras.first(),
    }
    .ok_or_else(|| anyhow!("カメラが見つかりません"))?;
    let index: CameraIndex = info.index().clone();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = stop.clone();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    std::thread::Builder::new().name("camera".into()).spawn(move || {
        let format = RequestedFormat::new::<RgbAFormat>(RequestedFormatType::AbsoluteHighestFrameRate);
        let mut camera = match Camera::new(index, format) {
            Ok(c) => c,
            Err(e) => {
                let _ = ready_tx.send(Err(e.to_string()));
                return;
            }
        };
        if let Err(e) = camera.open_stream() {
            let _ = ready_tx.send(Err(e.to_string()));
            return;
        }
        let _ = ready_tx.send(Ok(()));
        let start = Instant::now();
        while !stop_thread.load(Ordering::Relaxed) {
            let Ok(buffer) = camera.frame() else { continue };
            let Ok(rgba) = buffer.decode_image::<RgbAFormat>() else { continue };
            let (w, h) = (rgba.width(), rgba.height());
            let mut bgra = rgba.into_raw();
            for px in bgra.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
            push_bgra(&source, &bgra, w * 4, w, h, start);
            preview.set(preview_from_bgra(&bgra, w * 4, w, h));
        }
        let _ = camera.stop_stream();
    })?;
    match ready_rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(())) => Ok(CaptureHandle { stop }),
        Ok(Err(e)) => Err(anyhow!("カメラを開けません: {e}")),
        Err(_) => Err(anyhow!("カメラの起動がタイムアウトしました")),
    }
}

pub fn start_screen(source: NativeVideoSource, preview: FrameSlot) -> Result<CaptureHandle> {
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = stop.clone();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    std::thread::Builder::new().name("screen".into()).spawn(move || {
        let options = DesktopCapturerOptions::new(DesktopCaptureSourceType::Screen);
        let Some(mut capturer) = DesktopCapturer::new(options) else {
            let _ = ready_tx.send(Err("画面キャプチャを初期化できません".into()));
            return;
        };
        let first = capturer.get_source_list().into_iter().next();
        let start = Instant::now();
        let src = source.clone();
        let pv = preview.clone();
        let mut frames = 0u64;
        capturer.start_capture(first, move |result| {
            let Ok(frame) = result else { return };
            let (w, h) = (frame.width() as u32, frame.height() as u32);
            push_bgra(&src, frame.data(), frame.stride(), w, h, start);
            frames += 1;
            if frames % 3 == 0 {
                pv.set(preview_from_bgra(frame.data(), frame.stride(), w, h));
            }
        });
        let _ = ready_tx.send(Ok(()));
        while !stop_thread.load(Ordering::Relaxed) {
            capturer.capture_frame();
            std::thread::sleep(Duration::from_millis(66));
        }
    })?;
    match ready_rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(())) => Ok(CaptureHandle { stop }),
        Ok(Err(e)) => Err(anyhow!(e)),
        Err(_) => Err(anyhow!("画面キャプチャの起動がタイムアウトしました")),
    }
}
