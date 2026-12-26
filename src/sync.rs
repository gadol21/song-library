//! Lining up two recordings of the same song (a karaoke track and a version with the singer) by their music, no AI.
//!
//! Both are reduced to an onset-strength curve (spectral flux: how much new sound starts in each 5 ms step), and the
//! shift at which the two curves agree best is the offset between the recordings. Karaoke tracks are usually played to
//! the original's tempo, so one shift holds for the whole song (on the test song: 0.455 s everywhere the music overlaps,
//! the windows that disagreed being off by whole beats). The search runs coarse first (50 ms steps over +-60 s, where
//! the whole song's structure makes the answer unique), then fine (5 ms steps near it).

use rustfft::{num_complex::Complex, FftPlanner};

use crate::audio::Pcm;

/// Sample rate everything here (and the clips sent to Gemini) works at
pub const RATE: u32 = 16_000;
const FFT_SIZE: usize = 512;
const HOP: usize = 80; // 5 ms
const COARSE_FACTOR: usize = 10; // 50 ms
/// When track lengths match within this margin, tighten the overhang bound and square the overlap weight
/// so repeated choruses cannot false-lock onto huge +-50-60s shifts that push lyrics past the song's end.
const SAME_LENGTH_DIFF_SECONDS: f64 = 15.0;
const SAME_LENGTH_OVERHANG_SECONDS: f64 = 20.0;
const DIFF_LENGTH_OVERHANG_SECONDS: f64 = 25.0;
/// Number of distinct coarse peaks refined and scored by local stretch agreement.
const TOP_COARSE_PEAKS: usize = 5;
/// Minimum spacing (seconds) between distinct coarse peaks.
const PEAK_MIN_SEPARATION_SECONDS: f64 = 2.0;

/// Mono at 16 kHz (linear interpolation: plenty for onset curves and for the model's ears).
pub fn mono_16k(pcm: &Pcm) -> Vec<f32> {
    let ch = pcm.channels.max(1);
    let frames = pcm.samples.len() / ch;
    let mono: Vec<f32> = (0..frames)
        .map(|f| pcm.samples[f * ch..(f + 1) * ch].iter().sum::<f32>() / ch as f32)
        .collect();
    if pcm.rate == RATE || mono.is_empty() {
        return mono;
    }
    let step = pcm.rate as f64 / RATE as f64;
    let n = ((frames as f64) / step).floor() as usize;
    (0..n)
        .map(|i| {
            let x = i as f64 * step;
            let a = x.floor() as usize;
            let t = (x - a as f64) as f32;
            let b = (a + 1).min(frames - 1);
            mono[a] * (1.0 - t) + mono[b] * t
        })
        .collect()
}

/// Spectral flux per 5 ms, normalized to mean 0 and standard deviation 1.
fn onset_curve(x: &[f32]) -> Vec<f32> {
    if x.len() < FFT_SIZE {
        return Vec::new();
    }
    let fft = FftPlanner::<f32>::new().plan_fft_forward(FFT_SIZE);
    let window: Vec<f32> = (0..FFT_SIZE)
        .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / FFT_SIZE as f32).cos())
        .collect();
    let mut prev: Option<Vec<f32>> = None;
    let mut out = Vec::new();
    let mut buf = vec![Complex::new(0.0f32, 0.0); FFT_SIZE];
    let mut i = 0;
    while i + FFT_SIZE <= x.len() {
        for (k, b) in buf.iter_mut().enumerate() {
            *b = Complex::new(x[i + k] * window[k], 0.0);
        }
        fft.process(&mut buf);
        let mag: Vec<f32> = buf[..FFT_SIZE / 2]
            .iter()
            .map(|c| c.norm().ln_1p())
            .collect();
        out.push(prev.as_ref().map_or(0.0, |p| {
            mag.iter().zip(p).map(|(m, q)| (m - q).max(0.0)).sum()
        }));
        prev = Some(mag);
        i += HOP;
    }
    let mean = out.iter().sum::<f32>() / out.len() as f32;
    let sd = (out.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / out.len() as f32)
        .sqrt()
        .max(1e-6);
    out.iter().map(|v| (v - mean) / sd).collect()
}

/// Mean product of a[i] and b[i + lag] over their overlap (None when they overlap less than `min_overlap`).
fn correlation(a: &[f32], b: &[f32], lag: i64, min_overlap: usize) -> Option<f32> {
    let start = 0.max(-lag) as usize;
    let end = (a.len() as i64).min(b.len() as i64 - lag);
    if end - (start as i64) < min_overlap as i64 {
        return None;
    }
    let end = end as usize;
    let sum: f32 = (start..end)
        .map(|i| a[i] * b[(i as i64 + lag) as usize])
        .sum();
    Some(sum / (end - start) as f32)
}

/// Fraction of the shorter curve covered by the overlap at `lag`.
fn overlap_ratio(a_len: usize, b_len: usize, lag: i64) -> f32 {
    let shorter = a_len.min(b_len).max(1) as f32;
    let start = 0i64.max(-lag);
    let end = (a_len as i64).min(b_len as i64 - lag);
    let overlap = (end - start).max(0) as f32;
    (overlap / shorter).clamp(0.0, 1.0)
}

/// Penalize correlation when `lag` pushes portions of the shorter track outside the longer track.
fn penalized_corr(corr: f32, ratio: f32, same_length: bool) -> f32 {
    let weight = if same_length { ratio * ratio } else { ratio };
    if corr > 0.0 {
        corr * weight
    } else {
        corr / weight.max(0.1)
    }
}

/// Tempo in beats per minute (mono 16 kHz): the strongest repeat period of the onset curve between 60 and 200 BPM,
/// folded into 70-180 so a half or double reading lands on the usual one.
pub fn estimate_bpm(x: &[f32]) -> Option<f64> {
    let c = onset_curve(x);
    let frame = HOP as f64 / RATE as f64;
    let (min_lag, max_lag) = ((60.0 / 200.0 / frame) as i64, (1.0 / frame) as i64);
    if (c.len() as i64) < max_lag * 4 {
        return None;
    }
    let scores: Vec<f32> = (min_lag - 1..=max_lag + 1)
        .map(|l| correlation(&c, &c, l, 1).unwrap_or(0.0))
        .collect();
    let (i, best) = (1..scores.len() - 1)
        .map(|i| (i, scores[i]))
        .filter(|(i, v)| *v >= scores[i - 1] && *v >= scores[i + 1])
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    if best <= 0.0 {
        return None;
    }
    let (a, b, d) = (scores[i - 1], scores[i], scores[i + 1]);
    let shift = if a - 2.0 * b + d != 0.0 {
        0.5 * (a - d) / (a - 2.0 * b + d)
    } else {
        0.0
    };
    let mut bpm = 60.0 / ((min_lag - 1 + i as i64) as f64 + shift as f64) / frame;
    while bpm < 70.0 {
        bpm *= 2.0;
    }
    while bpm >= 180.0 {
        bpm /= 2.0;
    }
    Some(bpm)
}

/// How two recordings line up: `singer time = karaoke time + offset`.
#[derive(Debug, Clone, Copy)]
pub struct Sync {
    pub offset: f64,
    /// Share of 15 s stretches of the karaoke track whose own best shift agrees with `offset` (within 60 ms)
    pub agreement: f64,
}

/// Compute local 15 s stretch agreement for a candidate fine `lag`.
fn stretch_agreement(k: &[f32], s: &[f32], best: i64, per_second: usize) -> f64 {
    let win = (15 * per_second).min(k.len());
    let stride = (10 * per_second).min((win / 2).max(1));
    let (mut agree, mut total) = (0, 0);
    let mut at = 0;
    while win >= 4 * per_second && at + win <= k.len() {
        let piece = &k[at..at + win];
        let local = (best - per_second as i64 / 2..=best + per_second as i64 / 2)
            .filter_map(|lag| {
                let from = at as i64 + lag;
                (from >= 0 && from as usize + win <= s.len()).then(|| {
                    (
                        correlation(piece, &s[from as usize..from as usize + win], 0, win / 2)
                            .unwrap_or(f32::MIN),
                        lag,
                    )
                })
            })
            .max_by(|a, b| a.0.total_cmp(&b.0));
        if let Some((_, lag)) = local {
            total += 1;
            if (lag - best).abs() <= 12 {
                agree += 1;
            }
        }
        at += stride;
    }
    if total > 0 {
        agree as f64 / total as f64
    } else {
        0.0
    }
}

fn find_offset_in_range(
    karaoke: &[f32],
    singer: &[f32],
    min_offset_secs: f64,
    max_offset_secs: f64,
    penalize_overhang: bool,
) -> Option<Sync> {
    let (k, s) = (onset_curve(karaoke), onset_curve(singer));
    if k.is_empty() || s.is_empty() {
        return None;
    }
    let coarse = |c: &[f32]| -> Vec<f32> {
        c.chunks(COARSE_FACTOR)
            .map(|w| w.iter().sum::<f32>() / w.len() as f32)
            .collect()
    };
    let (kc, sc) = (coarse(&k), coarse(&s));
    let per_second = RATE as usize / HOP;
    let steps_per_second = (per_second / COARSE_FACTOR) as f64;
    let k_secs = k.len() as f64 / per_second as f64;
    let s_secs = s.len() as f64 / per_second as f64;
    let same_length = (s_secs - k_secs).abs() <= SAME_LENGTH_DIFF_SECONDS;

    let min_lag = (min_offset_secs * steps_per_second).floor() as i64;
    let max_lag = (max_offset_secs * steps_per_second).ceil() as i64;
    if min_lag > max_lag {
        return None;
    }

    let min_overlap_secs = 20.0_f64.min((k_secs.min(s_secs) * 0.7).max(4.0));
    let min_overlap_coarse = (min_overlap_secs * steps_per_second) as usize;

    let mut scored_coarse: Vec<(f32, i64)> = (min_lag..=max_lag)
        .filter_map(|lag| {
            let corr = correlation(&kc, &sc, lag, min_overlap_coarse)?;
            let score = if penalize_overhang {
                penalized_corr(corr, overlap_ratio(kc.len(), sc.len(), lag), same_length)
            } else {
                corr
            };
            Some((score, lag))
        })
        .collect();
    if scored_coarse.is_empty() {
        return None;
    }
    scored_coarse.sort_by(|a, b| b.0.total_cmp(&a.0));

    let min_sep = (PEAK_MIN_SEPARATION_SECONDS * steps_per_second).round() as i64;
    let mut peak_lags: Vec<i64> = Vec::with_capacity(TOP_COARSE_PEAKS + 1);
    for &(_, lag) in &scored_coarse {
        if peak_lags.iter().all(|&p| (lag - p).abs() >= min_sep) {
            peak_lags.push(lag);
            if peak_lags.len() >= TOP_COARSE_PEAKS {
                break;
            }
        }
    }
    // When track lengths match closely, always verify a near-zero lag so a weak/noisy true 0 s lock
    // isn't crowded out of the top-K coarse peaks by repeated-chorus echoes.
    if same_length && min_lag <= 0 && max_lag >= 0 && peak_lags.iter().all(|&p| p.abs() >= min_sep)
    {
        if let Some(&(_, zero_lag)) = scored_coarse.iter().find(|&&(_, lag)| lag.abs() <= min_sep) {
            peak_lags.push(zero_lag);
        }
    }

    let fine_range = 2 * COARSE_FACTOR as i64;
    let min_overlap_fine = min_overlap_coarse * COARSE_FACTOR;
    struct RefinedPeak {
        fine_lag: i64,
        agreement: f64,
        score: f32,
    }
    let mut refined = Vec::with_capacity(peak_lags.len());
    for coarse_lag in peak_lags {
        let center = coarse_lag * COARSE_FACTOR as i64;
        let Some((fine_corr, best_fine)) = (center - fine_range..=center + fine_range)
            .filter_map(|lag| correlation(&k, &s, lag, min_overlap_fine).map(|c| (c, lag)))
            .max_by(|a, b| a.0.total_cmp(&b.0))
        else {
            continue;
        };
        let agreement = stretch_agreement(&k, &s, best_fine, per_second);
        let score = if penalize_overhang {
            penalized_corr(
                fine_corr,
                overlap_ratio(k.len(), s.len(), best_fine),
                same_length,
            )
        } else {
            fine_corr
        };
        refined.push(RefinedPeak {
            fine_lag: best_fine,
            agreement,
            score,
        });
    }

    let max_agree = refined.iter().map(|r| r.agreement).fold(0.0f64, f64::max);
    let winner = if max_agree >= 0.35 {
        // Prefer candidates that actually lock across the song; break near-ties by penalized correlation.
        let floor = (max_agree - 0.05).max(0.35);
        refined
            .into_iter()
            .filter(|r| r.agreement >= floor)
            .max_by(|a, b| a.score.total_cmp(&b.score))?
    } else {
        refined.into_iter().max_by(|a, b| {
            let sa = a.score + a.agreement as f32 * 0.25;
            let sb = b.score + b.agreement as f32 * 0.25;
            sa.total_cmp(&sb)
        })?
    };

    Some(Sync {
        offset: winner.fine_lag as f64 * HOP as f64 / RATE as f64,
        agreement: winner.agreement,
    })
}

/// Find the offset between a karaoke track and a singer version (both mono 16 kHz).
pub fn find_offset(karaoke: &[f32], singer: &[f32]) -> Option<Sync> {
    let per_second = RATE as f64;
    let k_secs = karaoke.len() as f64 / per_second;
    let s_secs = singer.len() as f64 / per_second;
    let shorter = k_secs.min(s_secs);
    let base_overhang = if (s_secs - k_secs).abs() <= SAME_LENGTH_DIFF_SECONDS {
        SAME_LENGTH_OVERHANG_SECONDS
    } else {
        DIFF_LENGTH_OVERHANG_SECONDS
    };
    let overhang = base_overhang.min((shorter * 0.45).max(4.0));
    let min_offset = (s_secs - k_secs).min(0.0) - overhang;
    let max_offset = (s_secs - k_secs).max(0.0) + overhang;
    find_offset_in_range(karaoke, singer, min_offset, max_offset, true)
}

/// Hint-guided offset search within `hint_offset_secs +- radius_secs` (where `singer = karaoke + offset`).
pub fn find_offset_near(
    karaoke: &[f32],
    singer: &[f32],
    hint_offset_secs: f64,
    radius_secs: f64,
) -> Option<Sync> {
    if !hint_offset_secs.is_finite() || !radius_secs.is_finite() || radius_secs <= 0.0 {
        return None;
    }
    let radius = radius_secs.clamp(0.5, 30.0);
    find_offset_in_range(
        karaoke,
        singer,
        hint_offset_secs - radius,
        hint_offset_secs + radius,
        false,
    )
}

/// A piece of a 16 kHz mono recording as a 16-bit WAV file (what is sent to Gemini).
pub fn wav_clip(x: &[f32], from: f64, to: f64) -> Vec<u8> {
    let a = ((from.max(0.0) * RATE as f64) as usize).min(x.len());
    let b = ((to.max(0.0) * RATE as f64) as usize).clamp(a, x.len());
    let data: Vec<u8> = x[a..b]
        .iter()
        .flat_map(|v| ((v.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes())
        .collect();
    let mut out = Vec::with_capacity(44 + data.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&RATE.to_le_bytes());
    out.extend_from_slice(&(RATE * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&data);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Clicks at irregular times, as a stand-in for music
    fn clicks(times: &[f64], seconds: f64) -> Vec<f32> {
        let mut x = vec![0.0f32; (seconds * RATE as f64) as usize];
        for (n, t) in times.iter().enumerate() {
            let at = (t * RATE as f64) as usize;
            for k in 0..400 {
                if at + k < x.len() {
                    x[at + k] = ((k as f32 * (0.3 + 0.05 * (n % 7) as f32)).sin())
                        * (1.0 - k as f32 / 400.0);
                }
            }
        }
        x
    }

    #[test]
    fn finds_the_shift_between_two_recordings() {
        let mut times = Vec::new();
        let mut t = 0.3;
        let mut n = 0u32;
        while t < 34.0 {
            times.push(t);
            n = n.wrapping_mul(1103515245).wrapping_add(12345);
            t += 0.2 + (n >> 16) as f64 % 600.0 / 1000.0;
        }
        let karaoke = clicks(&times, 36.0);
        // The singer version starts 2.5 s later and is shorter at the end
        let singer = clicks(
            &times
                .iter()
                .map(|t| t + 2.5)
                .filter(|t| *t < 31.0)
                .collect::<Vec<_>>(),
            32.0,
        );
        let sync = find_offset(&karaoke, &singer).unwrap();
        assert!((sync.offset - 2.5).abs() < 0.011, "{:?}", sync);
        assert!(sync.agreement > 0.8, "{:?}", sync);
    }

    #[test]
    fn estimates_the_tempo_of_a_click_track() {
        let times: Vec<f64> = (0..32).map(|i| 0.2 + i as f64 * 0.5).collect(); // 120 BPM
        let bpm = estimate_bpm(&clicks(&times, 17.0)).unwrap();
        assert!((bpm - 120.0).abs() < 1.5, "{}", bpm);
    }

    #[test]
    fn finds_the_shift_when_karaoke_was_cut_deep_into_the_song() {
        let mut times = Vec::new();
        let mut t = 0.3;
        let mut n = 7u32;
        while t < 102.0 {
            times.push(t);
            n = n.wrapping_mul(1103515245).wrapping_add(12345);
            t += 0.2 + (n >> 16) as f64 % 600.0 / 1000.0;
        }
        let singer = clicks(&times, 104.0);
        // Karaoke kept only [70s, 96s] of the song (> MAX_SHIFT_SECONDS = 60s)
        let karaoke = clicks(
            &times
                .iter()
                .filter(|&&t| (70.0..=96.0).contains(&t))
                .map(|&t| t - 70.0)
                .collect::<Vec<_>>(),
            26.0,
        );
        let sync = find_offset(&karaoke, &singer).unwrap();
        assert!((sync.offset - 70.0).abs() < 0.015, "{:?}", sync);
        assert!(sync.agreement > 0.8, "{:?}", sync);
    }

    #[test]
    fn wav_header_is_valid() {
        let w = wav_clip(&vec![0.5; 16_000], 0.0, 0.5);
        assert_eq!(&w[..4], b"RIFF");
        assert_eq!(w.len(), 44 + 8000 * 2);
    }

    #[test]
    fn rejects_large_false_offset_when_durations_match() {
        // Two ~130 s tracks of nearly identical length where a pattern repeats 55 s later:
        // find_offset must stay within the tightened same-length bound rather than locking on +-55 s.
        let mut base = Vec::new();
        let mut t = 0.5;
        let mut n = 42u32;
        while t < 45.0 {
            base.push(t);
            n = n.wrapping_mul(1103515245).wrapping_add(12345);
            t += 0.25 + (n >> 16) as f64 % 500.0 / 1000.0;
        }
        let mut times = base.clone();
        times.extend(base.iter().map(|x| x + 55.0));
        let karaoke = clicks(&times, 128.0);
        let singer = clicks(&times.iter().map(|x| x + 0.4).collect::<Vec<_>>(), 129.0);
        let sync = find_offset(&karaoke, &singer).unwrap();
        assert!((sync.offset - 0.4).abs() < 0.02, "{:?}", sync);
        assert!(sync.agreement > 0.8, "{:?}", sync);
    }

    #[test]
    fn find_offset_near_locks_around_hint() {
        let mut times = Vec::new();
        let mut t = 0.3;
        let mut n = 13u32;
        while t < 40.0 {
            times.push(t);
            n = n.wrapping_mul(1103515245).wrapping_add(12345);
            t += 0.2 + (n >> 16) as f64 % 600.0 / 1000.0;
        }
        let karaoke = clicks(&times, 42.0);
        let singer = clicks(&times.iter().map(|t| t + 3.2).collect::<Vec<_>>(), 46.0);
        let sync = find_offset_near(&karaoke, &singer, 3.0, 4.0).unwrap();
        assert!((sync.offset - 3.2).abs() < 0.02, "{:?}", sync);
        assert!(sync.agreement > 0.8, "{:?}", sync);
    }
}
