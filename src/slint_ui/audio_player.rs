//! Native audio playback and microphone recording via `cpal` + `symphonia` (`crate::audio`).
//!
//! - Playback: decodes any audio/MP4 file via `crate::audio::decode`, resamples to the output
//!   device's sample rate, and streams via `cpal` with an atomic sample cursor so `current_time()`
//!   tracks the exact heard position. When no output device exists (headless Linux / CI), it falls
//!   back transparently to a wall-clock timer so Studio and Live Stage remain testable everywhere.
//! - Microphone: enumerates input devices, runs a live peak-level monitor, and records sing-along
//!   audio synchronized to playback into 16 kHz mono WAV bytes ready for ElevenLabs Scribe.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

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

/// Shared playback state read from the real-time audio callback thread.
struct PlaybackShared {
    samples: Vec<f32>,
    channels: usize,
    sample_rate: u32,
    frame_cursor: AtomicU64,
    end_frame: AtomicU64,
    playing: AtomicBool,
    finished: AtomicBool,
}

impl PlaybackShared {
    fn total_frames(&self) -> u64 {
        self.samples.len().checked_div(self.channels).unwrap_or(0) as u64
    }

    fn current_seconds(&self) -> f64 {
        if self.sample_rate == 0 {
            return 0.0;
        }
        self.frame_cursor.load(Ordering::Relaxed) as f64 / self.sample_rate as f64
    }

    fn duration_seconds(&self) -> f64 {
        if self.sample_rate == 0 {
            return 0.0;
        }
        self.total_frames() as f64 / self.sample_rate as f64
    }
}

/// Native audio player with sample-accurate playback position and headless fallback.
pub struct AudioPlayer {
    pcm: Option<Pcm>,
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
}

impl Default for AudioPlayer {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioPlayer {
    pub fn new() -> Self {
        Self {
            pcm: None,
            shared: None,
            stream: None,
            range_from: 0.0,
            range_to: None,
            fallback_playing: false,
            fallback_pos: 0.0,
            fallback_duration: 0.0,
            fallback_tick: Instant::now(),
            fallback_finished: false,
        }
    }

    pub fn clear(&mut self) {
        self.stop_stream();
        self.pcm = None;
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

    pub fn load_file(&mut self, path: &Path) -> Result<f64, String> {
        let pcm = audio::decode(path)?;
        self.load_pcm(pcm)
    }

    pub fn load_bytes(&mut self, bytes: &[u8], ext: &str) -> Result<f64, String> {
        let ext = if ext.starts_with('.') {
            ext.to_string()
        } else {
            format!(".{}", ext)
        };
        let tmp = tempfile::Builder::new()
            .suffix(&ext)
            .tempfile()
            .map_err(|e| e.to_string())?;
        std::fs::write(tmp.path(), bytes).map_err(|e| e.to_string())?;
        self.load_file(tmp.path())
    }

    pub fn load_pcm(&mut self, pcm: Pcm) -> Result<f64, String> {
        self.stop_stream();
        let dur = if pcm.rate > 0 && pcm.channels > 0 {
            (pcm.samples.len() / pcm.channels) as f64 / pcm.rate as f64
        } else {
            0.0
        };
        self.pcm = Some(pcm);
        self.shared = None;
        self.range_from = 0.0;
        self.range_to = None;
        self.fallback_playing = false;
        self.fallback_pos = 0.0;
        self.fallback_duration = dur.max(0.1);
        self.fallback_finished = false;
        Ok(dur)
    }

    pub fn has_pcm(&self) -> bool {
        self.pcm.is_some()
    }

    pub fn duration(&self) -> f64 {
        if let Some(sh) = &self.shared {
            sh.duration_seconds()
        } else {
            self.fallback_duration
        }
    }

    pub fn set_range(&mut self, from: f64, to: Option<f64>) {
        self.range_from = from.max(0.0);
        self.range_to = to;
        if let Some(sh) = &self.shared {
            let end = to
                .map(|t| (t * sh.sample_rate as f64).round() as u64)
                .unwrap_or_else(|| sh.total_frames())
                .min(sh.total_frames());
            sh.end_frame.store(end, Ordering::Relaxed);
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
        self.fallback_finished = false;
        let effective_end = self.range_to.unwrap_or_else(|| self.duration());
        if self.current_time() >= (effective_end - 0.05).max(self.range_from) {
            self.seek(self.range_from);
        }

        if self.stream.is_none() && self.pcm.is_some() {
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
        if let Some(sh) = &self.shared {
            sh.playing.store(false, Ordering::Relaxed);
            self.fallback_pos = sh.current_seconds();
        } else {
            self.advance_fallback();
            self.fallback_playing = false;
        }
    }

    pub fn seek(&mut self, seconds: f64) {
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
        if let Some(sh) = &self.shared {
            let frame = ((clamped * sh.sample_rate as f64).round() as u64).min(sh.total_frames());
            sh.frame_cursor.store(frame, Ordering::Relaxed);
            sh.finished.store(false, Ordering::Relaxed);
        }
    }

    pub fn is_playing(&mut self) -> bool {
        if let Some(sh) = &self.shared {
            sh.playing.load(Ordering::Relaxed)
        } else {
            self.advance_fallback();
            self.fallback_playing
        }
    }

    pub fn current_time(&mut self) -> f64 {
        if let Some(sh) = &self.shared {
            sh.current_seconds()
        } else {
            self.advance_fallback();
            self.fallback_pos
        }
    }

    /// Returns true once when playback naturally reaches the end of the track/cut range.
    pub fn take_finished(&mut self) -> bool {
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
        let end = self.range_to.unwrap_or(self.fallback_duration).max(0.1);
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
        let Some(pcm) = &self.pcm else {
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

        // Resample to device rate and adapt channel count (mono <-> stereo / N-ch)
        let resampled = if pcm.rate != out_rate {
            audio::resample(pcm, out_rate)
        } else {
            Pcm {
                rate: pcm.rate,
                channels: pcm.channels,
                samples: pcm.samples.clone(),
            }
        };
        let src_ch = resampled.channels.max(1) as usize;
        let frames = resampled.samples.len() / src_ch;
        let mut out_samples = Vec::with_capacity(frames * out_channels);
        for f in 0..frames {
            let base = f * src_ch;
            for c in 0..out_channels {
                let s = if c < src_ch {
                    resampled.samples[base + c]
                } else {
                    resampled.samples[base]
                };
                out_samples.push(s);
            }
        }

        let total_frames = frames as u64;
        let start_frame = ((start_seconds * out_rate as f64).round() as u64).min(total_frames);
        let end_frame = self
            .range_to
            .map(|t| (t * out_rate as f64).round() as u64)
            .unwrap_or(total_frames)
            .min(total_frames);

        let shared = Arc::new(PlaybackShared {
            samples: out_samples,
            channels: out_channels,
            sample_rate: out_rate,
            frame_cursor: AtomicU64::new(start_frame),
            end_frame: AtomicU64::new(end_frame),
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

fn fill_output_f32(sh: &PlaybackShared, data: &mut [f32]) {
    if !sh.playing.load(Ordering::Relaxed) || sh.channels == 0 {
        data.fill(0.0);
        return;
    }
    let ch = sh.channels;
    let frames_wanted = data.len() / ch;
    let end = sh.end_frame.load(Ordering::Relaxed).min(sh.total_frames());
    let mut cur = sh.frame_cursor.load(Ordering::Relaxed);
    let mut written = 0usize;

    while written < frames_wanted && cur < end {
        let src_base = cur as usize * ch;
        let dst_base = written * ch;
        if src_base + ch <= sh.samples.len() && dst_base + ch <= data.len() {
            data[dst_base..dst_base + ch].copy_from_slice(&sh.samples[src_base..src_base + ch]);
        }
        cur += 1;
        written += 1;
    }
    if written < frames_wanted {
        data[written * ch..].fill(0.0);
    }
    sh.frame_cursor.store(cur, Ordering::Relaxed);
    if cur >= end {
        sh.playing.store(false, Ordering::Relaxed);
        sh.finished.store(true, Ordering::Relaxed);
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
