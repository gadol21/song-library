//! Pitch shifting for karaoke audio and imported karaoke videos (pure Rust, no FFmpeg).
//!
//! Shifts musical pitch by an integer number of semitones (`-6..=6`) while preserving exact duration and tempo, so
//! verse/word timings and video frames stay locked in sync.
//!
//! Algorithm:
//! 1. **Phase-locked joint-stereo phase vocoder** (`time_stretch`): time-stretches by `ratio = 2^(semitones/12)` using
//!    a centered zero-phase Hann STFT (4096 samples at >= 32 kHz, 75 % overlap), Laroche & Dolson identity phase
//!    locking around spectral peaks (region boundaries at local magnitude valleys), joint multi-channel cross-spectral
//!    phase increments (preserving inter-channel stereo phase differences 100 %), and transient onset phase reset to
//!    keep percussive attacks crisp.
//! 2. **Windowed-sinc resampling** (`resample_to_frames`): resamples the stretched signal back to the exact original
//!    frame count with a 64-tap Blackman-Harris windowed-sinc filter (anti-aliased when pitching up).

use std::f64::consts::{PI, TAU};
use std::path::Path;

use rustfft::{num_complex::Complex, FftPlanner};

use crate::audio::{self, AacEncoder, Pcm};
use crate::mp4::{self, OutSample, OutTrack};

pub const MIN_SEMITONES: i32 = -6;
pub const MAX_SEMITONES: i32 = 6;

/// Clamps a semitone shift to the supported karaoke transposition range (`-6..=6`).
pub fn clamp_semitones(semitones: i32) -> i32 {
    semitones.clamp(MIN_SEMITONES, MAX_SEMITONES)
}

/// Frequency multiplier for `semitones` half-steps (`2^(semitones / 12)`).
pub fn pitch_ratio(semitones: i32) -> f64 {
    2.0_f64.powf(semitones as f64 / 12.0)
}

/// Wraps an angle in radians to `(-PI, PI]`.
#[inline]
fn wrap_pi(mut angle: f64) -> f64 {
    angle = (angle + PI).rem_euclid(TAU) - PI;
    if angle <= -PI {
        angle + TAU
    } else {
        angle
    }
}

/// Time-stretches `pcm` by `alpha` while keeping pitch unchanged.
///
/// The analysis and synthesis windows are centered on frame `0` (zero-phase), so input time `t` maps to output time
/// `t * alpha` with zero latency shift.
fn time_stretch(pcm: &Pcm, alpha: f64) -> Pcm {
    let ch = pcm.channels.max(1);
    let frames_in = pcm.frames();
    let frames_out = ((frames_in as f64) * alpha).round().max(1.0) as usize;
    if frames_in == 0 || (alpha - 1.0).abs() < 1e-9 {
        return Pcm {
            rate: pcm.rate,
            channels: pcm.channels,
            samples: pcm.samples.clone(),
        };
    }

    let fft_size: usize = if pcm.rate >= 32_000 { 4096 } else { 2048 };
    let half = fft_size / 2;
    let hop_s = fft_size / 4; // 75% overlap (Hann^2 COLA = 1.5)
    let bins = half + 1;

    let mut planner = FftPlanner::<f32>::new();
    let fft_fwd = planner.plan_fft_forward(fft_size);
    let fft_inv = planner.plan_fft_inverse(fft_size);
    let mut scratch = vec![
        Complex::new(0.0f32, 0.0);
        fft_fwd
            .get_inplace_scratch_len()
            .max(fft_inv.get_inplace_scratch_len())
    ];

    let window: Vec<f32> = (0..fft_size)
        .map(|n| (0.5 * (1.0 - (TAU * n as f64 / fft_size as f64).cos())) as f32)
        .collect();
    let inv_n = 1.0f32 / fft_size as f32;

    let mut out_samples = vec![0.0f32; frames_out * ch];
    let mut norm = vec![0.0f32; frames_out];

    // Per-channel analysis spectra for current and previous frames (bins 0..=half).
    let mut cur_spec: Vec<Vec<Complex<f32>>> = vec![vec![Complex::new(0.0, 0.0); bins]; ch];
    let mut prev_spec: Vec<Vec<Complex<f32>>> = vec![vec![Complex::new(0.0, 0.0); bins]; ch];
    let mut mag = vec![0.0f32; bins];
    let mut prev_mag = vec![0.0f32; bins];
    // Cumulative synthesis phase rotation (psi - phi) per bin, shared across channels for stereo coherence.
    let mut rot_angle = vec![0.0f64; bins];
    let mut prev_rot_angle = vec![0.0f64; bins];
    let mut rot_phasor = vec![Complex::new(1.0f32, 0.0); bins];
    let mut peaks: Vec<usize> = Vec::with_capacity(bins / 4);
    let mut buf = vec![Complex::new(0.0f32, 0.0); fft_size];

    let mut avg_flux = 0.0f64;
    let mut prev_energy = 0.0f64;
    let mut prev_a_pos: isize = 0;

    // Cover from -half..frames_out+half so the start and end frames have full COLA overlap.
    let total_steps = (frames_out + half) / hop_s + 2;

    for step in 0..total_steps {
        let s_pos = (step * hop_s) as isize;
        let a_pos = ((s_pos as f64) / alpha).round() as isize;

        // 1. Window and forward-FFT each channel with zero-phase circular shift.
        for c in 0..ch {
            for b in &mut buf {
                *b = Complex::new(0.0, 0.0);
            }
            for (j, &wj) in window.iter().enumerate() {
                let idx = a_pos + j as isize - half as isize;
                if idx >= 0 && (idx as usize) < frames_in {
                    let s = pcm.samples[idx as usize * ch + c] * wj;
                    let shifted = (j + half) % fft_size;
                    buf[shifted] = Complex::new(s, 0.0);
                }
            }
            fft_fwd.process_with_scratch(&mut buf, &mut scratch);
            cur_spec[c].copy_from_slice(&buf[..bins]);
        }

        // 2. Combined magnitude spectrum across channels.
        let mut energy = 0.0f64;
        for (k, m) in mag.iter_mut().enumerate() {
            let mut power = 0.0f32;
            for spec in &cur_spec {
                power += spec[k].norm_sqr();
            }
            *m = power.sqrt();
            energy += power as f64;
        }

        // 3. Detect sharp percussive onsets (transient phase reset keeps drums punchy).
        let mut flux = 0.0f64;
        if step > 0 {
            for k in 1..bins {
                let diff = (mag[k] - prev_mag[k]) as f64;
                if diff > 0.0 {
                    flux += diff;
                }
            }
        }
        let is_transient =
            step > 2 && avg_flux > 1e-6 && flux > avg_flux * 3.0 && energy > prev_energy * 2.2;
        avg_flux = if step == 0 {
            flux
        } else {
            0.85 * avg_flux + 0.15 * flux
        };
        prev_energy = energy;

        // 4. Phase-locked phase advance (compute sin/cos once per peak and share across all bins & channels).
        if step == 0 || is_transient {
            rot_angle.fill(0.0);
            rot_phasor.fill(Complex::new(1.0, 0.0));
        } else {
            let actual_ha = (a_pos - prev_a_pos) as f64;

            // Rigid peak picking on combined magnitude (4-neighbor where possible).
            peaks.clear();
            for k in 1..bins.saturating_sub(1) {
                let mk = mag[k];
                if mk <= 1e-12 || mk <= mag[k - 1] || mk < mag[k + 1] {
                    continue;
                }
                if k >= 2 && mk < mag[k - 2] {
                    continue;
                }
                if k + 2 < bins && mk < mag[k + 2] {
                    continue;
                }
                peaks.push(k);
            }

            if peaks.is_empty() {
                // Silence or flat spectrum: fall back to per-bin standard phase advance.
                for k in 1..half {
                    let delta_phi = cross_phase_diff(&cur_spec, &prev_spec, k);
                    let omega_k = TAU * k as f64 / fft_size as f64;
                    let omega_inst = if actual_ha > 0.0 {
                        let dev = wrap_pi(delta_phi - omega_k * actual_ha);
                        omega_k + dev / actual_ha
                    } else {
                        omega_k
                    };
                    let angle =
                        wrap_pi(prev_rot_angle[k] + (hop_s as f64) * omega_inst - delta_phi);
                    rot_angle[k] = angle;
                    let (sin_r, cos_r) = angle.sin_cos();
                    rot_phasor[k] = Complex::new(cos_r as f32, sin_r as f32);
                }
                rot_angle[0] = 0.0;
                rot_angle[half] = 0.0;
                rot_phasor[0] = Complex::new(1.0, 0.0);
                rot_phasor[half] = Complex::new(1.0, 0.0);
            } else {
                // Assign each bin to its peak's region of influence (bounded by the magnitude valley between peaks).
                let mut reg_start = 1usize;
                for (pi, &kp) in peaks.iter().enumerate() {
                    let reg_end = if pi + 1 < peaks.len() {
                        let next_kp = peaks[pi + 1];
                        let mut valley = (kp + next_kp) / 2;
                        let mut min_m = f32::INFINITY;
                        for (k, &mk) in mag.iter().enumerate().take(next_kp).skip(kp + 1) {
                            if mk < min_m {
                                min_m = mk;
                                valley = k;
                            }
                        }
                        valley + 1
                    } else {
                        half
                    };

                    let delta_phi = cross_phase_diff(&cur_spec, &prev_spec, kp);
                    let omega_k = TAU * kp as f64 / fft_size as f64;
                    let omega_inst = if actual_ha > 0.0 {
                        let dev = wrap_pi(delta_phi - omega_k * actual_ha);
                        omega_k + dev / actual_ha
                    } else {
                        omega_k
                    };
                    let peak_rot =
                        wrap_pi(prev_rot_angle[kp] + (hop_s as f64) * omega_inst - delta_phi);
                    let (sin_r, cos_r) = peak_rot.sin_cos();
                    let phasor = Complex::new(cos_r as f32, sin_r as f32);

                    rot_angle[reg_start..reg_end].fill(peak_rot);
                    rot_phasor[reg_start..reg_end].fill(phasor);
                    reg_start = reg_end;
                }
                rot_angle[0] = 0.0;
                rot_angle[half] = 0.0;
                rot_phasor[0] = Complex::new(1.0, 0.0);
                rot_phasor[half] = Complex::new(1.0, 0.0);
            }
        }

        // 5. Rotate spectrum per channel (same phasor for all channels -> stereo phase preserved), inverse FFT & OLA.
        for c in 0..ch {
            buf[0] = Complex::new(cur_spec[c][0].re, 0.0);
            buf[half] = Complex::new(cur_spec[c][half].re, 0.0);
            let spec_c = &cur_spec[c];
            for k in 1..half {
                let y = spec_c[k] * rot_phasor[k];
                buf[k] = y;
                buf[fft_size - k] = y.conj();
            }
            fft_inv.process_with_scratch(&mut buf, &mut scratch);

            for (j, &wj) in window.iter().enumerate() {
                let out_idx = s_pos + j as isize - half as isize;
                if out_idx >= 0 && (out_idx as usize) < frames_out {
                    let shifted = (j + half) % fft_size;
                    let val = buf[shifted].re * inv_n * wj;
                    out_samples[out_idx as usize * ch + c] += val;
                }
            }
        }
        for (j, &wj) in window.iter().enumerate() {
            let out_idx = s_pos + j as isize - half as isize;
            if out_idx >= 0 && (out_idx as usize) < frames_out {
                norm[out_idx as usize] += wj * wj;
            }
        }

        std::mem::swap(&mut prev_spec, &mut cur_spec);
        std::mem::swap(&mut prev_mag, &mut mag);
        std::mem::swap(&mut prev_rot_angle, &mut rot_angle);
        prev_a_pos = a_pos;
    }

    // 6. Normalize overlap-add gain.
    for (n, &g) in norm.iter().enumerate() {
        let inv = if g > 1e-6 { 1.0 / g } else { 0.0 };
        for c in 0..ch {
            out_samples[n * ch + c] *= inv;
        }
    }

    Pcm {
        rate: pcm.rate,
        channels: pcm.channels,
        samples: out_samples,
    }
}

/// Multi-channel energy-weighted phase difference between consecutive frames at bin `k`.
#[inline]
fn cross_phase_diff(cur: &[Vec<Complex<f32>>], prev: &[Vec<Complex<f32>>], k: usize) -> f64 {
    let mut re = 0.0f64;
    let mut im = 0.0f64;
    for c in 0..cur.len() {
        let a = cur[c][k];
        let b = prev[c][k];
        // a * conj(b)
        re += (a.re as f64) * (b.re as f64) + (a.im as f64) * (b.im as f64);
        im += (a.im as f64) * (b.re as f64) - (a.re as f64) * (b.im as f64);
    }
    im.atan2(re)
}

/// Resamples `pcm` by reading at continuous step `input_step` per output frame (`input_step > 1` downsamples / pitches
/// up; `input_step < 1` upsamples / pitches down) into `frames_out` frames at `pcm.rate`, using a 24-tap Blackman-Harris
/// windowed-sinc filter (>92 dB stopband rejection), branchless interior loops, and all available CPU cores.
fn resample_to_frames(pcm: &Pcm, input_step: f64, frames_out: usize) -> Pcm {
    if pcm.samples.is_empty() || frames_out == 0 {
        return Pcm {
            rate: pcm.rate,
            channels: pcm.channels,
            samples: Vec::new(),
        };
    }
    const PHASES: usize = 1024;
    const HALF: usize = 12;
    let ch = pcm.channels.max(1);
    let frames_in = pcm.frames();
    let ratio = 1.0 / input_step;
    let cutoff = ratio.min(1.0) * 0.96;
    let window = |x: f64| -> f64 {
        let t = PI * (x + 1.0);
        0.35875 - 0.48829 * t.cos() + 0.14128 * (2.0 * t).cos() - 0.01168 * (3.0 * t).cos()
    };
    let reach = HALF as f64 / cutoff;
    let taps = (2.0 * reach).ceil() as usize + 2;
    let half_taps = taps as i64 / 2 - 1;
    let table: Vec<f32> = (0..PHASES)
        .flat_map(|p| {
            let frac = p as f64 / PHASES as f64;
            (0..taps).map(move |k| {
                let d = (k as i64 - half_taps) as f64 - frac;
                if d.abs() >= reach {
                    return 0.0f32;
                }
                let x = PI * d * cutoff;
                let sinc = if x.abs() < 1e-9 { 1.0 } else { x.sin() / x };
                (cutoff * sinc * window(d / reach)) as f32
            })
        })
        .collect();

    let in_samples = pcm.samples.as_slice();
    let table_ref = table.as_slice();
    let mut samples = vec![0.0f32; frames_out * ch];

    let process_chunk = |start_frame: usize, out_chunk: &mut [f32]| {
        let chunk_frames = out_chunk.len() / ch;
        for local_n in 0..chunk_frames {
            let n = start_frame + local_n;
            let pos = n as f64 * input_step;
            let base = pos.floor();
            let phase = (((pos - base) * PHASES as f64).round() as usize).min(PHASES - 1);
            let start = base as i64 - half_taps;
            let kernel = &table_ref[phase * taps..(phase + 1) * taps];

            if start >= 0 && (start as usize) + taps <= frames_in {
                let s0 = start as usize;
                match ch {
                    2 => {
                        let src = &in_samples[s0 * 2..(s0 + taps) * 2];
                        let mut acc_l = 0.0f32;
                        let mut acc_r = 0.0f32;
                        for (k, &w) in kernel.iter().enumerate() {
                            acc_l += w * src[k * 2];
                            acc_r += w * src[k * 2 + 1];
                        }
                        out_chunk[local_n * 2] = acc_l;
                        out_chunk[local_n * 2 + 1] = acc_r;
                    }
                    1 => {
                        let src = &in_samples[s0..s0 + taps];
                        let mut acc = 0.0f32;
                        for (&w, &s) in kernel.iter().zip(src.iter()) {
                            acc += w * s;
                        }
                        out_chunk[local_n] = acc;
                    }
                    _ => {
                        for c in 0..ch {
                            let mut acc = 0.0f32;
                            for (k, &w) in kernel.iter().enumerate() {
                                acc += w * in_samples[(s0 + k) * ch + c];
                            }
                            out_chunk[local_n * ch + c] = acc;
                        }
                    }
                }
            } else {
                for c in 0..ch {
                    let mut acc = 0.0f32;
                    for (k, &w) in kernel.iter().enumerate() {
                        let i = start + k as i64;
                        if i >= 0 && (i as usize) < frames_in {
                            acc += w * in_samples[i as usize * ch + c];
                        }
                    }
                    out_chunk[local_n * ch + c] = acc;
                }
            }
        }
    };

    let workers = if frames_out >= 32_768 {
        std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1)
            .clamp(1, 8)
    } else {
        1
    };

    if workers == 1 {
        process_chunk(0, &mut samples);
    } else {
        let frames_per_worker = frames_out.div_ceil(workers);
        std::thread::scope(|scope| {
            for (wi, chunk) in samples.chunks_mut(frames_per_worker * ch).enumerate() {
                let start_frame = wi * frames_per_worker;
                scope.spawn(move || process_chunk(start_frame, chunk));
            }
        });
    }

    Pcm {
        rate: pcm.rate,
        channels: pcm.channels,
        samples,
    }
}

/// Shifts the musical pitch of `pcm` by `semitones` (`-6..=6`) while preserving its exact frame count and sample rate.
pub fn shift_pcm(pcm: &Pcm, semitones: i32) -> Pcm {
    let semitones = clamp_semitones(semitones);
    if semitones == 0 || pcm.samples.is_empty() {
        return Pcm {
            rate: pcm.rate,
            channels: pcm.channels,
            samples: pcm.samples.clone(),
        };
    }
    let ratio = pitch_ratio(semitones);
    let stretched = time_stretch(pcm, ratio);
    let mut shifted = resample_to_frames(&stretched, ratio, pcm.frames());

    // Prevent inter-sample clipping on loud mastered tracks without distorting dynamics.
    let peak = shifted.samples.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
    if peak > 0.99 {
        let gain = 0.99 / peak;
        for s in &mut shifted.samples {
            *s *= gain;
        }
    }
    shifted
}

/// Decodes `path`, shifts its pitch by `semitones`, and encodes the result as a constant-bitrate MP3.
pub fn shift_audio_to_mp3(path: &Path, semitones: i32, kbps: u32) -> Result<Vec<u8>, String> {
    let pcm = audio::to_stereo_or_mono(audio::decode(path)?);
    let shifted = shift_pcm(&pcm, semitones);
    audio::encode_mp3(&shifted, kbps)
}

/// Remuxes an imported karaoke video MP4, keeping its H.264 video stream untouched while replacing its audio stream
/// with a pitch-shifted AAC-LC version.
pub fn shift_video_audio_mp4(src: &Path, target: &Path, semitones: i32) -> Result<(), String> {
    let pcm = audio::to_stereo_or_mono(audio::decode(src)?);
    let shifted = shift_pcm(&pcm, semitones);
    let audio_bitrate = 192_000u32;
    let mut aac = AacEncoder::new(shifted.rate, shifted.channels, audio_bitrate)?;
    let frames = shifted.frames();
    let units = aac.encode_all(&shifted.samples)?;
    let audio_samples: Vec<OutSample> = units
        .into_iter()
        .map(|data| OutSample {
            data,
            duration: 1024,
            cts: 0,
            sync: true,
        })
        .collect();
    let audio_ms = (frames as u64 * 1000 + shifted.rate as u64 / 2) / shifted.rate as u64;
    let audio_track = OutTrack {
        handler: *b"soun",
        timescale: shifted.rate,
        sample_entry: mp4::mp4a_entry(
            shifted.channels as u16,
            shifted.rate,
            &aac.config,
            audio_bitrate,
        ),
        width: 0,
        height: 0,
        edits: vec![(audio_ms, aac.delay as i64)],
        samples: audio_samples,
    };
    mp4::replace_audio_track(src, target, audio_track)
}

/// Regenerates (or deletes, when `semitones == 0`) the song's pitch-shifted karaoke audio or video copy from its
/// unshifted original. Shared by Studio saves, key-shift updates, and AI agent retries.
pub fn sync_song_media(song_id: &str, semitones: i32) -> Result<(), String> {
    let semitones = clamp_semitones(semitones);
    if semitones == 0 {
        crate::storage::set_pitched_audio(song_id, None).map_err(|e| e.to_string())?;
        crate::storage::set_pitched_video_from_temp(song_id, None).map_err(|e| e.to_string())?;
        return Ok(());
    }
    let Some(song) = crate::storage::get_song(song_id) else {
        return Err("השיר לא נמצא".into());
    };
    if let Some(video_path) = song.imported_video_path() {
        let tmp = crate::storage::pitched_video_temp_path(song_id);
        let res = shift_video_audio_mp4(&video_path, &tmp, semitones);
        if let Err(e) = res {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("שינוי הטון של הסרטון נכשל: {}", e));
        }
        crate::storage::set_pitched_video_from_temp(song_id, Some(&tmp))
            .map_err(|e| e.to_string())?;
        crate::storage::set_pitched_audio(song_id, None).map_err(|e| e.to_string())?;
    } else if let Some(audio_path) = song.audio_file() {
        let mp3 = shift_audio_to_mp3(&audio_path, semitones, 192)
            .map_err(|e| format!("שינוי הטון של השמע נכשל: {}", e))?;
        crate::storage::set_pitched_audio(song_id, Some(&mp3)).map_err(|e| e.to_string())?;
        crate::storage::set_pitched_video_from_temp(song_id, None).map_err(|e| e.to_string())?;
    } else {
        crate::storage::set_pitched_audio(song_id, None).map_err(|e| e.to_string())?;
        crate::storage::set_pitched_video_from_temp(song_id, None).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_pcm(rate: u32, hz: f64, seconds: f64, channels: usize) -> Pcm {
        let frames = (rate as f64 * seconds).round() as usize;
        let mut samples = Vec::with_capacity(frames * channels);
        for n in 0..frames {
            let t = n as f64 / rate as f64;
            let v = (TAU * hz * t).sin() as f32 * 0.5;
            for _ in 0..channels {
                samples.push(v);
            }
        }
        Pcm {
            rate,
            channels,
            samples,
        }
    }

    /// Estimates the dominant frequency in Hz of the middle section of channel `ch` using a Hann-windowed FFT with
    /// parabolic peak interpolation.
    fn dominant_hz(pcm: &Pcm, channel: usize) -> f64 {
        let frames = pcm.frames();
        let n = 16384usize.min(frames.next_power_of_two() / 2).max(1024);
        let start = frames.saturating_sub(n) / 2;
        let mut buf: Vec<Complex<f32>> = (0..n)
            .map(|i| {
                let w = 0.5 * (1.0 - (TAU * i as f64 / n as f64).cos());
                let s = pcm.samples[(start + i) * pcm.channels + channel] as f64;
                Complex::new((s * w) as f32, 0.0)
            })
            .collect();
        let mut planner = FftPlanner::<f32>::new();
        planner.plan_fft_forward(n).process(&mut buf);
        let half = n / 2;
        let (peak_k, _) = buf[1..half]
            .iter()
            .enumerate()
            .map(|(i, c)| (i + 1, c.norm_sqr()))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap();
        let y0 = buf[peak_k - 1].norm() as f64;
        let y1 = buf[peak_k].norm() as f64;
        let y2 = buf[peak_k + 1].norm() as f64;
        let denom = y0 - 2.0 * y1 + y2;
        let delta = if denom.abs() > 1e-12 {
            0.5 * (y0 - y2) / denom
        } else {
            0.0
        };
        (peak_k as f64 + delta) * pcm.rate as f64 / n as f64
    }

    #[test]
    fn zero_semitones_returns_identical_samples() {
        let pcm = sine_pcm(44_100, 440.0, 0.5, 2);
        let out = shift_pcm(&pcm, 0);
        assert_eq!(out.rate, pcm.rate);
        assert_eq!(out.channels, pcm.channels);
        assert_eq!(out.samples, pcm.samples);
    }

    #[test]
    fn pitch_shift_moves_frequency_and_preserves_exact_length() {
        let rate = 44_100;
        let base_hz = 440.0;
        let pcm = sine_pcm(rate, base_hz, 0.8, 2);
        for semitones in [-5, -1, 1, 5] {
            let out = shift_pcm(&pcm, semitones);
            assert_eq!(out.rate, rate);
            assert_eq!(out.channels, 2);
            assert_eq!(out.frames(), pcm.frames());
            let expected = base_hz * pitch_ratio(semitones);
            let measured = dominant_hz(&out, 0);
            let cents_err = 1200.0 * (measured / expected).log2().abs();
            assert!(
                cents_err < 10.0,
                "semitones={}: expected {:.2} Hz, got {:.2} Hz ({:.2} cents off)",
                semitones,
                expected,
                measured,
                cents_err
            );
        }
    }

    #[test]
    fn pitch_shift_preserves_stereo_panning() {
        // Signal strongly panned left (L=0.6, R=0.15)
        let rate = 44_100u32;
        let frames = rate as usize;
        let mut samples = Vec::with_capacity(frames * 2);
        for n in 0..frames {
            let v = (TAU * 330.0 * n as f64 / rate as f64).sin() as f32;
            samples.push(v * 0.6);
            samples.push(v * 0.15);
        }
        let pcm = Pcm {
            rate,
            channels: 2,
            samples,
        };
        let out = shift_pcm(&pcm, -3);
        let mut l_rms = 0.0f64;
        let mut r_rms = 0.0f64;
        for n in (frames / 4)..(frames * 3 / 4) {
            let l = out.samples[n * 2] as f64;
            let r = out.samples[n * 2 + 1] as f64;
            l_rms += l * l;
            r_rms += r * r;
        }
        let ratio = (l_rms / r_rms).sqrt();
        assert!(
            (ratio - 4.0).abs() < 0.2,
            "stereo L/R ratio drifted: expected ~4.0, got {:.3}",
            ratio
        );
    }

    #[test]
    fn pitch_shift_preserves_event_timing() {
        // Short tone burst centered at t = 0.75 s inside 1.5 s of silence
        let rate = 44_100u32;
        let frames = (rate as f64 * 1.5) as usize;
        let center = (rate as f64 * 0.75) as usize;
        let burst_half = rate as usize / 20; // 50 ms each side
        let mut samples = vec![0.0f32; frames];
        for (n, s) in samples.iter_mut().enumerate() {
            let dist = (n as isize - center as isize).unsigned_abs();
            if dist < burst_half {
                let env = 0.5 * (1.0 + (PI * dist as f64 / burst_half as f64).cos());
                *s = ((TAU * 523.25 * n as f64 / rate as f64).sin() * env * 0.6) as f32;
            }
        }
        let pcm = Pcm {
            rate,
            channels: 1,
            samples,
        };
        for semitones in [-3, 3] {
            let out = shift_pcm(&pcm, semitones);
            let mut weighted = 0.0f64;
            let mut total = 0.0f64;
            for (n, &s) in out.samples.iter().enumerate() {
                let e = (s as f64) * (s as f64);
                weighted += n as f64 * e;
                total += e;
            }
            let centroid_sec = (weighted / total) / rate as f64;
            assert!(
                (centroid_sec - 0.75).abs() < 0.02,
                "semitones={}: burst moved from 0.75s to {:.4}s",
                semitones,
                centroid_sec
            );
        }
    }

    #[test]
    fn shift_video_audio_mp4_preserves_video_and_shifts_audio() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("orig.mp4");
        let dst = dir.path().join("pitched.mp4");

        // Build a valid minimal MP4 with a dummy H.264 video track and a real 440 Hz stereo AAC audio track
        let pcm = sine_pcm(44_100, 440.0, 1.5, 2);
        let mut aac = AacEncoder::new(44_100, 2, 128_000).unwrap();
        let units = aac.encode_all(&pcm.samples).unwrap();
        let audio_samples: Vec<OutSample> = units
            .into_iter()
            .map(|data| OutSample {
                data,
                duration: 1024,
                cts: 0,
                sync: true,
            })
            .collect();
        let sps = vec![0x67, 0x64, 0x00, 0x28, 0xAC, 0xD9];
        let pps = vec![0x68, 0xEE, 0x3C, 0x80];
        let video_payload = vec![0x00, 0x00, 0x00, 0x02, 0x65, 0x88];
        let video_track = OutTrack {
            handler: *b"vide",
            timescale: 1000,
            sample_entry: mp4::avc1_entry(640, 360, &sps, &pps),
            width: 640,
            height: 360,
            edits: Vec::new(),
            samples: (0..3)
                .map(|_| OutSample {
                    data: video_payload.clone(),
                    duration: 500,
                    cts: 0,
                    sync: true,
                })
                .collect(),
        };
        let audio_track = OutTrack {
            handler: *b"soun",
            timescale: 44_100,
            sample_entry: mp4::mp4a_entry(2, 44_100, &aac.config, 128_000),
            width: 0,
            height: 0,
            edits: vec![(1500, aac.delay as i64)],
            samples: audio_samples,
        };
        mp4::write_movie(&src, &[video_track, audio_track]).unwrap();

        shift_video_audio_mp4(&src, &dst, 3).unwrap();

        let out_movie = mp4::read_movie(&dst).unwrap();
        let out_video = out_movie.tracks.iter().find(|t| t.is_video()).unwrap();
        assert_eq!(out_video.samples.len(), 3);
        assert_eq!((out_video.width, out_video.height), (640, 360));

        let decoded = audio::decode(&dst).unwrap();
        let expected = 440.0 * pitch_ratio(3);
        let measured = dominant_hz(&decoded, 0);
        let cents_err = 1200.0 * (measured / expected).log2().abs();
        assert!(
            cents_err < 12.0,
            "MP4 audio shift +3: expected {:.2} Hz, got {:.2} Hz ({:.2} cents off)",
            expected,
            measured,
            cents_err
        );
    }
}
