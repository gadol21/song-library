//! Native audio playback and microphone recording via `cpal` + `symphonia` (`crate::audio`).
//!
//! - Playback: streams decoded PCM chunks on a background thread via `crate::audio::decode_streaming`
//!   into a lock-friendly chunked sample store (with a small in-memory LRU cache), and performs
//!   real-time cubic Hermite resampling directly inside the `cpal` audio callback. This starts
//!   playback in milliseconds with zero UI-thread stalls and zero upfront resampling. When no OS
//!   output device exists (headless Linux / CI), it falls back transparently to a wall-clock timer
//!   so Studio and Live Stage remain testable everywhere.
//! - Microphone: enumerates input devices, runs a live peak-level monitor, and records sing-along
//!   audio synchronized to playback into 16 kHz mono WAV bytes ready for ElevenLabs Scribe.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Instant, UNIX_EPOCH};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};

use crate::audio::{self, Pcm};

/// Encodes mono `f32` PCM samples as a standard 16-bit PCM WAV file in memory.
pub fn encode_wav_mono(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    out.extend_from_slice(&1u16.to_le_bytes()); // 1 channel (mono)
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes()); // byte rate
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

// ---------------------------------------------------------------------------
// Chunked streaming PCM store + small LRU cache
// ---------------------------------------------------------------------------

/// Fixed number of frames per chunk so pushing decoded audio never reallocates
/// a large contiguous buffer under lock and indexing is O(1).
const CHUNK_FRAMES: usize = 8192;
const PCM_CACHE_CAPACITY: usize = 4;

#[derive(Clone, PartialEq, Eq)]
struct FileCacheKey {
    path: PathBuf,
    len: u64,
    modified_ns: u128,
}

impl FileCacheKey {
    fn from_path(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        let modified_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        Some(Self {
            path: path.to_path_buf(),
            len: meta.len(),
            modified_ns,
        })
    }
}

struct ChunkedStore {
    channels: usize,
    /// All chunks before the last have exactly `CHUNK_FRAMES * channels` samples.
    chunks: Vec<Vec<f32>>,
    total_frames: usize,
}

impl ChunkedStore {
    fn new() -> Self {
        Self {
            channels: 0,
            chunks: Vec::new(),
            total_frames: 0,
        }
    }

    fn from_pcm(pcm: Pcm) -> Self {
        let ch = pcm.channels.max(1);
        let mut store = Self {
            channels: ch,
            chunks: Vec::new(),
            total_frames: 0,
        };
        store.append(ch, &pcm.samples);
        store
    }

    fn append(&mut self, channels: usize, interleaved: &[f32]) {
        if channels == 0 || interleaved.is_empty() {
            return;
        }
        if self.channels == 0 {
            self.channels = channels;
        }
        let ch = self.channels;
        let max_samples = CHUNK_FRAMES * ch;
        let mut offset = 0usize;
        let usable = (interleaved.len() / ch) * ch;
        while offset < usable {
            let need_new = self.chunks.last().is_none_or(|c| c.len() >= max_samples);
            if need_new {
                self.chunks.push(Vec::with_capacity(max_samples));
            }
            let last = self.chunks.last_mut().unwrap();
            let space = max_samples - last.len();
            let take = space.min(usable - offset);
            last.extend_from_slice(&interleaved[offset..offset + take]);
            offset += take;
            self.total_frames += take / ch;
        }
    }

    #[inline]
    fn sample_at(&self, frame: usize, ch: usize) -> f32 {
        if self.total_frames == 0 || self.channels == 0 {
            return 0.0;
        }
        let f = frame.min(self.total_frames - 1);
        let ci = f / CHUNK_FRAMES;
        let fi = f % CHUNK_FRAMES;
        let c = ch.min(self.channels - 1);
        self.chunks
            .get(ci)
            .and_then(|chunk| chunk.get(fi * self.channels + c))
            .copied()
            .unwrap_or(0.0)
    }
}

/// Thread-safe growable PCM buffer shared between the background decoder,
/// the real-time audio callback, and the in-memory LRU cache.
struct AudioBuffer {
    store: RwLock<ChunkedStore>,
    sample_rate: AtomicU32,
    channels: AtomicUsize,
    total_frames: AtomicUsize,
    done: AtomicBool,
    failed: AtomicBool,
    known_duration_bits: AtomicU64,
}

impl AudioBuffer {
    fn new_streaming(known_duration: f64) -> Self {
        Self {
            store: RwLock::new(ChunkedStore::new()),
            sample_rate: AtomicU32::new(0),
            channels: AtomicUsize::new(0),
            total_frames: AtomicUsize::new(0),
            done: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            known_duration_bits: AtomicU64::new(known_duration.max(0.0).to_bits()),
        }
    }

    fn from_pcm(pcm: Pcm) -> Self {
        let rate = pcm.rate;
        let ch = pcm.channels.max(1);
        let frames = pcm.frames();
        let dur = if rate > 0 {
            frames as f64 / rate as f64
        } else {
            0.0
        };
        Self {
            store: RwLock::new(ChunkedStore::from_pcm(pcm)),
            sample_rate: AtomicU32::new(rate),
            channels: AtomicUsize::new(ch),
            total_frames: AtomicUsize::new(frames),
            done: AtomicBool::new(true),
            failed: AtomicBool::new(false),
            known_duration_bits: AtomicU64::new(dur.to_bits()),
        }
    }

    fn push_chunk(&self, rate: u32, channels: usize, interleaved: &[f32]) {
        if let Ok(mut guard) = self.store.write() {
            guard.append(channels, interleaved);
            let frames = guard.total_frames;
            self.channels.store(guard.channels, Ordering::Release);
            self.sample_rate.store(rate, Ordering::Release);
            self.total_frames.store(frames, Ordering::Release);
        }
    }

    fn duration_seconds(&self) -> f64 {
        let rate = self.sample_rate.load(Ordering::Acquire);
        let frames = self.total_frames.load(Ordering::Acquire);
        let decoded_dur = if rate > 0 {
            frames as f64 / rate as f64
        } else {
            0.0
        };
        if self.done.load(Ordering::Acquire) && decoded_dur > 0.0 {
            decoded_dur
        } else {
            let known = f64::from_bits(self.known_duration_bits.load(Ordering::Relaxed));
            decoded_dur.max(known)
        }
    }
}

type PcmCacheEntry = (FileCacheKey, Arc<AudioBuffer>);

fn pcm_cache() -> &'static Mutex<VecDeque<PcmCacheEntry>> {
    static CACHE: OnceLock<Mutex<VecDeque<PcmCacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(VecDeque::with_capacity(PCM_CACHE_CAPACITY)))
}

fn cache_get(key: &FileCacheKey) -> Option<Arc<AudioBuffer>> {
    let mut guard = pcm_cache().lock().ok()?;
    let pos = guard.iter().position(|(k, _)| k == key)?;
    let entry = guard.remove(pos)?;
    let buf = Arc::clone(&entry.1);
    guard.push_front(entry);
    Some(buf)
}

fn cache_insert(key: FileCacheKey, buf: Arc<AudioBuffer>) {
    let Ok(mut guard) = pcm_cache().lock() else {
        return;
    };
    if let Some(pos) = guard.iter().position(|(k, _)| k == &key) {
        guard.remove(pos);
    }
    guard.push_front((key, buf));
    while guard.len() > PCM_CACHE_CAPACITY {
        guard.pop_back();
    }
}

/// Shared playback state read from the real-time audio callback thread.
struct PlaybackShared {
    buffer: Arc<AudioBuffer>,
    out_rate: u32,
    out_channels: usize,
    pos_seconds_bits: AtomicU64,
    end_seconds_bits: AtomicU64,
    seek_gen: AtomicU64,
    playing: AtomicBool,
    finished: AtomicBool,
}

impl PlaybackShared {
    fn current_seconds(&self) -> f64 {
        f64::from_bits(self.pos_seconds_bits.load(Ordering::Relaxed))
    }

    fn set_seconds(&self, seconds: f64) {
        self.pos_seconds_bits
            .store(seconds.max(0.0).to_bits(), Ordering::Relaxed);
        self.seek_gen.fetch_add(1, Ordering::Release);
    }

    fn set_end_seconds(&self, end: Option<f64>) {
        let bits = end.unwrap_or(f64::INFINITY).to_bits();
        self.end_seconds_bits.store(bits, Ordering::Relaxed);
    }

    fn duration_seconds(&self) -> f64 {
        self.buffer.duration_seconds()
    }
}

/// Native audio player with streaming background decode, real-time resampling,
/// sample-accurate playback position, and headless wall-clock fallback.
pub struct AudioPlayer {
    #[cfg(windows)]
    win_media: Option<super::win_media::WinMediaPlayer>,
    buffer: Option<Arc<AudioBuffer>>,
    decode_cancel: Option<Arc<AtomicBool>>,
    shared: Option<Arc<PlaybackShared>>,
    stream: Option<Stream>,
    /// Cut range bounds on the track timeline
    range_from: f64,
    range_to: Option<f64>,
    /// Fallback clock used when no OS audio device is available or no audio is loaded
    fallback_playing: bool,
    fallback_pos: f64,
    fallback_duration: f64,
    fallback_tick: Instant,
    fallback_finished: bool,
    /// Sub-callback interpolation anchor so 60 fps karaoke fill stays silky smooth between cpal callbacks
    smooth_anchor_pos: f64,
    smooth_anchor_at: Instant,
}

impl Default for AudioPlayer {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        self.cancel_decode();
    }
}

impl AudioPlayer {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            #[cfg(windows)]
            win_media: None,
            buffer: None,
            decode_cancel: None,
            shared: None,
            stream: None,
            range_from: 0.0,
            range_to: None,
            fallback_playing: false,
            fallback_pos: 0.0,
            fallback_duration: 0.0,
            fallback_tick: now,
            fallback_finished: false,
            smooth_anchor_pos: 0.0,
            smooth_anchor_at: now,
        }
    }

    fn cancel_decode(&mut self) {
        if let Some(flag) = self.decode_cancel.take() {
            flag.store(true, Ordering::Relaxed);
        }
    }

    pub fn clear(&mut self) {
        #[cfg(windows)]
        {
            self.win_media = None;
        }
        self.cancel_decode();
        self.stop_stream();
        self.buffer = None;
        self.shared = None;
        self.range_from = 0.0;
        self.range_to = None;
        self.fallback_playing = false;
        self.fallback_pos = 0.0;
        self.fallback_duration = 0.0;
        self.fallback_finished = false;
    }

    pub fn set_silence_duration(&mut self, duration: f64) {
        self.clear();
        self.fallback_duration = duration.max(1.0);
    }

    /// Opens an MP4 video file with synchronized audio+video.
    /// On Windows, uses native Media Foundation (`IMFMediaEngine`) in one engine;
    /// on other platforms (or if Media Foundation fails), falls back to async audio decode.
    pub fn load_video_async(&mut self, path: &Path, fallback_duration: f64) -> bool {
        #[cfg(windows)]
        {
            self.clear();
            match super::win_media::WinMediaPlayer::open_file(path, true, fallback_duration) {
                Ok(wm) => {
                    self.win_media = Some(wm);
                    self.fallback_duration = fallback_duration.max(0.1);
                    return true;
                }
                Err(e) => {
                    crate::log::warn(&format!(
                        "Windows Media Foundation video open failed, falling back: {}",
                        e
                    ));
                }
            }
        }
        self.load_file_async(path, fallback_duration)
    }

    /// True when the native OS media engine is serving synchronized video frames directly.
    pub fn has_native_video(&self) -> bool {
        #[cfg(windows)]
        {
            self.win_media.as_ref().is_some_and(|w| w.has_video())
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Polls the latest synchronized video frame as a 32-bit BMP from the native OS media engine (Windows).
    pub fn current_video_frame(&mut self) -> Option<Arc<[u8]>> {
        #[cfg(windows)]
        {
            self.win_media.as_mut().and_then(|w| w.poll_video_frame())
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    /// Starts playback loading for `path` without blocking the UI thread.
    /// On Windows, opens via native Media Foundation (`IMFMediaEngine`, instant streaming + seek);
    /// on other platforms (or fallback), stream-decodes on a background thread with an LRU cache.
    ///
    /// Returns `true` if the file exists and loading started (or hit cache), or `false` if the
    /// file is missing (in which case the player falls back to `fallback_duration` silence).
    pub fn load_file_async(&mut self, path: &Path, fallback_duration: f64) -> bool {
        #[cfg(windows)]
        {
            self.clear();
            if !path.exists() {
                self.fallback_duration = fallback_duration.max(1.0);
                return false;
            }
            match super::win_media::WinMediaPlayer::open_file(path, false, fallback_duration) {
                Ok(wm) => {
                    self.win_media = Some(wm);
                    self.fallback_duration = fallback_duration.max(0.1);
                    return true;
                }
                Err(e) => {
                    crate::log::warn(&format!(
                        "Windows Media Foundation audio open failed, falling back to cpal: {}",
                        e
                    ));
                }
            }
        }
        self.load_file_async_cpal(path, fallback_duration)
    }

    fn load_file_async_cpal(&mut self, path: &Path, fallback_duration: f64) -> bool {
        self.cancel_decode();
        self.stop_stream();
        self.shared = None;
        self.range_from = 0.0;
        self.range_to = None;
        self.fallback_playing = false;
        self.fallback_pos = 0.0;
        self.fallback_finished = false;

        let Some(cache_key) = FileCacheKey::from_path(path) else {
            self.buffer = None;
            self.fallback_duration = fallback_duration.max(1.0);
            return false;
        };

        if let Some(cached) = cache_get(&cache_key) {
            self.fallback_duration = cached.duration_seconds().max(fallback_duration).max(0.1);
            self.buffer = Some(cached);
            return true;
        }

        let buf = Arc::new(AudioBuffer::new_streaming(fallback_duration));
        let cancel = Arc::new(AtomicBool::new(false));
        let buf_bg = Arc::clone(&buf);
        let cancel_bg = Arc::clone(&cancel);
        let path_bg = path.to_path_buf();

        std::thread::spawn(move || {
            let res = audio::decode_streaming(&path_bg, |rate, channels, samples| {
                if cancel_bg.load(Ordering::Relaxed) {
                    return false;
                }
                buf_bg.push_chunk(rate, channels, samples);
                !cancel_bg.load(Ordering::Relaxed)
            });
            let cancelled = cancel_bg.load(Ordering::Relaxed);
            if res.is_err() {
                buf_bg.failed.store(true, Ordering::Release);
            }
            buf_bg.done.store(true, Ordering::Release);
            if res.is_ok() && !cancelled && buf_bg.total_frames.load(Ordering::Acquire) > 0 {
                cache_insert(cache_key, buf_bg);
            }
        });

        self.buffer = Some(buf);
        self.decode_cancel = Some(cancel);
        self.fallback_duration = fallback_duration.max(0.1);
        true
    }

    pub fn load_file(&mut self, path: &Path) -> Result<f64, String> {
        #[cfg(windows)]
        {
            self.clear();
            let probe_dur = audio::probe_duration(path).max(0.1);
            if let Ok(wm) = super::win_media::WinMediaPlayer::open_file(path, false, probe_dur) {
                let dur = wm.duration();
                self.win_media = Some(wm);
                self.fallback_duration = dur.max(0.1);
                return Ok(dur);
            }
        }
        if let Some(key) = FileCacheKey::from_path(path) {
            if let Some(cached) = cache_get(&key) {
                return Ok(self.attach_buffer(cached));
            }
            let pcm = audio::decode(path)?;
            let buf = Arc::new(AudioBuffer::from_pcm(pcm));
            cache_insert(key, Arc::clone(&buf));
            return Ok(self.attach_buffer(buf));
        }
        let pcm = audio::decode(path)?;
        self.load_pcm(pcm)
    }

    pub fn load_bytes(&mut self, bytes: &[u8], ext: &str) -> Result<f64, String> {
        let ext = if ext.starts_with('.') {
            ext.to_string()
        } else {
            format!(".{}", ext)
        };
        #[cfg(windows)]
        {
            self.clear();
            let tmp = tempfile::Builder::new().suffix(&ext).tempfile().ok();
            let probed = tmp
                .as_ref()
                .and_then(|t| {
                    std::fs::write(t.path(), bytes)
                        .ok()
                        .map(|_| audio::probe_duration(t.path()))
                })
                .unwrap_or(0.1);
            if let Ok(wm) = super::win_media::WinMediaPlayer::open_bytes(bytes, &ext, false, probed)
            {
                let dur = wm.duration();
                self.win_media = Some(wm);
                self.fallback_duration = dur.max(0.1);
                return Ok(dur);
            }
        }
        let tmp = tempfile::Builder::new()
            .suffix(&ext)
            .tempfile()
            .map_err(|e| e.to_string())?;
        std::fs::write(tmp.path(), bytes).map_err(|e| e.to_string())?;
        let pcm = audio::decode(tmp.path())?;
        self.load_pcm(pcm)
    }

    pub fn load_pcm(&mut self, pcm: Pcm) -> Result<f64, String> {
        let buf = Arc::new(AudioBuffer::from_pcm(pcm));
        Ok(self.attach_buffer(buf))
    }

    fn attach_buffer(&mut self, buf: Arc<AudioBuffer>) -> f64 {
        #[cfg(windows)]
        {
            self.win_media = None;
        }
        self.cancel_decode();
        self.stop_stream();
        let dur = buf.duration_seconds();
        self.buffer = Some(buf);
        self.shared = None;
        self.range_from = 0.0;
        self.range_to = None;
        self.fallback_playing = false;
        self.fallback_pos = 0.0;
        self.fallback_duration = dur.max(0.1);
        self.fallback_finished = false;
        dur
    }

    pub fn has_pcm(&self) -> bool {
        #[cfg(windows)]
        if self.win_media.is_some() {
            return true;
        }
        self.buffer.is_some()
    }

    pub fn duration(&self) -> f64 {
        #[cfg(windows)]
        if let Some(wm) = &self.win_media {
            return wm.duration();
        }
        if let Some(sh) = &self.shared {
            sh.duration_seconds()
        } else if let Some(buf) = &self.buffer {
            buf.duration_seconds()
        } else {
            self.fallback_duration
        }
    }

    pub fn set_range(&mut self, from: f64, to: Option<f64>) {
        self.range_from = from.max(0.0);
        self.range_to = to;
        #[cfg(windows)]
        if let Some(wm) = &mut self.win_media {
            wm.set_range(from, to);
            return;
        }
        if let Some(sh) = &self.shared {
            sh.set_end_seconds(to);
        }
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
        #[cfg(windows)]
        if let Some(wm) = &mut self.win_media {
            wm.play();
            return;
        }
        self.fallback_finished = false;
        let effective_end = self.range_to.unwrap_or_else(|| self.duration());
        if effective_end > 0.1 && self.current_time() >= (effective_end - 0.05).max(self.range_from)
        {
            self.seek(self.range_from);
        }

        if self.stream.is_none() && self.buffer.is_some() {
            let start_pos = self.fallback_pos.max(self.range_from);
            if self.try_open_output_stream(start_pos).is_ok() {
                if let Some(sh) = &self.shared {
                    sh.finished.store(false, Ordering::Relaxed);
                    sh.playing.store(true, Ordering::Relaxed);
                }
                return;
            }
        }

        if let Some(sh) = &self.shared {
            sh.finished.store(false, Ordering::Relaxed);
            sh.playing.store(true, Ordering::Relaxed);
        } else {
            self.fallback_playing = true;
            self.fallback_tick = Instant::now();
        }
    }

    pub fn pause(&mut self) {
        #[cfg(windows)]
        if let Some(wm) = &mut self.win_media {
            wm.pause();
            return;
        }
        if let Some(sh) = &self.shared {
            sh.playing.store(false, Ordering::Relaxed);
            self.fallback_pos = sh.current_seconds();
        } else {
            self.advance_fallback();
            self.fallback_playing = false;
        }
    }

    pub fn seek(&mut self, seconds: f64) {
        #[cfg(windows)]
        if let Some(wm) = &mut self.win_media {
            wm.seek(seconds);
            return;
        }
        let dur = self.duration();
        let clamped = if dur > 0.0 {
            let max_t = self.range_to.unwrap_or(dur).max(self.range_from);
            seconds.clamp(self.range_from, max_t)
        } else {
            seconds.max(self.range_from)
        };
        self.fallback_pos = clamped;
        self.fallback_tick = Instant::now();
        self.fallback_finished = false;
        self.smooth_anchor_pos = clamped;
        self.smooth_anchor_at = self.fallback_tick;
        if let Some(sh) = &self.shared {
            sh.set_seconds(clamped);
            sh.finished.store(false, Ordering::Relaxed);
        }
    }

    pub fn is_playing(&mut self) -> bool {
        #[cfg(windows)]
        if let Some(wm) = &mut self.win_media {
            return wm.is_playing();
        }
        if let Some(sh) = &self.shared {
            sh.playing.load(Ordering::Relaxed)
        } else {
            self.advance_fallback();
            self.fallback_playing
        }
    }

    pub fn current_time(&mut self) -> f64 {
        #[cfg(windows)]
        if let Some(wm) = &mut self.win_media {
            return wm.current_time();
        }
        if let Some(sh) = &self.shared {
            let raw = sh.current_seconds();
            if sh.playing.load(Ordering::Relaxed) {
                if (raw - self.smooth_anchor_pos).abs() > 1e-6 {
                    self.smooth_anchor_pos = raw;
                    self.smooth_anchor_at = Instant::now();
                }
                let dt = self.smooth_anchor_at.elapsed().as_secs_f64().min(0.05);
                let limit = self.range_to.unwrap_or_else(|| sh.duration_seconds());
                if limit > 0.0 {
                    (raw + dt).min(limit)
                } else {
                    raw + dt
                }
            } else {
                self.smooth_anchor_pos = raw;
                self.smooth_anchor_at = Instant::now();
                raw
            }
        } else {
            self.advance_fallback();
            self.fallback_pos
        }
    }

    /// Returns true once when playback naturally reaches the end of the track/cut range.
    pub fn take_finished(&mut self) -> bool {
        #[cfg(windows)]
        if let Some(wm) = &mut self.win_media {
            return wm.take_finished();
        }
        if let Some(sh) = &self.shared {
            sh.finished.swap(false, Ordering::Relaxed)
        } else {
            self.advance_fallback();
            let f = self.fallback_finished;
            self.fallback_finished = false;
            f
        }
    }

    fn advance_fallback(&mut self) {
        if !self.fallback_playing {
            return;
        }
        let dt = self.fallback_tick.elapsed().as_secs_f64();
        self.fallback_tick = Instant::now();
        let end = self.range_to.unwrap_or_else(|| self.duration()).max(0.1);
        self.fallback_pos += dt;
        if self.fallback_pos >= end {
            self.fallback_pos = end;
            self.fallback_playing = false;
            self.fallback_finished = true;
        }
    }

    fn stop_stream(&mut self) {
        if let Some(sh) = &self.shared {
            sh.playing.store(false, Ordering::Relaxed);
        }
        self.stream = None;
    }

    fn try_open_output_stream(&mut self, start_seconds: f64) -> Result<(), String> {
        let Some(buffer) = self.buffer.as_ref().map(Arc::clone) else {
            return Err("No audio loaded".into());
        };
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| "No audio output device".to_string())?;
        let supported = device
            .default_output_config()
            .map_err(|e| format!("default_output_config: {}", e))?;

        let out_rate = supported.sample_rate();
        let out_channels = supported.channels() as usize;
        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.into();

        let shared = Arc::new(PlaybackShared {
            buffer,
            out_rate,
            out_channels,
            pos_seconds_bits: AtomicU64::new(start_seconds.max(0.0).to_bits()),
            end_seconds_bits: AtomicU64::new(self.range_to.unwrap_or(f64::INFINITY).to_bits()),
            seek_gen: AtomicU64::new(0),
            playing: AtomicBool::new(false),
            finished: AtomicBool::new(false),
        });

        let sh = Arc::clone(&shared);
        let err_fn = |err| crate::log::error(&format!("Audio output error: {}", err));

        let stream = match sample_format {
            SampleFormat::F32 => device
                .build_output_stream(
                    config,
                    move |data: &mut [f32], _| fill_output_f32(&sh, data),
                    err_fn,
                    None,
                )
                .map_err(|e| e.to_string())?,
            SampleFormat::I16 => device
                .build_output_stream(
                    config,
                    move |data: &mut [i16], _| {
                        let mut tmp = vec![0.0f32; data.len()];
                        fill_output_f32(&sh, &mut tmp);
                        for (o, s) in data.iter_mut().zip(tmp.iter()) {
                            *o = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
                        }
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| e.to_string())?,
            SampleFormat::U16 => device
                .build_output_stream(
                    config,
                    move |data: &mut [u16], _| {
                        let mut tmp = vec![0.0f32; data.len()];
                        fill_output_f32(&sh, &mut tmp);
                        for (o, s) in data.iter_mut().zip(tmp.iter()) {
                            *o = ((s.clamp(-1.0, 1.0) * 0.5 + 0.5) * 65535.0) as u16;
                        }
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| e.to_string())?,
            other => return Err(format!("Unsupported sample format: {:?}", other)),
        };

        stream.play().map_err(|e| e.to_string())?;
        self.shared = Some(shared);
        self.stream = Some(stream);
        Ok(())
    }
}

/// 4-point Catmull-Rom / cubic Hermite interpolation for clean real-time sample-rate conversion.
#[inline]
fn cubic_hermite(y0: f32, y1: f32, y2: f32, y3: f32, t: f32) -> f32 {
    let c0 = y1;
    let c1 = 0.5 * (y2 - y0);
    let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
    (((c3 * t + c2) * t + c1) * t + c0).clamp(-1.0, 1.0)
}

fn fill_output_f32(sh: &PlaybackShared, data: &mut [f32]) {
    if !sh.playing.load(Ordering::Relaxed) || sh.out_channels == 0 || sh.out_rate == 0 {
        data.fill(0.0);
        return;
    }

    let buf = &sh.buffer;
    let src_rate = buf.sample_rate.load(Ordering::Acquire);
    let src_ch = buf.channels.load(Ordering::Acquire);
    let done = buf.done.load(Ordering::Acquire);

    if src_rate == 0 || src_ch == 0 {
        data.fill(0.0);
        if done || buf.failed.load(Ordering::Acquire) {
            sh.playing.store(false, Ordering::Relaxed);
            sh.finished.store(true, Ordering::Relaxed);
        }
        return;
    }

    let Ok(store) = buf.store.read() else {
        data.fill(0.0);
        return;
    };

    let avail = store.total_frames;
    let out_ch = sh.out_channels;
    let frames_wanted = data.len() / out_ch;
    let step = src_rate as f64 / sh.out_rate as f64;
    let exact_rate = src_rate == sh.out_rate;

    let end_sec = f64::from_bits(sh.end_seconds_bits.load(Ordering::Relaxed));
    let target_end_frame = if end_sec.is_finite() {
        Some((end_sec.max(0.0) * src_rate as f64).round() as usize)
    } else {
        None
    };

    let seek_gen_before = sh.seek_gen.load(Ordering::Acquire);
    let start_sec = f64::from_bits(sh.pos_seconds_bits.load(Ordering::Relaxed));
    let mut src_pos = start_sec.max(0.0) * src_rate as f64;
    let mut written = 0usize;
    let mut reached_end = false;

    while written < frames_wanted {
        let idx = src_pos.floor() as usize;
        if let Some(end_f) = target_end_frame {
            if idx >= end_f {
                reached_end = true;
                break;
            }
        }
        if idx >= avail {
            if done {
                reached_end = true;
            }
            break;
        }

        let dst_base = written * out_ch;
        let frac = (src_pos - idx as f64) as f32;
        if exact_rate && frac < 1e-6 {
            for c in 0..out_ch {
                let s = if src_ch == 1 && c < 2 {
                    store.sample_at(idx, 0)
                } else if c < src_ch {
                    store.sample_at(idx, c)
                } else {
                    0.0
                };
                data[dst_base + c] = s;
            }
        } else {
            let i0 = idx.saturating_sub(1);
            let i1 = idx;
            let i2 = (idx + 1).min(avail - 1);
            let i3 = (idx + 2).min(avail - 1);
            for c in 0..out_ch {
                let src_c = if src_ch == 1 && c < 2 {
                    Some(0)
                } else if c < src_ch {
                    Some(c)
                } else {
                    None
                };
                data[dst_base + c] = match src_c {
                    Some(sc) => cubic_hermite(
                        store.sample_at(i0, sc),
                        store.sample_at(i1, sc),
                        store.sample_at(i2, sc),
                        store.sample_at(i3, sc),
                        frac,
                    ),
                    None => 0.0,
                };
            }
        }

        src_pos += step;
        written += 1;
    }

    if written < frames_wanted {
        data[written * out_ch..].fill(0.0);
    }

    if sh.seek_gen.load(Ordering::Acquire) == seek_gen_before {
        let next_sec = src_pos / src_rate as f64;
        sh.pos_seconds_bits
            .store(next_sec.to_bits(), Ordering::Relaxed);
        if reached_end {
            sh.playing.store(false, Ordering::Relaxed);
            sh.finished.store(true, Ordering::Relaxed);
        }
    }
}

// ---------------------------------------------------------------------------
// Microphone device enumeration, live level meter & sing-along recorder
// ---------------------------------------------------------------------------

pub const DEFAULT_MIC_LABEL: &str = "מיקרופון ברירת מחדל";

pub fn list_input_devices() -> Vec<String> {
    let mut names = vec![DEFAULT_MIC_LABEL.to_string()];
    let host = cpal::default_host();
    if let Ok(devs) = host.input_devices() {
        for dev in devs {
            if let Ok(desc) = dev.description() {
                let name = desc.name().to_string();
                if !name.is_empty() && !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }
    names
}

fn find_input_device(name: Option<&str>) -> Option<cpal::Device> {
    let host = cpal::default_host();
    if let Some(target) = name.filter(|n| !n.is_empty() && *n != DEFAULT_MIC_LABEL) {
        if let Ok(devs) = host.input_devices() {
            for dev in devs {
                if let Ok(desc) = dev.description() {
                    if desc.name() == target {
                        return Some(dev);
                    }
                }
            }
        }
    }
    host.default_input_device()
}

/// Live microphone monitor & sing-along recorder.
pub struct MicCapture {
    stream: Option<Stream>,
    peak_bits: Arc<AtomicU32>,
    recording: Arc<AtomicBool>,
    recorded: Arc<Mutex<Vec<f32>>>,
    sample_rate: u32,
}

impl Default for MicCapture {
    fn default() -> Self {
        Self::new()
    }
}

impl MicCapture {
    pub fn new() -> Self {
        Self {
            stream: None,
            peak_bits: Arc::new(AtomicU32::new(0)),
            recording: Arc::new(AtomicBool::new(false)),
            recorded: Arc::new(Mutex::new(Vec::new())),
            sample_rate: 44100,
        }
    }

    pub fn start_monitor(&mut self, device_name: Option<&str>) -> Result<(), String> {
        self.stop();
        let device = find_input_device(device_name)
            .ok_or_else(|| "לא נמצא מיקרופון זמין במערכת".to_string())?;
        let supported = device
            .default_input_config()
            .map_err(|e| format!("לא ניתן לפתוח מיקרופון: {}", e))?;
        let channels = supported.channels().max(1) as usize;
        let rate = supported.sample_rate();
        let format = supported.sample_format();
        let config: StreamConfig = supported.into();

        self.sample_rate = rate;
        self.peak_bits.store(0, Ordering::Relaxed);
        self.recording.store(false, Ordering::Relaxed);
        if let Ok(mut buf) = self.recorded.lock() {
            buf.clear();
        }

        let peak = Arc::clone(&self.peak_bits);
        let rec_flag = Arc::clone(&self.recording);
        let rec_buf = Arc::clone(&self.recorded);
        let err_fn = |err| crate::log::error(&format!("Mic input error: {}", err));

        let push_mono = move |mono: &[f32]| {
            let mut max_amp = 0.0f32;
            for &s in mono {
                max_amp = max_amp.max(s.abs());
            }
            let prev = f32::from_bits(peak.load(Ordering::Relaxed));
            let next = max_amp.max(prev * 0.85);
            peak.store(next.to_bits(), Ordering::Relaxed);
            if rec_flag.load(Ordering::Relaxed) {
                if let Ok(mut buf) = rec_buf.lock() {
                    buf.extend_from_slice(mono);
                }
            }
        };

        let stream = match format {
            SampleFormat::F32 => device
                .build_input_stream(
                    config,
                    move |data: &[f32], _| {
                        let mono: Vec<f32> = data
                            .chunks(channels)
                            .map(|c| c.iter().sum::<f32>() / c.len() as f32)
                            .collect();
                        push_mono(&mono);
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| e.to_string())?,
            SampleFormat::I16 => device
                .build_input_stream(
                    config,
                    move |data: &[i16], _| {
                        let mono: Vec<f32> = data
                            .chunks(channels)
                            .map(|c| {
                                c.iter().map(|&v| v as f32 / 32768.0).sum::<f32>() / c.len() as f32
                            })
                            .collect();
                        push_mono(&mono);
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| e.to_string())?,
            SampleFormat::U16 => device
                .build_input_stream(
                    config,
                    move |data: &[u16], _| {
                        let mono: Vec<f32> = data
                            .chunks(channels)
                            .map(|c| {
                                c.iter()
                                    .map(|&v| (v as f32 / 65535.0) * 2.0 - 1.0)
                                    .sum::<f32>()
                                    / c.len() as f32
                            })
                            .collect();
                        push_mono(&mono);
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| e.to_string())?,
            other => return Err(format!("פורמט מיקרופון לא נתמך: {:?}", other)),
        };

        stream.play().map_err(|e| e.to_string())?;
        self.stream = Some(stream);
        Ok(())
    }

    pub fn begin_recording(&mut self) {
        if let Ok(mut buf) = self.recorded.lock() {
            buf.clear();
        }
        self.recording.store(true, Ordering::Relaxed);
    }

    /// Stops recording and returns `(wav_16k_mono_bytes, recorded_seconds)`.
    pub fn finish_recording(&mut self) -> Result<(Vec<u8>, f64), String> {
        self.recording.store(false, Ordering::Relaxed);
        let samples = self
            .recorded
            .lock()
            .map_err(|_| "recording lock poisoned".to_string())?
            .clone();
        if samples.is_empty() {
            return Err("ההקלטה ריקה — לא נקלט קול מהמיקרופון".into());
        }
        let dur = samples.len() as f64 / self.sample_rate.max(1) as f64;
        let pcm = Pcm {
            rate: self.sample_rate,
            channels: 1,
            samples,
        };
        let resampled = if pcm.rate != 16000 {
            audio::resample(&pcm, 16000)
        } else {
            pcm
        };
        let wav = encode_wav_mono(&resampled.samples, 16000);
        Ok((wav, dur))
    }

    pub fn current_level(&self) -> f32 {
        let v = f32::from_bits(self.peak_bits.load(Ordering::Relaxed));
        // Gentle decay when polling
        self.peak_bits
            .store((v * 0.92).to_bits(), Ordering::Relaxed);
        v.clamp(0.0, 1.0)
    }

    pub fn is_active(&self) -> bool {
        self.stream.is_some()
    }

    pub fn stop(&mut self) {
        self.recording.store(false, Ordering::Relaxed);
        self.stream = None;
        self.peak_bits.store(0, Ordering::Relaxed);
    }
}

/// Hebrew status label matching `app/ts/recording.ts::levelState`.
pub fn mic_level_label(peak: f32) -> &'static str {
    if peak < 0.015 {
        "שקט — דבר או שר כדי לבדוק"
    } else if peak < 0.08 {
        "חלש — התקרב למיקרופון"
    } else if peak < 0.85 {
        "עוצמה טובה ✓"
    } else {
        "חזק מדי — התרחק מעט"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn realtime_resample_44100_to_48000_preserves_sine_and_duration() {
        let src_rate = 44100u32;
        let out_rate = 48000u32;
        let freq = 440.0f64;
        let frames = src_rate as usize; // 1.0 second
        let mut samples = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = i as f64 / src_rate as f64;
            let v = (2.0 * std::f64::consts::PI * freq * t).sin() as f32;
            samples.push(v);
            samples.push(-v);
        }
        let buf = Arc::new(AudioBuffer::from_pcm(Pcm {
            rate: src_rate,
            channels: 2,
            samples,
        }));
        let sh = PlaybackShared {
            buffer: buf,
            out_rate,
            out_channels: 2,
            pos_seconds_bits: AtomicU64::new(0.0f64.to_bits()),
            end_seconds_bits: AtomicU64::new(f64::INFINITY.to_bits()),
            seek_gen: AtomicU64::new(0),
            playing: AtomicBool::new(true),
            finished: AtomicBool::new(false),
        };

        // Render 0.5 seconds at 48 kHz in 480-frame callbacks
        let mut rendered = Vec::new();
        let mut cb = vec![0.0f32; 480 * 2];
        for _ in 0..50 {
            fill_output_f32(&sh, &mut cb);
            rendered.extend_from_slice(&cb);
        }
        assert!(sh.playing.load(Ordering::Relaxed));
        assert!(!sh.finished.load(Ordering::Relaxed));
        assert!((sh.current_seconds() - 0.5).abs() < 0.002);

        // Verify reconstructed 440 Hz sine wave accuracy in the middle of the output
        let mid_frame = 12000usize; // 0.25 s at 48 kHz
        let expected =
            (2.0 * std::f64::consts::PI * freq * (mid_frame as f64 / out_rate as f64)).sin() as f32;
        let got_l = rendered[mid_frame * 2];
        let got_r = rendered[mid_frame * 2 + 1];
        assert!(
            (got_l - expected).abs() < 0.01,
            "left mismatch: got={} expected={}",
            got_l,
            expected
        );
        assert!(
            (got_r + expected).abs() < 0.01,
            "right mismatch: got={} expected={}",
            got_r,
            -expected
        );

        // Drain the rest and verify clean finish
        for _ in 0..55 {
            fill_output_f32(&sh, &mut cb);
        }
        assert!(!sh.playing.load(Ordering::Relaxed));
        assert!(sh.finished.load(Ordering::Relaxed));
    }

    #[test]
    fn streaming_playback_waits_for_chunks_before_finishing() {
        let buf = Arc::new(AudioBuffer::new_streaming(2.0));
        let sh = PlaybackShared {
            buffer: Arc::clone(&buf),
            out_rate: 48000,
            out_channels: 2,
            pos_seconds_bits: AtomicU64::new(0.0f64.to_bits()),
            end_seconds_bits: AtomicU64::new(f64::INFINITY.to_bits()),
            seek_gen: AtomicU64::new(0),
            playing: AtomicBool::new(true),
            finished: AtomicBool::new(false),
        };

        // Before first chunk arrives: outputs silence, does not advance or finish
        let mut cb = vec![1.0f32; 480 * 2];
        fill_output_f32(&sh, &mut cb);
        assert!(cb.iter().all(|&s| s == 0.0));
        assert_eq!(sh.current_seconds(), 0.0);
        assert!(sh.playing.load(Ordering::Relaxed));
        assert!(!sh.finished.load(Ordering::Relaxed));

        // Push 1000 mono frames of 0.5 at 48 kHz; stream is still decoding (done=false)
        buf.push_chunk(48000, 1, &vec![0.5f32; 1000]);
        fill_output_f32(&sh, &mut cb);
        assert!((cb[0] - 0.5).abs() < 1e-4);
        assert!((cb[1] - 0.5).abs() < 1e-4); // mono duplicated to stereo L+R
        assert!(sh.playing.load(Ordering::Relaxed));
        assert!(!sh.finished.load(Ordering::Relaxed));

        // Drain remaining 520 frames + extra -> still not finished while done=false
        fill_output_f32(&sh, &mut cb);
        fill_output_f32(&sh, &mut cb);
        assert!(sh.playing.load(Ordering::Relaxed));
        assert!(!sh.finished.load(Ordering::Relaxed));

        // Mark decode complete -> next callback marks finished
        buf.done.store(true, Ordering::Release);
        fill_output_f32(&sh, &mut cb);
        assert!(!sh.playing.load(Ordering::Relaxed));
        assert!(sh.finished.load(Ordering::Relaxed));
    }

    #[test]
    fn load_file_async_returns_immediately_and_caches_decoded_audio() {
        let wav = encode_wav_mono(&vec![0.25f32; 16000], 16000);
        let tmp = tempfile::Builder::new().suffix(".wav").tempfile().unwrap();
        std::fs::write(tmp.path(), &wav).unwrap();

        let mut player = AudioPlayer::new();
        let t0 = Instant::now();
        assert!(player.load_file_async_cpal(tmp.path(), 1.0));
        assert!(
            t0.elapsed().as_millis() < 100,
            "load_file_async_cpal took {:?}",
            t0.elapsed()
        );
        assert!(player.has_pcm());

        // Wait briefly for background decode thread to finish
        for _ in 0..100 {
            if player
                .buffer
                .as_ref()
                .is_some_and(|b| b.done.load(Ordering::Acquire))
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!((player.duration() - 1.0).abs() < 0.02);

        // Second load should hit the LRU cache immediately with done=true
        let mut player2 = AudioPlayer::new();
        assert!(player2.load_file_async_cpal(tmp.path(), 1.0));
        assert!(player2
            .buffer
            .as_ref()
            .is_some_and(|b| b.done.load(Ordering::Acquire)));

        // Public load_file_async (Media Foundation on Windows, cpal elsewhere) starts immediately
        let mut player3 = AudioPlayer::new();
        let t1 = Instant::now();
        assert!(player3.load_file_async(tmp.path(), 1.0));
        assert!(t1.elapsed().as_millis() < 250);
        assert!(player3.has_pcm());
    }
}
