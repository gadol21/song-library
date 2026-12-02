//! Real-time H.264 MP4 video frame player for imported karaoke videos in Slint.
//!
//! Uses `crate::h264::FrameReader` (OpenH264) on a dedicated background thread synchronized to
//! the audio playback clock (`target_time_ms`), downscaling large frames to at most 960x540 RGB8
//! so both the Preview Modal and Fullscreen Live Stage render smoothly at up to 30 fps.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use slint::{Image, Rgb8Pixel, SharedPixelBuffer};

use crate::h264::{FrameReader, SourceFrame};

struct DecodedFrame {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
    generation: u64,
}

struct SharedVideo {
    target_ms: AtomicU64,
    seek_requested: AtomicBool,
    stop: AtomicBool,
    latest: Mutex<Option<DecodedFrame>>,
}

pub struct VideoPlayer {
    path: Option<PathBuf>,
    shared: Option<Arc<SharedVideo>>,
    worker: Option<JoinHandle<()>>,
    last_seen_gen: u64,
    cached_image: Option<Image>,
}

impl Default for VideoPlayer {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        self.stop();
    }
}

impl VideoPlayer {
    pub fn new() -> Self {
        Self {
            path: None,
            shared: None,
            worker: None,
            last_seen_gen: 0,
            cached_image: None,
        }
    }

    pub fn open(&mut self, path: &Path) {
        self.stop();
        let path_buf = path.to_path_buf();
        let shared = Arc::new(SharedVideo {
            target_ms: AtomicU64::new(0),
            seek_requested: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            latest: Mutex::new(None),
        });
        let sh = Arc::clone(&shared);
        let p = path_buf.clone();
        let handle = thread::spawn(move || decoder_loop(&p, &sh));
        self.path = Some(path_buf);
        self.shared = Some(shared);
        self.worker = Some(handle);
        self.last_seen_gen = 0;
        self.cached_image = None;
    }

    pub fn stop(&mut self) {
        if let Some(sh) = &self.shared {
            sh.stop.store(true, Ordering::Relaxed);
        }
        // Detach so closing or switching videos never stalls the UI thread.
        let _ = self.worker.take();
        self.shared = None;
        self.path = None;
        self.last_seen_gen = 0;
        self.cached_image = None;
    }

    pub fn is_open(&self) -> bool {
        self.shared.is_some()
    }

    pub fn set_time(&self, seconds: f64, is_seek: bool) {
        if let Some(sh) = &self.shared {
            let ms = (seconds.max(0.0) * 1000.0).round() as u64;
            let prev = sh.target_ms.swap(ms, Ordering::Relaxed);
            if is_seek || ms + 400 < prev {
                sh.seek_requested.store(true, Ordering::Relaxed);
            }
        }
    }

    /// Returns the current Slint `Image` frame if one has been decoded.
    pub fn current_image(&mut self) -> Option<Image> {
        if let Some(sh) = &self.shared {
            if let Ok(guard) = sh.latest.lock() {
                if let Some(frame) = guard.as_ref() {
                    if frame.generation != self.last_seen_gen {
                        let buf = SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
                            &frame.rgb,
                            frame.width,
                            frame.height,
                        );
                        self.cached_image = Some(Image::from_rgb8(buf));
                        self.last_seen_gen = frame.generation;
                    }
                }
            }
        }
        self.cached_image.clone()
    }
}

fn decoder_loop(path: &Path, shared: &SharedVideo) {
    let Ok(mut reader) = FrameReader::open(path) else {
        return;
    };
    let mut next_frame: Option<SourceFrame> = reader.next_frame().ok().flatten();
    let mut generation = 1u64;

    // Immediately push the very first frame so a paused preview shows the poster
    if let Some(ref f) = next_frame {
        publish_frame(shared, f, generation);
        generation += 1;
    }

    while !shared.stop.load(Ordering::Relaxed) {
        if shared.seek_requested.swap(false, Ordering::Relaxed) {
            let target_s = shared.target_ms.load(Ordering::Relaxed) as f64 / 1000.0;
            let need_reopen = next_frame.as_ref().is_none_or(|f| f.time > target_s + 0.05);
            if need_reopen {
                match FrameReader::open(path) {
                    Ok(r) => {
                        reader = r;
                        next_frame = reader.next_frame().ok().flatten();
                    }
                    Err(_) => break,
                }
            }
            // Fast-forward frames until reaching target_s
            let mut last_before = next_frame.take();
            while !shared.stop.load(Ordering::Relaxed) {
                let Some(f) = reader.next_frame().ok().flatten() else {
                    break;
                };
                if f.time > target_s {
                    next_frame = Some(f);
                    break;
                }
                last_before = Some(f);
            }
            if let Some(ref f) = last_before {
                publish_frame(shared, f, generation);
                generation += 1;
            }
            continue;
        }

        let target_s = shared.target_ms.load(Ordering::Relaxed) as f64 / 1000.0;
        if let Some(ref f) = next_frame {
            if f.time <= target_s + 0.02 {
                // Consume and skip ahead if multiple frames fell behind
                let mut chosen = next_frame.take().unwrap();
                while !shared.stop.load(Ordering::Relaxed) {
                    let Some(peek) = reader.next_frame().ok().flatten() else {
                        break;
                    };
                    if peek.time <= target_s + 0.02 {
                        chosen = peek;
                    } else {
                        next_frame = Some(peek);
                        break;
                    }
                }
                publish_frame(shared, &chosen, generation);
                generation += 1;
                continue;
            }
        }
        thread::sleep(Duration::from_millis(12));
    }
}

fn publish_frame(shared: &SharedVideo, frame: &SourceFrame, generation: u64) {
    let (w, h, rgb) = yuv420_to_rgb_scaled(frame, 960, 540);
    if let Ok(mut guard) = shared.latest.lock() {
        *guard = Some(DecodedFrame {
            width: w,
            height: h,
            rgb,
            generation,
        });
    }
}

/// Converts a planar YUV 4:2:0 `SourceFrame` into RGB8, downscaling cleanly if larger than max dims.
fn yuv420_to_rgb_scaled(frame: &SourceFrame, max_w: usize, max_h: usize) -> (u32, u32, Vec<u8>) {
    let sw = frame.width.max(1);
    let sh = frame.height.max(1);
    let scale = ((sw as f64 / max_w as f64).max(sh as f64 / max_h as f64)).max(1.0);
    let dw = ((sw as f64 / scale).round() as usize).max(1);
    let dh = ((sh as f64 / scale).round() as usize).max(1);

    let mut rgb = vec![0u8; dw * dh * 3];
    let uv_w = sw / 2;
    let bt709 = frame.color.bt709;
    let full = frame.color.full_range;

    for dy in 0..dh {
        let sy = (dy * sh / dh).min(sh - 1);
        let uy = sy / 2;
        for dx in 0..dw {
            let sx = (dx * sw / dw).min(sw - 1);
            let ux = sx / 2;
            let y_raw = frame.y.get(sy * sw + sx).copied().unwrap_or(16) as f32;
            let u_raw = frame.u.get(uy * uv_w + ux).copied().unwrap_or(128) as f32;
            let v_raw = frame.v.get(uy * uv_w + ux).copied().unwrap_or(128) as f32;

            let y = if full {
                y_raw
            } else {
                (y_raw - 16.0) * (255.0 / 219.0)
            };
            let cb = if full {
                u_raw - 128.0
            } else {
                (u_raw - 128.0) * (255.0 / 224.0)
            };
            let cr = if full {
                v_raw - 128.0
            } else {
                (v_raw - 128.0) * (255.0 / 224.0)
            };

            let (r, g, b) = if bt709 {
                (
                    y + 1.5748 * cr,
                    y - 0.1873 * cb - 0.4681 * cr,
                    y + 1.8556 * cb,
                )
            } else {
                (
                    y + 1.4020 * cr,
                    y - 0.3441 * cb - 0.7141 * cr,
                    y + 1.7720 * cb,
                )
            };

            let out = (dy * dw + dx) * 3;
            rgb[out] = r.clamp(0.0, 255.0) as u8;
            rgb[out + 1] = g.clamp(0.0, 255.0) as u8;
            rgb[out + 2] = b.clamp(0.0, 255.0) as u8;
        }
    }
    (dw as u32, dh as u32, rgb)
}
