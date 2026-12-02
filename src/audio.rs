//! Audio without FFmpeg: decoding (symphonia), MP3 encoding (LAME), AAC encoding (FDK) and file lengths.
//!
//! Lengths are computed the way ffprobe reported them (the Python app asked ffprobe), because they reach the AI
//! prompts ("It is 3:41 long") and the export timings.

use std::fs::File;
use std::path::Path;

use symphonia::core::audio::sample::Sample;
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

use crate::mp4;

/// Decoded audio: interleaved samples in [-1, 1].
pub struct Pcm {
    pub rate: u32,
    pub channels: usize,
    pub samples: Vec<f32>,
}

impl Pcm {
    pub fn frames(&self) -> usize {
        self.samples.len() / self.channels.max(1)
    }
}

/// Open an audio file and probe its container.
fn open(path: &Path) -> Result<Box<dyn FormatReader>, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    symphonia::default::get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| format!("unsupported audio format ({})", e))
}

/// Decode a whole audio file (mp3, m4a/aac, wav, flac, ogg vorbis, aiff, alac). Encoder delay and padding are
/// removed, as FFmpeg does, so the audio starts exactly at its first real sample.
pub fn decode(path: &Path) -> Result<Pcm, String> {
    let mut format = open(path)?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or("no audio track")?;
    let track_id = track.id;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or("no audio track")?;
    let mut rate = params.sample_rate.unwrap_or(44100);
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map_err(|e| format!("unsupported audio codec ({})", e))?;

    let mut channels = 0usize;
    let mut samples: Vec<f32> = Vec::new();
    let mut chunk: Vec<f32> = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(SymError::ResetRequired) => break,
            Err(e) => return Err(e.to_string()),
        };
        if packet.track_id != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymError::DecodeError(_)) => continue,
            Err(e) => return Err(e.to_string()),
        };
        rate = decoded.spec().rate();
        let ch = decoded.spec().channels().count();
        if channels == 0 {
            channels = ch;
        }
        chunk.resize(decoded.samples_interleaved(), f32::MID);
        decoded.copy_to_slice_interleaved(&mut chunk);
        let frames = chunk.len() / ch.max(1);
        // Gapless trimming
        let start = (packet.trim_start.get() as usize).min(frames);
        let end = frames
            .saturating_sub(packet.trim_end.get() as usize)
            .max(start);
        let data = &chunk[start * ch..end * ch];
        if ch == channels {
            samples.extend_from_slice(data);
        } else {
            // A change of layout mid-stream: map onto the first one
            for frame in data.chunks(ch) {
                for c in 0..channels {
                    samples.push(frame[c.min(ch - 1)]);
                }
            }
        }
    }
    if channels == 0 {
        return Err("the file has no audio".into());
    }
    let mut pcm = Pcm {
        rate,
        channels,
        samples,
    };
    apply_mp4_edit_list(path, &mut pcm);
    Ok(pcm)
}

/// Returns `(skip_frames, max_keep_frames)` from an MP4/M4A edit list, if present.
fn mp4_edit_bounds(path: &Path, rate: u32) -> (usize, Option<usize>) {
    let Ok(movie) = mp4::read_movie(path) else {
        return (0, None);
    };
    let Some(track) = movie.tracks.iter().find(|t| t.is_audio()) else {
        return (0, None);
    };
    let Some(&(segment, media_time)) = track.edits.iter().find(|e| e.1 >= 0) else {
        return (0, None);
    };
    if track.timescale == 0 || rate == 0 {
        return (0, None);
    }
    let to_frames =
        |ticks: u64, scale: u32| (ticks as u128 * rate as u128 / scale as u128) as usize;
    let skip = to_frames(media_time as u64, track.timescale);
    let max_keep = if segment > 0 && movie.timescale > 0 {
        Some(to_frames(segment, movie.timescale))
    } else {
        None
    };
    (skip, max_keep)
}

/// MP4/M4A files say where the real audio starts and how long it is in an edit list (it hides the AAC encoder's
/// priming samples). The decoder returns everything, so cut the audio the way FFmpeg does.
fn apply_mp4_edit_list(path: &Path, pcm: &mut Pcm) {
    let (skip_raw, max_keep) = mp4_edit_bounds(path, pcm.rate);
    if skip_raw == 0 && max_keep.is_none() {
        return;
    }
    let skip = skip_raw.min(pcm.frames());
    let mut keep = pcm.frames() - skip;
    if let Some(limit) = max_keep {
        keep = keep.min(limit);
    }
    let from = skip * pcm.channels;
    pcm.samples = pcm.samples[from..from + keep * pcm.channels].to_vec();
}

/// Stream-decode an audio/MP4 file packet by packet, invoking `on_chunk(rate, channels, interleaved_f32)`
/// as soon as initial frames are ready so real-time playback can begin within milliseconds.
///
/// Returning `false` from `on_chunk` cancels decoding immediately.
pub fn decode_streaming<F>(path: &Path, mut on_chunk: F) -> Result<(), String>
where
    F: FnMut(u32, usize, &[f32]) -> bool,
{
    let mut format = open(path)?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or("no audio track")?;
    let track_id = track.id;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or("no audio track")?;
    let mut rate = params.sample_rate.unwrap_or(44100);
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map_err(|e| format!("unsupported audio codec ({})", e))?;

    let mut channels = 0usize;
    let mut edit_initialized = false;
    let mut skip_remaining = 0usize;
    let mut keep_remaining: Option<usize> = None;

    let mut pending: Vec<f32> = Vec::with_capacity(8192 * 2);
    let mut first_flushed = false;
    let mut chunk: Vec<f32> = Vec::new();

    loop {
        if keep_remaining == Some(0) {
            break;
        }
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(SymError::ResetRequired) => break,
            Err(e) => return Err(e.to_string()),
        };
        if packet.track_id != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymError::DecodeError(_)) => continue,
            Err(e) => return Err(e.to_string()),
        };
        rate = decoded.spec().rate();
        let ch = decoded.spec().channels().count();
        if ch == 0 {
            continue;
        }
        if channels == 0 {
            channels = ch;
        }
        if !edit_initialized {
            edit_initialized = true;
            let (skip, max_keep) = mp4_edit_bounds(path, rate);
            skip_remaining = skip;
            keep_remaining = max_keep;
        }

        chunk.resize(decoded.samples_interleaved(), f32::MID);
        decoded.copy_to_slice_interleaved(&mut chunk);
        let frames = chunk.len() / ch;
        let start = (packet.trim_start.get() as usize).min(frames);
        let end = frames
            .saturating_sub(packet.trim_end.get() as usize)
            .max(start);

        let mut frame_start = start;
        let mut frame_end = end;

        // Apply MP4 edit-list upfront skip
        if skip_remaining > 0 {
            let avail = frame_end - frame_start;
            let to_skip = skip_remaining.min(avail);
            frame_start += to_skip;
            skip_remaining -= to_skip;
        }
        if frame_start >= frame_end {
            continue;
        }

        // Apply MP4 edit-list max duration
        if let Some(rem) = keep_remaining.as_mut() {
            let avail = frame_end - frame_start;
            if avail > *rem {
                frame_end = frame_start + *rem;
            }
            *rem -= frame_end - frame_start;
        }

        let data = &chunk[frame_start * ch..frame_end * ch];
        if ch == channels {
            pending.extend_from_slice(data);
        } else {
            for frame in data.chunks(ch) {
                for c in 0..channels {
                    pending.push(frame[c.min(ch - 1)]);
                }
            }
        }

        let flush_frames = if first_flushed { 8192 } else { 2048 };
        if pending.len() >= flush_frames * channels {
            if !on_chunk(rate, channels, &pending) {
                return Ok(());
            }
            pending.clear();
            first_flushed = true;
        }
    }

    if !pending.is_empty() && channels > 0 {
        let _ = on_chunk(rate, channels, &pending);
    }
    if channels == 0 {
        return Err("the file has no audio".into());
    }
    Ok(())
}

/// Mono or stereo version (encoders take at most two channels): extra channels are dropped.
pub fn to_stereo_or_mono(pcm: Pcm) -> Pcm {
    if pcm.channels <= 2 {
        return pcm;
    }
    let mut samples = Vec::with_capacity(pcm.frames() * 2);
    for frame in pcm.samples.chunks(pcm.channels) {
        samples.push(frame[0]);
        samples.push(frame[1]);
    }
    Pcm {
        rate: pcm.rate,
        channels: 2,
        samples,
    }
}

// ---------------------------------------------------------------- MP3

fn lame_bitrate(kbps: u32) -> mp3lame_encoder::Bitrate {
    use mp3lame_encoder::Bitrate::*;
    match kbps {
        0..=8 => Kbps8,
        9..=16 => Kbps16,
        17..=24 => Kbps24,
        25..=32 => Kbps32,
        33..=40 => Kbps40,
        41..=48 => Kbps48,
        49..=64 => Kbps64,
        65..=80 => Kbps80,
        81..=96 => Kbps96,
        97..=112 => Kbps112,
        113..=128 => Kbps128,
        129..=160 => Kbps160,
        161..=192 => Kbps192,
        193..=224 => Kbps224,
        225..=256 => Kbps256,
        _ => Kbps320,
    }
}

/// Resample to `rate` Hz with a windowed-sinc filter (a precomputed table of 1024 fractional positions, 32 taps each side), keeping
/// the channels. Clean enough for source separation; a plain linear interpolation would fold high frequencies back as noise.
pub fn resample(pcm: &Pcm, rate: u32) -> Pcm {
    if pcm.rate == rate || rate == 0 || pcm.samples.is_empty() {
        return Pcm {
            rate: pcm.rate,
            channels: pcm.channels,
            samples: pcm.samples.clone(),
        };
    }
    const PHASES: usize = 1024;
    const HALF: usize = 32;
    let ch = pcm.channels.max(1);
    let frames_in = pcm.samples.len() / ch;
    let ratio = rate as f64 / pcm.rate as f64;
    // Cut off a little below the lower of the two Nyquist frequencies
    let cutoff = ratio.min(1.0) * 0.96;
    let window = |x: f64| -> f64 {
        // Blackman-Harris over [-1, 1]
        let t = std::f64::consts::PI * (x + 1.0);
        0.35875 - 0.48829 * t.cos() + 0.14128 * (2.0 * t).cos() - 0.01168 * (3.0 * t).cos()
    };
    let reach = HALF as f64 / cutoff; // input samples each side
    let taps = (2.0 * reach).ceil() as usize + 2;
    let table: Vec<f32> = (0..PHASES)
        .flat_map(|p| {
            let frac = p as f64 / PHASES as f64;
            (0..taps).map(move |k| {
                // tap k sits at input offset (k - taps/2 + 1) from the floor position; distance from the exact position
                let d = (k as i64 - (taps as i64 / 2 - 1)) as f64 - frac;
                if d.abs() >= reach {
                    return 0.0f32;
                }
                let x = std::f64::consts::PI * d * cutoff;
                let sinc = if x.abs() < 1e-9 { 1.0 } else { x.sin() / x };
                (cutoff * sinc * window(d / reach)) as f32
            })
        })
        .collect();
    let frames_out = (frames_in as f64 * ratio).floor() as usize;
    let mut samples = vec![0.0f32; frames_out * ch];
    for n in 0..frames_out {
        let pos = n as f64 / ratio;
        let base = pos.floor();
        let phase = (((pos - base) * PHASES as f64).round() as usize).min(PHASES - 1);
        let start = base as i64 - (taps as i64 / 2 - 1);
        let kernel = &table[phase * taps..(phase + 1) * taps];
        for c in 0..ch {
            let mut acc = 0.0f32;
            for (k, w) in kernel.iter().enumerate() {
                let i = start + k as i64;
                if i >= 0 && (i as usize) < frames_in {
                    acc += w * pcm.samples[i as usize * ch + c];
                }
            }
            samples[n * ch + c] = acc;
        }
    }
    Pcm {
        rate,
        channels: pcm.channels,
        samples,
    }
}

/// Constant-bitrate MP3, with the LAME header (length, encoder delay and padding) like FFmpeg's libmp3lame wrote.
pub fn encode_mp3(pcm: &Pcm, kbps: u32) -> Result<Vec<u8>, String> {
    use mp3lame_encoder::{Builder, FlushGap, InterleavedPcm, MonoPcm};
    let err = |e: &dyn std::fmt::Debug| format!("MP3 encoding failed: {:?}", e);
    let mut builder = Builder::new().ok_or("MP3 encoder unavailable")?;
    builder
        .set_num_channels(pcm.channels as u8)
        .map_err(|e| err(&e))?;
    builder.set_sample_rate(pcm.rate).map_err(|e| err(&e))?;
    builder.set_brate(lame_bitrate(kbps)).map_err(|e| err(&e))?;
    builder.set_to_write_vbr_tag(true).map_err(|e| err(&e))?;
    let mut encoder = builder.build().map_err(|e| err(&e))?;

    let mut out: Vec<u8> = Vec::new();
    const CHUNK_FRAMES: usize = 1152 * 64;
    for chunk in pcm.samples.chunks(CHUNK_FRAMES * pcm.channels) {
        let frames = chunk.len() / pcm.channels;
        out.reserve(mp3lame_encoder::max_required_buffer_size(frames));
        if pcm.channels == 1 {
            encoder
                .encode_to_vec(MonoPcm(chunk), &mut out)
                .map_err(|e| err(&e))?;
        } else {
            encoder
                .encode_to_vec(InterleavedPcm(chunk), &mut out)
                .map_err(|e| err(&e))?;
        }
    }
    out.reserve(7200);
    encoder
        .flush_to_vec::<FlushGap>(&mut out)
        .map_err(|e| err(&e))?;
    // LAME wrote an empty frame first; fill in the header now that the totals are known
    let mut tag = Vec::with_capacity(encoder.lame_tag_size().max(1));
    if encoder.lame_tag_encode_to_vec(&mut tag).is_some() && tag.len() <= out.len() {
        out[..tag.len()].copy_from_slice(&tag);
    }
    Ok(out)
}

/// The file as a constant-bitrate MP3.
pub fn convert_to_mp3(path: &Path, kbps: u32) -> Result<Vec<u8>, String> {
    let pcm = to_stereo_or_mono(decode(path)?);
    encode_mp3(&pcm, kbps)
}

/// The part of the audio from `from` seconds to `to` seconds (the end when None), or None when that is all of it, or
/// nothing (nothing to cut, or a range that is empty).
pub fn trim_pcm(pcm: &Pcm, from: f64, to: Option<f64>) -> Option<Pcm> {
    let frames = pcm.frames();
    let rate = pcm.rate as f64;
    let start = if from.is_finite() && from > 0.0 {
        (from * rate).round() as usize
    } else {
        0
    };
    let end = match to {
        Some(t) if t.is_finite() && t > 0.0 => ((t * rate).floor() as usize).min(frames),
        _ => frames,
    };
    if start >= end || (start == 0 && end == frames) {
        return None;
    }
    Some(Pcm {
        rate: pcm.rate,
        channels: pcm.channels,
        samples: pcm.samples[start * pcm.channels..end * pcm.channels].to_vec(),
    })
}

/// The file cut to the part from `from` to `to` seconds as a constant-bitrate MP3, with the length it now has; None when
/// there is nothing to cut.
pub fn trim_to_mp3(
    path: &Path,
    from: f64,
    to: Option<f64>,
    kbps: u32,
) -> Result<Option<(Vec<u8>, f64)>, String> {
    let pcm = to_stereo_or_mono(decode(path)?);
    let Some(cut) = trim_pcm(&pcm, from, to) else {
        return Ok(None);
    };
    let length = cut.frames() as f64 / cut.rate as f64;
    Ok(Some((encode_mp3(&cut, kbps)?, length)))
}

// ---------------------------------------------------------------- AAC

/// AAC-LC encoder (FDK), producing raw access units for an MP4 track.
pub struct AacEncoder {
    handle: fdk_aac_sys::HANDLE_AACENCODER,
    pub channels: usize,
    pub rate: u32,
    /// Priming samples the encoder adds at the start (to skip with an edit list)
    pub delay: u32,
    /// AudioSpecificConfig for the MP4 sample description
    pub config: Vec<u8>,
    max_out: usize,
}

unsafe impl Send for AacEncoder {}

impl AacEncoder {
    pub fn new(rate: u32, channels: usize, bitrate: u32) -> Result<AacEncoder, String> {
        use fdk_aac_sys as sys;
        let mut handle: sys::HANDLE_AACENCODER = std::ptr::null_mut();
        let check = |r: sys::AACENC_ERROR, what: &str| {
            if r == sys::AACENC_ERROR_AACENC_OK {
                Ok(())
            } else {
                Err(format!("AAC encoder: {} failed ({})", what, r))
            }
        };
        unsafe {
            check(sys::aacEncOpen(&mut handle, 0, channels as u32), "open")?;
            check(
                sys::aacEncoder_SetParam(
                    handle,
                    sys::AACENC_PARAM_AACENC_AOT,
                    sys::AUDIO_OBJECT_TYPE_AOT_AAC_LC as u32,
                ),
                "AOT",
            )?;
            check(
                sys::aacEncoder_SetParam(handle, sys::AACENC_PARAM_AACENC_SAMPLERATE, rate),
                "sample rate",
            )?;
            check(
                sys::aacEncoder_SetParam(
                    handle,
                    sys::AACENC_PARAM_AACENC_CHANNELMODE,
                    channels as u32,
                ),
                "channel mode",
            )?;
            check(
                sys::aacEncoder_SetParam(handle, sys::AACENC_PARAM_AACENC_CHANNELORDER, 1),
                "channel order",
            )?;
            check(
                sys::aacEncoder_SetParam(handle, sys::AACENC_PARAM_AACENC_BITRATEMODE, 0),
                "bitrate mode",
            )?;
            check(
                sys::aacEncoder_SetParam(handle, sys::AACENC_PARAM_AACENC_BITRATE, bitrate),
                "bitrate",
            )?;
            check(
                sys::aacEncoder_SetParam(handle, sys::AACENC_PARAM_AACENC_TRANSMUX, 0),
                "transport",
            )?;
            check(
                sys::aacEncoder_SetParam(handle, sys::AACENC_PARAM_AACENC_AFTERBURNER, 1),
                "afterburner",
            )?;
            check(
                sys::aacEncEncode(
                    handle,
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null_mut(),
                ),
                "init",
            )?;
            let mut info: sys::AACENC_InfoStruct = std::mem::zeroed();
            check(sys::aacEncInfo(handle, &mut info), "info")?;
            Ok(AacEncoder {
                handle,
                channels,
                rate,
                delay: info.nDelay,
                config: info.confBuf[..info.confSize as usize].to_vec(),
                max_out: (info.maxOutBufBytes as usize).max(8192),
            })
        }
    }

    /// Feed interleaved 16-bit samples (None flushes); returns the access units produced.
    fn feed(&mut self, input: Option<&[i16]>) -> Result<Vec<Vec<u8>>, String> {
        use fdk_aac_sys as sys;
        let mut units = Vec::new();
        let mut offset = 0usize;
        loop {
            let remaining: &[i16] = match input {
                Some(data) => &data[offset..],
                None => &[],
            };
            if input.is_some() && remaining.is_empty() {
                break;
            }
            let mut out = vec![0u8; self.max_out];
            let mut in_ptr = remaining.as_ptr() as *mut std::ffi::c_void;
            let mut in_id: i32 = sys::AACENC_BufferIdentifier_IN_AUDIO_DATA as i32;
            let mut in_size: i32 = (remaining.len() * 2) as i32;
            let mut in_el: i32 = 2;
            let in_desc = sys::AACENC_BufDesc {
                numBufs: 1,
                bufs: &mut in_ptr,
                bufferIdentifiers: &mut in_id,
                bufSizes: &mut in_size,
                bufElSizes: &mut in_el,
            };
            let mut out_ptr = out.as_mut_ptr() as *mut std::ffi::c_void;
            let mut out_id: i32 = sys::AACENC_BufferIdentifier_OUT_BITSTREAM_DATA as i32;
            let mut out_size: i32 = out.len() as i32;
            let mut out_el: i32 = 1;
            let out_desc = sys::AACENC_BufDesc {
                numBufs: 1,
                bufs: &mut out_ptr,
                bufferIdentifiers: &mut out_id,
                bufSizes: &mut out_size,
                bufElSizes: &mut out_el,
            };
            let in_args = sys::AACENC_InArgs {
                numInSamples: if input.is_some() {
                    remaining.len() as i32
                } else {
                    -1
                },
                numAncBytes: 0,
            };
            let mut out_args: sys::AACENC_OutArgs = unsafe { std::mem::zeroed() };
            let r = unsafe {
                sys::aacEncEncode(self.handle, &in_desc, &out_desc, &in_args, &mut out_args)
            };
            if r == sys::AACENC_ERROR_AACENC_ENCODE_EOF {
                break;
            }
            if r != sys::AACENC_ERROR_AACENC_OK {
                return Err(format!("AAC encoding failed ({})", r));
            }
            if out_args.numOutBytes > 0 {
                out.truncate(out_args.numOutBytes as usize);
                units.push(out);
            }
            offset += out_args.numInSamples as usize;
            if input.is_some() && out_args.numInSamples == 0 && out_args.numOutBytes == 0 {
                break;
            }
            if input.is_none() && out_args.numOutBytes == 0 {
                break;
            }
        }
        Ok(units)
    }

    /// Encode a whole signal: interleaved f32 samples in [-1, 1] -> AAC access units (1024 samples each).
    pub fn encode_all(&mut self, samples: &[f32]) -> Result<Vec<Vec<u8>>, String> {
        let pcm16: Vec<i16> = samples
            .iter()
            .map(|s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i16)
            .collect();
        let mut units = Vec::new();
        for chunk in pcm16.chunks(1024 * self.channels * 16) {
            units.extend(self.feed(Some(chunk))?);
        }
        units.extend(self.feed(None)?);
        Ok(units)
    }
}

impl Drop for AacEncoder {
    fn drop(&mut self) {
        unsafe {
            fdk_aac_sys::aacEncClose(&mut self.handle);
        }
    }
}

// ---------------------------------------------------------------- lengths, as ffprobe reported them

/// Seconds as ffprobe printed them: whole microseconds, shown with six decimals.
fn microseconds(num: u128, den: u128) -> f64 {
    if den == 0 {
        return 0.0;
    }
    let us = (num * 1_000_000 + den / 2) / den;
    format!("{}.{:06}", us / 1_000_000, us % 1_000_000)
        .parse()
        .unwrap_or(0.0)
}

const MP3_BITRATES: [[u32; 15]; 2] = [
    [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
    ],
    [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
];

struct Mp3Header {
    mpeg1: bool,
    rate: u32,
    kbps: u32,
    mono: bool,
    samples_per_frame: u32,
}

fn parse_mp3_header(h: u32) -> Option<Mp3Header> {
    if h >> 21 != 0x7FF {
        return None;
    }
    let version = (h >> 19) & 3; // 3 = MPEG-1, 2 = MPEG-2, 0 = MPEG-2.5
    let layer = (h >> 17) & 3; // 1 = layer III
    let br = ((h >> 12) & 15) as usize;
    let sr = (h >> 10) & 3;
    if version == 1 || layer != 1 || br == 0 || br == 15 || sr == 3 {
        return None;
    }
    let base = [44100, 48000, 32000][sr as usize];
    let rate = match version {
        3 => base,
        2 => base / 2,
        _ => base / 4,
    };
    let mpeg1 = version == 3;
    Some(Mp3Header {
        mpeg1,
        rate,
        kbps: MP3_BITRATES[if mpeg1 { 0 } else { 1 }][br],
        mono: (h >> 6) & 3 == 3,
        samples_per_frame: if mpeg1 { 1152 } else { 576 },
    })
}

/// Length of an MP3 as FFmpeg computes it: from the Xing/Info (or VBRI) frame count, minus the LAME tag's encoder
/// delay and padding; without a frame count, from the file size and bit rate.
fn mp3_duration(d: &[u8]) -> Option<f64> {
    let mut start = 0usize;
    while d.len() >= start + 10 && &d[start..start + 3] == b"ID3" {
        let size = ((d[start + 6] as usize & 0x7F) << 21)
            | ((d[start + 7] as usize & 0x7F) << 14)
            | ((d[start + 8] as usize & 0x7F) << 7)
            | (d[start + 9] as usize & 0x7F);
        start += 10 + size + if d[start + 5] & 0x10 != 0 { 10 } else { 0 };
    }
    let data_offset = start;
    // First frame header (allow some junk before it)
    let mut at = start;
    let header = loop {
        if at + 4 > d.len() || at > start + 64 * 1024 {
            return None;
        }
        let h = u32::from_be_bytes(d[at..at + 4].try_into().unwrap());
        if let Some(hdr) = parse_mp3_header(h) {
            break hdr;
        }
        at += 1;
    };
    let side = match (header.mpeg1, header.mono) {
        (true, false) => 32,
        (true, true) => 17,
        (false, false) => 17,
        (false, true) => 9,
    };
    let rd = |p: usize| {
        d.get(p..p + 4)
            .map(|b| u32::from_be_bytes(b.try_into().unwrap()))
    };
    let xing = at + 4 + side;
    let tag = d.get(xing..xing + 4);
    if tag == Some(b"Xing") || tag == Some(b"Info") {
        let flags = rd(xing + 4)?;
        let mut p = xing + 8;
        let mut frames = None;
        if flags & 1 != 0 {
            frames = rd(p);
            p += 4;
        }
        if flags & 2 != 0 {
            p += 4;
        }
        if flags & 4 != 0 {
            p += 100;
        }
        if flags & 8 != 0 {
            p += 4;
        }
        if let Some(frames) = frames.filter(|f| *f > 0) {
            let mut samples = frames as u128 * header.samples_per_frame as u128;
            // LAME / FFmpeg tag: 12-bit encoder delay and padding
            let encoder = d.get(p..p + 4).unwrap_or(&[]);
            if encoder == b"LAME" || encoder == b"Lavf" || encoder == b"Lavc" || encoder == b"L3.9"
            {
                if let Some(b) = d.get(p + 21..p + 24) {
                    let v = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
                    let (delay, padding) = ((v >> 12) as u128, (v & 0xFFF) as u128);
                    samples = samples.saturating_sub(delay + padding);
                }
            }
            return Some(microseconds(samples, header.rate as u128));
        }
    }
    // VBRI header (Fraunhofer), always 32 bytes after the frame header
    if d.get(at + 36..at + 40) == Some(b"VBRI") {
        if let Some(frames) = rd(at + 36 + 14).filter(|f| *f > 0) {
            return Some(microseconds(
                frames as u128 * header.samples_per_frame as u128,
                header.rate as u128,
            ));
        }
    }
    // Constant bit rate: estimate from the size
    let bytes = d.len().saturating_sub(data_offset) as u128;
    Some(microseconds(bytes * 8, header.kbps as u128 * 1000))
}

fn looks_like_mp3(d: &[u8]) -> bool {
    if d.starts_with(b"ID3") {
        return true;
    }
    d.len() >= 4 && parse_mp3_header(u32::from_be_bytes(d[..4].try_into().unwrap())).is_some()
}

/// Length of an audio or video file in seconds as ffprobe reported it; 0.0 if it can't be read.
pub fn probe_duration(path: &Path) -> f64 {
    let Ok(data) = std::fs::read(path) else {
        return 0.0;
    };
    let seconds = if data.get(4..8) == Some(b"ftyp") || data.get(4..8) == Some(b"moov") {
        mp4::read_movie(path).ok().map(|m| {
            let s = mp4::duration_seconds(&m);
            microseconds((s * 1e9).round() as u128, 1_000_000_000)
        })
    } else if looks_like_mp3(&data) {
        mp3_duration(&data)
    } else {
        None
    };
    match seconds {
        Some(s) if s > 0.0 => s,
        _ => symphonia_duration(path).unwrap_or(0.0),
    }
}

fn symphonia_duration(path: &Path) -> Option<f64> {
    let format = open(path).ok()?;
    let track = format.default_track(TrackType::Audio)?;
    let frames = track.num_frames?;
    let rate = track.codec_params.as_ref()?.audio()?.sample_rate?;
    Some(microseconds(frames as u128, rate as u128))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trimming_cuts_the_start_and_or_the_end() {
        let pcm = Pcm {
            rate: 1000,
            channels: 2,
            samples: (0..10_000).map(|n| n as f32).collect(), // 5 s of stereo
        };
        let cut = trim_pcm(&pcm, 0.0, Some(2.0)).unwrap();
        assert_eq!((cut.rate, cut.channels, cut.frames()), (1000, 2, 2000));
        assert_eq!(cut.samples[3999], 3999.0);
        let cut = trim_pcm(&pcm, 1.0, None).unwrap();
        assert_eq!(cut.frames(), 4000);
        assert_eq!(cut.samples[0], 2000.0); // frame 1000, left channel
        let cut = trim_pcm(&pcm, 1.0, Some(3.0)).unwrap();
        assert_eq!(cut.frames(), 2000);
        assert_eq!((cut.samples[0], cut.samples[3999]), (2000.0, 5999.0));
        // nothing to cut, or nothing left
        assert!(trim_pcm(&pcm, 0.0, Some(5.0)).is_none());
        assert!(trim_pcm(&pcm, 0.0, Some(9.0)).is_none());
        assert!(trim_pcm(&pcm, 0.0, None).is_none());
        assert!(trim_pcm(&pcm, 0.0, Some(0.0)).is_none());
        assert!(trim_pcm(&pcm, 0.0, Some(f64::NAN)).is_none());
        assert!(trim_pcm(&pcm, 4.0, Some(3.0)).is_none());
        assert!(trim_pcm(&pcm, 6.0, None).is_none());
    }

    #[test]
    fn resampling_keeps_a_tone_and_its_length() {
        let tone = |rate: u32, hz: f32, seconds: f32| Pcm {
            rate,
            channels: 1,
            samples: (0..(rate as f32 * seconds) as usize)
                .map(|n| (2.0 * std::f32::consts::PI * hz * n as f32 / rate as f32).sin() * 0.5)
                .collect(),
        };
        for (from, to) in [(48_000u32, 44_100u32), (22_050, 44_100), (44_100, 16_000)] {
            let out = resample(&tone(from, 1000.0, 2.0), to);
            assert_eq!(out.rate, to);
            assert!((out.frames() as f32 / to as f32 - 2.0).abs() < 0.001);
            let ideal = tone(to, 1000.0, 2.0);
            let err = (4000..out.frames() - 4000)
                .map(|i| (out.samples[i] - ideal.samples[i]).abs())
                .fold(0.0f32, f32::max);
            assert!(err < 0.01, "{} -> {}: max error {}", from, to, err);
        }
    }
}
