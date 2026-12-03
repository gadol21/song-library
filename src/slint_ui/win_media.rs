//! Native Windows Media Foundation (`IMFMediaEngine`) audio & video playback backend for Slint.
//!
//! Uses Windows' built-in Media Foundation stack (zero extra DLLs, single-EXE preserved) for:
//! - Instant-start streaming playback of MP3, M4A/AAC, WAV, FLAC, OGG, and MP4 files.
//! - Hardware/OS-accelerated H.264/HEVC MP4 video decoding synchronized to the exact audio clock
//!   via `IMFMediaEngine::OnVideoStreamTick` + `TransferVideoFrame` into a reusable `IWICBitmap`.
//! - Instant keyframe-accurate forward and backward seeking.
//! - Direct in-memory byte playback via `SHCreateMemStream` + `MFCreateMFByteStreamOnStream`.
//!
//! Pure URL and aspect-ratio helpers compile and are unit-tested on all platforms; the COM engine
//! itself compiles under `#[cfg(windows)]`.

use std::path::Path;

/// Maximum video frame dimensions rendered into the Slint UI (preserves aspect ratio).
pub const MAX_VIDEO_W: u32 = 1280;
pub const MAX_VIDEO_H: u32 = 720;

/// Converts a local filesystem path (including Unicode/Hebrew names, spaces, `#`, `%`, `?`, and
/// Windows `\\?\` verbatim prefixes) into an RFC 3986 `file:///` URI safe for `IMFMediaEngine`.
pub fn path_to_file_url(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = raw
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!("//{}", rest))
        .or_else(|| raw.strip_prefix(r"\\?\").map(String::from))
        .unwrap_or_else(|| raw.into_owned());
    let slashed = stripped.replace('\\', "/");

    let mut out = String::with_capacity(slashed.len() + 16);
    if slashed.starts_with("//") {
        out.push_str("file:");
    } else if slashed.starts_with('/') {
        out.push_str("file://");
    } else {
        out.push_str("file:///");
    }

    for b in slashed.as_bytes() {
        let keep =
            b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_' | b'.' | b'~' | b'/' | b':');
        if keep {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// Scales `(native_w, native_h)` down to fit within `(max_w, max_h)` while preserving aspect ratio.
/// Returns even dimensions >= 2 so video blitters stay aligned.
pub fn fit_video_dims(native_w: u32, native_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if native_w == 0 || native_h == 0 {
        return (0, 0);
    }
    let scale = ((native_w as f64 / max_w.max(2) as f64)
        .max(native_h as f64 / max_h.max(2) as f64))
    .max(1.0);
    let w = (((native_w as f64 / scale).round() as u32) & !1).max(2);
    let h = (((native_h as f64 / scale).round() as u32) & !1).max(2);
    (w, h)
}

#[cfg(windows)]
mod imp {
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::{Arc, OnceLock};

    use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
    use windows::core::{implement, IUnknown, Interface, BSTR};
    use windows::Win32::Foundation::{RECT, RPC_E_CHANGED_MODE};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICBitmap, IWICImagingFactory,
        WICBitmapCacheOnDemand, WICBitmapLockRead, WICRect,
    };
    use windows::Win32::Media::MediaFoundation::{
        CLSID_MFMediaEngineClassFactory, IMFAttributes, IMFMediaEngine, IMFMediaEngineClassFactory,
        IMFMediaEngineEx, IMFMediaEngineNotify, IMFMediaEngineNotify_Impl, MFCreateAttributes,
        MFCreateMFByteStreamOnStream, MFStartup, MFARGB, MFSTARTUP_FULL, MF_MEDIA_ENGINE_AUDIOONLY,
        MF_MEDIA_ENGINE_CALLBACK, MF_MEDIA_ENGINE_EVENT_CANPLAY,
        MF_MEDIA_ENGINE_EVENT_CANPLAYTHROUGH, MF_MEDIA_ENGINE_EVENT_ENDED,
        MF_MEDIA_ENGINE_EVENT_ERROR, MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY,
        MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA, MF_MEDIA_ENGINE_EVENT_SEEKED,
        MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, MF_VERSION,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::SHCreateMemStream;

    use super::{fit_video_dims, path_to_file_url, MAX_VIDEO_H, MAX_VIDEO_W};

    fn ensure_mf_started() -> Result<(), String> {
        // Initialize COM on the calling thread if not already initialized (STA or MTA are both fine).
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_err() && hr != RPC_E_CHANGED_MODE {
            return Err(format!("CoInitializeEx failed: {:?}", hr));
        }

        static MF_INIT: OnceLock<Result<(), String>> = OnceLock::new();
        MF_INIT
            .get_or_init(|| {
                unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }
                    .map_err(|e| format!("MFStartup failed: {}", e))
            })
            .clone()
    }

    struct NotifyState {
        loaded: AtomicBool,
        ended: AtomicBool,
        frame_dirty: AtomicBool,
        error_code: AtomicU32,
    }

    impl NotifyState {
        fn new() -> Self {
            Self {
                loaded: AtomicBool::new(false),
                ended: AtomicBool::new(false),
                frame_dirty: AtomicBool::new(false),
                error_code: AtomicU32::new(0),
            }
        }
    }

    #[implement(IMFMediaEngineNotify)]
    struct MediaNotify {
        state: Arc<NotifyState>,
    }

    impl IMFMediaEngineNotify_Impl for MediaNotify_Impl {
        fn EventNotify(
            &self,
            event: u32,
            param1: usize,
            _param2: u32,
        ) -> windows::core::Result<()> {
            let ev = event as i32;
            if ev == MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA.0
                || ev == MF_MEDIA_ENGINE_EVENT_CANPLAY.0
                || ev == MF_MEDIA_ENGINE_EVENT_CANPLAYTHROUGH.0
            {
                self.state.loaded.store(true, Ordering::Release);
            } else if ev == MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY.0
                || ev == MF_MEDIA_ENGINE_EVENT_SEEKED.0
            {
                self.state.loaded.store(true, Ordering::Release);
                self.state.frame_dirty.store(true, Ordering::Release);
            } else if ev == MF_MEDIA_ENGINE_EVENT_ENDED.0 {
                self.state.ended.store(true, Ordering::Release);
            } else if ev == MF_MEDIA_ENGINE_EVENT_ERROR.0 {
                self.state
                    .error_code
                    .store(param1 as u32, Ordering::Release);
            }
            Ok(())
        }
    }

    /// Native Windows Media Foundation player supporting audio-only and synchronized audio+video.
    pub struct WinMediaPlayer {
        engine: IMFMediaEngine,
        notify: Arc<NotifyState>,
        has_video: bool,
        fallback_duration: f64,
        range_from: f64,
        range_to: Option<f64>,
        want_play: bool,
        pending_seek: Option<f64>,
        range_finished: bool,
        // Keep optional temp file alive if in-memory fallback needed disk backing
        _temp_file: Option<tempfile::NamedTempFile>,
        // Reusable WIC bitmap target for video frame transfers
        wic_factory: Option<IWICImagingFactory>,
        wic_bitmap: Option<(u32, u32, IWICBitmap)>,
        cached_frame: Option<Image>,
    }

    impl Drop for WinMediaPlayer {
        fn drop(&mut self) {
            let _ = unsafe { self.engine.Shutdown() };
        }
    }

    impl WinMediaPlayer {
        fn create_engine(has_video: bool) -> Result<(IMFMediaEngine, Arc<NotifyState>), String> {
            ensure_mf_started()?;
            let notify_state = Arc::new(NotifyState::new());
            let notify_iface: IMFMediaEngineNotify = MediaNotify {
                state: Arc::clone(&notify_state),
            }
            .into();
            let notify_unk: IUnknown = notify_iface
                .cast()
                .map_err(|e| format!("notify cast: {}", e))?;

            let mut attrs: Option<IMFAttributes> = None;
            unsafe { MFCreateAttributes(&mut attrs, 3) }
                .map_err(|e| format!("MFCreateAttributes: {}", e))?;
            let attrs = attrs.ok_or_else(|| "MFCreateAttributes returned None".to_string())?;

            unsafe { attrs.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify_unk) }
                .map_err(|e| format!("SetUnknown(CALLBACK): {}", e))?;

            let flags = if has_video {
                unsafe {
                    attrs.SetUINT32(
                        &MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT,
                        DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32,
                    )
                }
                .map_err(|e| format!("SetUINT32(VIDEO_OUTPUT_FORMAT): {}", e))?;
                0u32
            } else {
                MF_MEDIA_ENGINE_AUDIOONLY.0 as u32
            };

            let factory: IMFMediaEngineClassFactory =
                unsafe { CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_ALL) }
                    .map_err(|e| format!("CoCreateInstance(MFMediaEngineClassFactory): {}", e))?;

            let engine = unsafe { factory.CreateInstance(flags, &attrs) }
                .map_err(|e| format!("MFMediaEngineClassFactory::CreateInstance: {}", e))?;

            Ok((engine, notify_state))
        }

        pub fn open_file(
            path: &Path,
            has_video: bool,
            fallback_duration: f64,
        ) -> Result<Self, String> {
            if !path.exists() {
                return Err(format!("Media file not found: {}", path.display()));
            }
            let (engine, notify) = Self::create_engine(has_video)?;
            let url = path_to_file_url(path);
            let bstr = BSTR::from(&url);
            unsafe { engine.SetSource(&bstr) }
                .map_err(|e| format!("IMFMediaEngine::SetSource({}): {}", url, e))?;

            Ok(Self {
                engine,
                notify,
                has_video,
                fallback_duration: fallback_duration.max(0.1),
                range_from: 0.0,
                range_to: None,
                want_play: false,
                pending_seek: None,
                range_finished: false,
                _temp_file: None,
                wic_factory: None,
                wic_bitmap: None,
                cached_frame: None,
            })
        }

        pub fn open_bytes(
            bytes: &[u8],
            ext: &str,
            has_video: bool,
            fallback_duration: f64,
        ) -> Result<Self, String> {
            let ext_dot = if ext.starts_with('.') {
                ext.to_string()
            } else {
                format!(".{}", ext)
            };
            let (engine, notify) = Self::create_engine(has_video)?;

            // Prefer zero-temp-file playback via SHCreateMemStream -> IMFMediaEngineEx::SetSourceFromByteStream
            let loaded_from_mem = (|| -> Result<(), String> {
                let istream = unsafe { SHCreateMemStream(Some(bytes)) }
                    .ok_or_else(|| "SHCreateMemStream returned None".to_string())?;
                let mf_stream = unsafe { MFCreateMFByteStreamOnStream(&istream) }
                    .map_err(|e| format!("MFCreateMFByteStreamOnStream: {}", e))?;
                let engine_ex: IMFMediaEngineEx = engine
                    .cast()
                    .map_err(|e| format!("cast IMFMediaEngineEx: {}", e))?;
                let hint = BSTR::from(&format!("file:///memory{}", ext_dot));
                unsafe { engine_ex.SetSourceFromByteStream(&mf_stream, &hint) }
                    .map_err(|e| format!("SetSourceFromByteStream: {}", e))
            })();

            let temp_file = if loaded_from_mem.is_ok() {
                None
            } else {
                let tmp = tempfile::Builder::new()
                    .suffix(&ext_dot)
                    .tempfile()
                    .map_err(|e| e.to_string())?;
                std::fs::write(tmp.path(), bytes).map_err(|e| e.to_string())?;
                let url = path_to_file_url(tmp.path());
                unsafe { engine.SetSource(&BSTR::from(&url)) }
                    .map_err(|e| format!("SetSource(temp): {}", e))?;
                Some(tmp)
            };

            Ok(Self {
                engine,
                notify,
                has_video,
                fallback_duration: fallback_duration.max(0.1),
                range_from: 0.0,
                range_to: None,
                want_play: false,
                pending_seek: None,
                range_finished: false,
                _temp_file: temp_file,
                wic_factory: None,
                wic_bitmap: None,
                cached_frame: None,
            })
        }

        pub fn has_video(&self) -> bool {
            self.has_video
        }

        fn flush_pending(&mut self) {
            if !self.notify.loaded.load(Ordering::Acquire) {
                return;
            }
            if let Some(target) = self.pending_seek.take() {
                let _ = unsafe { self.engine.SetCurrentTime(target) };
                self.notify.frame_dirty.store(true, Ordering::Release);
            }
            if self.want_play {
                let paused = unsafe { self.engine.IsPaused() }.as_bool();
                let ended = unsafe { self.engine.IsEnded() }.as_bool();
                if paused && !ended {
                    let _ = unsafe { self.engine.Play() };
                }
            }
        }

        pub fn duration(&self) -> f64 {
            let d = unsafe { self.engine.GetDuration() };
            if d.is_finite() && d > 0.0 {
                d
            } else {
                self.fallback_duration
            }
        }

        pub fn set_range(&mut self, from: f64, to: Option<f64>) {
            self.range_from = from.max(0.0);
            self.range_to = to;
            let cur = self.current_time();
            if cur < self.range_from {
                self.seek(self.range_from);
            } else if let Some(to_t) = self.range_to {
                if cur > to_t {
                    self.seek(self.range_from);
                }
            }
        }

        pub fn play(&mut self) {
            self.range_finished = false;
            self.notify.ended.store(false, Ordering::Release);
            let effective_end = self.range_to.unwrap_or_else(|| self.duration());
            if effective_end > 0.1
                && self.current_time() >= (effective_end - 0.05).max(self.range_from)
            {
                self.seek(self.range_from);
            }
            self.want_play = true;
            self.flush_pending();
            let _ = unsafe { self.engine.Play() };
        }

        pub fn pause(&mut self) {
            self.want_play = false;
            let _ = unsafe { self.engine.Pause() };
        }

        pub fn seek(&mut self, seconds: f64) {
            let dur = self.duration();
            let clamped = if dur > 0.0 {
                let max_t = self.range_to.unwrap_or(dur).max(self.range_from);
                seconds.clamp(self.range_from, max_t)
            } else {
                seconds.max(self.range_from)
            };
            self.range_finished = false;
            self.notify.ended.store(false, Ordering::Release);
            if self.notify.loaded.load(Ordering::Acquire) {
                self.pending_seek = None;
                let _ = unsafe { self.engine.SetCurrentTime(clamped) };
                self.notify.frame_dirty.store(true, Ordering::Release);
            } else {
                self.pending_seek = Some(clamped);
            }
        }

        pub fn is_playing(&mut self) -> bool {
            self.flush_pending();
            if self.range_finished || self.notify.ended.load(Ordering::Acquire) {
                self.want_play = false;
                return false;
            }
            if !self.notify.loaded.load(Ordering::Acquire) {
                return self.want_play;
            }
            !unsafe { self.engine.IsPaused() }.as_bool()
                && !unsafe { self.engine.IsEnded() }.as_bool()
        }

        pub fn current_time(&mut self) -> f64 {
            self.flush_pending();
            if let Some(pending) = self.pending_seek {
                return pending;
            }
            let raw = unsafe { self.engine.GetCurrentTime() };
            let mut t = if raw.is_finite() && raw >= 0.0 {
                raw
            } else {
                0.0
            };
            if let Some(end) = self.range_to {
                if t >= end && self.want_play {
                    self.want_play = false;
                    self.range_finished = true;
                    let _ = unsafe { self.engine.Pause() };
                    t = end;
                }
            }
            t
        }

        pub fn take_finished(&mut self) -> bool {
            let _ = self.current_time();
            let mf_ended = self.notify.ended.swap(false, Ordering::AcqRel);
            let range_ended = std::mem::take(&mut self.range_finished);
            if mf_ended || range_ended {
                self.want_play = false;
                true
            } else {
                false
            }
        }

        /// Polls Media Foundation for a new synchronized video frame and converts it into a
        /// `slint::Image` via a reusable `IWICBitmap`. Returns the cached frame between ticks.
        pub fn poll_video_frame(&mut self) -> Option<Image> {
            if !self.has_video {
                return None;
            }
            self.flush_pending();

            let tick_ready = unsafe { self.engine.OnVideoStreamTick() }.is_ok();
            let dirty = self.notify.frame_dirty.swap(false, Ordering::AcqRel);
            if !tick_ready && !dirty {
                return self.cached_frame.clone();
            }

            let mut nw = 0u32;
            let mut nh = 0u32;
            if unsafe { self.engine.GetNativeVideoSize(Some(&mut nw), Some(&mut nh)) }.is_err()
                || nw == 0
                || nh == 0
            {
                return self.cached_frame.clone();
            }

            let (w, h) = fit_video_dims(nw, nh, MAX_VIDEO_W, MAX_VIDEO_H);
            if self.ensure_wic_bitmap(w, h).is_err() {
                return self.cached_frame.clone();
            }
            let Some((_, _, bitmap)) = &self.wic_bitmap else {
                return self.cached_frame.clone();
            };

            let dst_rect = RECT {
                left: 0,
                top: 0,
                right: w as i32,
                bottom: h as i32,
            };
            let border = MFARGB {
                rgbBlue: 0,
                rgbGreen: 0,
                rgbRed: 0,
                rgbAlpha: 255,
            };
            let Ok(dst_unk) = bitmap.cast::<IUnknown>() else {
                return self.cached_frame.clone();
            };
            if unsafe {
                self.engine
                    .TransferVideoFrame(&dst_unk, None, &dst_rect, Some(&border))
            }
            .is_err()
            {
                return self.cached_frame.clone();
            }

            let lock_rect = WICRect {
                X: 0,
                Y: 0,
                Width: w as i32,
                Height: h as i32,
            };
            let Ok(lock) = (unsafe { bitmap.Lock(&lock_rect, WICBitmapLockRead.0 as u32) }) else {
                return self.cached_frame.clone();
            };
            let Ok(stride) = (unsafe { lock.GetStride() }) else {
                return self.cached_frame.clone();
            };
            let mut buf_size = 0u32;
            let mut data_ptr: *mut u8 = std::ptr::null_mut();
            if unsafe { lock.GetDataPointer(&mut buf_size, &mut data_ptr) }.is_err()
                || data_ptr.is_null()
            {
                return self.cached_frame.clone();
            }

            let stride = stride as usize;
            let needed = (h as usize).saturating_mul(stride);
            if (buf_size as usize) < needed || stride < (w as usize) * 4 {
                return self.cached_frame.clone();
            }

            let mut out = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
            let dst_pixels = out.make_mut_slice();
            let src = unsafe { std::slice::from_raw_parts(data_ptr, needed) };
            for y in 0..(h as usize) {
                let row = &src[y * stride..y * stride + (w as usize) * 4];
                let dst_row = &mut dst_pixels[y * (w as usize)..(y + 1) * (w as usize)];
                for (dst, bgra) in dst_row.iter_mut().zip(row.as_chunks::<4>().0) {
                    *dst = Rgba8Pixel {
                        r: bgra[2],
                        g: bgra[1],
                        b: bgra[0],
                        a: 255,
                    };
                }
            }

            self.cached_frame = Some(Image::from_rgba8(out));
            self.cached_frame.clone()
        }

        fn ensure_wic_bitmap(&mut self, w: u32, h: u32) -> Result<(), String> {
            if let Some((cw, ch, _)) = &self.wic_bitmap {
                if *cw == w && *ch == h {
                    return Ok(());
                }
            }
            if self.wic_factory.is_none() {
                let factory: IWICImagingFactory =
                    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_ALL) }
                        .map_err(|e| format!("CoCreateInstance(WICImagingFactory): {}", e))?;
                self.wic_factory = Some(factory);
            }
            let factory = self.wic_factory.as_ref().unwrap();
            let bitmap = unsafe {
                factory.CreateBitmap(w, h, &GUID_WICPixelFormat32bppBGRA, WICBitmapCacheOnDemand)
            }
            .map_err(|e| format!("WIC CreateBitmap: {}", e))?;
            self.wic_bitmap = Some((w, h, bitmap));
            Ok(())
        }
    }
}

#[cfg(windows)]
pub use imp::WinMediaPlayer;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_to_file_url_encodes_hebrew_spaces_and_special_chars() {
        let p = Path::new(r"C:\Users\גדי\songs\שיר #1 (live)%20\audio.mp3");
        let url = path_to_file_url(p);
        assert!(url.starts_with("file:///C:/Users/"));
        assert!(!url.contains(' '));
        assert!(!url.contains('#'));
        assert!(url.contains("%231"));
        assert!(url.contains("%2520"));
        assert!(url.ends_with("/audio.mp3"));

        // Strips Windows verbatim prefix
        let verbatim = Path::new(r"\\?\D:\Music\test.mp4");
        assert_eq!(path_to_file_url(verbatim), "file:///D:/Music/test.mp4");
    }

    #[test]
    fn fit_video_dims_preserves_aspect_and_bounds() {
        assert_eq!(fit_video_dims(1920, 1080, 1280, 720), (1280, 720));
        assert_eq!(fit_video_dims(1280, 720, 1280, 720), (1280, 720));
        assert_eq!(fit_video_dims(640, 360, 1280, 720), (640, 360));
        assert_eq!(fit_video_dims(1080, 1920, 1280, 720), (404, 720));
        assert_eq!(fit_video_dims(0, 0, 1280, 720), (0, 0));
    }
}
