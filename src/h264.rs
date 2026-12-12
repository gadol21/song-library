//! Karaoke videos imported as they are: reading an MP4's H.264 pictures (OpenH264's decoder) and fitting them onto the
//! 1920x1080 canvas the exported video is encoded at.
//!
//! Only MP4 files with H.264 video are understood (and AAC or MP3 audio, which `audio::decode` reads). That is what
//! YouTube serves as `avc1` and what nearly every karaoke video file is.

use std::fs::File;
use std::path::Path;

use crate::mp4::{self, Sample, Track};

/// What the app needs to know about an imported video
#[derive(Clone, Debug)]
pub struct VideoFile {
    pub width: u32,
    pub height: u32,
    /// Pictures per second (the average over the file)
    pub fps: f64,
    /// Seconds, the longest track
    pub duration: f64,
    pub has_audio: bool,
}

/// Check that a file is an MP4 with H.264 video we can read, and describe it. The error is a Hebrew message for the user.
pub fn probe(path: &Path) -> Result<VideoFile, String> {
    let movie = mp4::read_movie(path).map_err(|_| "הקובץ אינו קובץ MP4 תקין".to_string())?;
    let video = movie
        .tracks
        .iter()
        .find(|t| t.is_video())
        .ok_or("בקובץ אין וידאו")?;
    if video.avc_config().is_none() {
        let codec = String::from_utf8_lossy(&video.codec()).trim().to_string();
        return Err(format!(
            "הווידאו מקודד ב-{} ואפשר לייבא רק וידאו MP4 בקידוד H.264",
            codec
        ));
    }
    if video.samples.is_empty() {
        return Err("בקובץ אין תמונות וידאו".into());
    }
    let audio = movie.tracks.iter().find(|t| t.is_audio());
    if let Some(a) = audio {
        let codec = a.codec();
        if &codec != b"mp4a" {
            return Err(format!(
                "השמע מקודד ב-{} ואפשר לייבא רק שמע AAC או MP3",
                String::from_utf8_lossy(&codec).trim()
            ));
        }
    }
    let duration = mp4::duration_seconds(&movie);
    let video_secs = video.media_duration() as f64 / video.timescale.max(1) as f64;
    let fps = if video_secs > 0.0 {
        video.samples.len() as f64 / video_secs
    } else {
        25.0
    };
    Ok(VideoFile {
        width: video.width,
        height: video.height,
        fps,
        duration,
        has_audio: audio.is_some(),
    })
}

/// How the picture's numbers stand for colours, as the video says (or as players take it when it says nothing)
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    /// BT.709 (HD video) instead of BT.601
    pub bt709: bool,
    /// The full 0-255 range instead of 16-235
    pub full_range: bool,
}

/// One decoded picture: planar 4:2:0 with no padding.
pub struct SourceFrame {
    pub color: Color,
    pub width: usize,
    pub height: usize,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
    /// When the picture is shown, in seconds from the first one
    pub time: f64,
}

/// Decodes a video's pictures one by one, in the order they are shown.
pub struct FrameReader {
    file: File,
    samples: Vec<Sample>,
    next_sample: usize,
    nal_length_size: usize,
    decoder: openh264::decoder::Decoder,
    /// Presentation times of all pictures, ascending: the n-th picture that comes out is shown at the n-th time
    times: Vec<f64>,
    produced: usize,
    pending: std::collections::VecDeque<SourceFrame>,
    flushed: bool,
    started: bool,
    config: Vec<u8>,
    color: Color,
}

/// Exp-Golomb reader over an SPS (emulation-prevention bytes already removed)
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.pos / 8)?;
        let bit = (byte >> (7 - self.pos % 8)) & 1;
        self.pos += 1;
        Some(bit as u32)
    }
    fn bits(&mut self, n: usize) -> Option<u32> {
        let mut v = 0;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Some(v)
    }
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1u32 << zeros) - 1 + self.bits(zeros)?)
    }
    fn se(&mut self) -> Option<i32> {
        let v = self.ue()?;
        Some(if v % 2 == 1 {
            (v / 2 + 1) as i32
        } else {
            -((v / 2) as i32)
        })
    }
}

/// The colour description in an SPS's VUI: (matrix_coefficients, full range), each None when the stream does not say.
fn sps_colour(sps: &[u8]) -> (Option<u8>, Option<bool>) {
    parse_sps_colour(sps).unwrap_or((None, None))
}

fn parse_sps_colour(sps: &[u8]) -> Option<(Option<u8>, Option<bool>)> {
    // Drop the NAL header and the emulation-prevention bytes (00 00 03 -> 00 00)
    let mut rbsp = Vec::with_capacity(sps.len());
    let mut zeros = 0;
    for &b in sps.get(1..)? {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        rbsp.push(b);
    }
    let mut r = Bits {
        data: &rbsp,
        pos: 0,
    };
    let profile = r.bits(8)?;
    r.bits(16)?; // constraint flags, level
    r.ue()?; // sps id
    if [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135].contains(&profile) {
        let chroma_format = r.ue()?;
        if chroma_format == 3 {
            r.bit()?;
        }
        r.ue()?;
        r.ue()?;
        r.bit()?;
        if r.bit()? == 1 {
            for i in 0..(if chroma_format != 3 { 8 } else { 12 }) {
                if r.bit()? == 1 {
                    let size = if i < 6 { 16 } else { 64 };
                    let (mut last, mut next) = (8i32, 8i32);
                    for _ in 0..size {
                        if next != 0 {
                            next = (last + r.se()? + 256) % 256;
                        }
                        last = if next == 0 { last } else { next };
                    }
                }
            }
        }
    }
    r.ue()?; // log2_max_frame_num
    match r.ue()? {
        0 => {
            r.ue()?;
        }
        1 => {
            r.bit()?;
            r.se()?;
            r.se()?;
            for _ in 0..r.ue()? {
                r.se()?;
            }
        }
        _ => {}
    }
    r.ue()?; // max_num_ref_frames
    r.bit()?;
    r.ue()?;
    r.ue()?;
    if r.bit()? == 0 {
        r.bit()?; // mb_adaptive_frame_field
    }
    r.bit()?; // direct_8x8_inference
    if r.bit()? == 1 {
        for _ in 0..4 {
            r.ue()?;
        }
    }
    if r.bit()? == 0 {
        return Some((None, None)); // no VUI
    }
    if r.bit()? == 1 && r.bits(8)? == 255 {
        r.bits(32)?; // sample aspect ratio
    }
    if r.bit()? == 1 {
        r.bit()?; // overscan
    }
    if r.bit()? == 0 {
        return Some((None, None)); // no video signal description
    }
    r.bits(3)?; // video format
    let full_range = r.bit()? == 1;
    let matrix = if r.bit()? == 1 {
        r.bits(8)?;
        r.bits(8)?;
        Some(r.bits(8)? as u8)
    } else {
        None
    };
    Some((matrix, Some(full_range)))
}

/// The colours of a stream: what its SPS says, else the usual assumption that HD is BT.709 and SD is BT.601 (as players do).
fn colour_of(config: &mp4::AvcConfig, height: usize) -> Color {
    let (matrix, full_range) = config
        .sps
        .first()
        .map(|s| sps_colour(s))
        .unwrap_or((None, None));
    let bt709 = match matrix {
        Some(1) => true,
        Some(5..=7) => false,
        _ => height >= 720,
    };
    Color {
        bt709,
        full_range: full_range.unwrap_or(false),
    }
}

fn start_code_nals(config: &mp4::AvcConfig) -> Vec<u8> {
    let mut out = Vec::new();
    for nal in config.sps.iter().chain(&config.pps) {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nal);
    }
    out
}

/// Samples hold length-prefixed NAL units; the decoder wants start codes.
fn to_annex_b(sample: &[u8], length_size: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(sample.len() + 16);
    let mut at = 0;
    while at + length_size <= sample.len() {
        let len = sample[at..at + length_size]
            .iter()
            .fold(0usize, |n, b| (n << 8) | *b as usize);
        at += length_size;
        let nal = sample.get(at..at + len)?;
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nal);
        at += len;
    }
    Some(out)
}

fn copy_plane(src: &[u8], stride: usize, width: usize, height: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(width * height);
    for row in 0..height {
        out.extend_from_slice(&src[row * stride..row * stride + width]);
    }
    out
}

impl FrameReader {
    pub fn open(path: &Path) -> Result<FrameReader, String> {
        Self::open_at(path, None)
    }

    fn open_at(path: &Path, seek_to: Option<f64>) -> Result<FrameReader, String> {
        let movie = mp4::read_movie(path).map_err(|e| e.to_string())?;
        let track: &Track = movie
            .tracks
            .iter()
            .find(|t| t.is_video())
            .ok_or("בקובץ אין וידאו")?;
        let config = track.avc_config().ok_or("הווידאו אינו H.264")?;
        let scale = track.timescale.max(1) as f64;
        // Decode times accumulate the sample durations; the shown time adds each sample's composition offset
        let mut decode = 0i64;
        let mut raw_times: Vec<f64> = Vec::with_capacity(track.samples.len());
        for s in &track.samples {
            raw_times.push((decode + s.cts as i64) as f64 / scale);
            decode += s.duration as i64;
        }
        let first = raw_times
            .iter()
            .copied()
            .min_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
            .unwrap_or(0.0);
        for t in raw_times.iter_mut() {
            *t -= first;
        }
        // When seeking to a target time for a single poster frame, jump to the last sync sample at or before `at`
        // if the track has an explicit keyframe index (not every sample marked sync).
        let start = match seek_to {
            Some(at) if at > 0.0 && track.samples.iter().any(|s| !s.sync) => track
                .samples
                .iter()
                .enumerate()
                .rev()
                .find(|(i, s)| s.sync && raw_times[*i] <= at)
                .map(|(i, _)| i)
                .unwrap_or(0),
            _ => 0,
        };
        let mut times: Vec<f64> = raw_times[start..].to_vec();
        times.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let decoder_config = openh264::decoder::DecoderConfig::new()
            .flush_after_decode(openh264::decoder::Flush::NoFlush);
        let decoder = openh264::decoder::Decoder::with_api_config(
            openh264::OpenH264API::from_source(),
            decoder_config,
        )
        .map_err(|e| e.to_string())?;
        Ok(FrameReader {
            file: File::open(path).map_err(|e| e.to_string())?,
            samples: track.samples.clone(),
            next_sample: start,
            nal_length_size: config.nal_length_size,
            decoder,
            times,
            produced: 0,
            pending: Default::default(),
            flushed: false,
            started: false,
            config: start_code_nals(&config),
            color: colour_of(&config, track.height as usize),
        })
    }

    /// Number of pictures in the file
    pub fn frame_count(&self) -> usize {
        self.times.len()
    }

    /// The time the next picture that comes out of the decoder is shown at
    fn next_time(&mut self) -> f64 {
        let time = self
            .times
            .get(self.produced)
            .copied()
            .unwrap_or_else(|| self.times.last().copied().unwrap_or(0.0));
        self.produced += 1;
        time
    }

    /// The next picture, or None after the last.
    pub fn next_frame(&mut self) -> Result<Option<SourceFrame>, String> {
        loop {
            if let Some(f) = self.pending.pop_front() {
                return Ok(Some(f));
            }
            if self.flushed {
                return Ok(None);
            }
            if self.next_sample >= self.samples.len() {
                // All samples are in: the decoder still holds the pictures it is reordering
                self.flushed = true;
                let frames: Vec<SourceFrame> = self
                    .decoder
                    .flush_remaining()
                    .map_err(|e| e.to_string())?
                    .iter()
                    .map(|d| to_frame(d, self.color))
                    .collect();
                for mut f in frames {
                    f.time = self.next_time();
                    self.pending.push_back(f);
                }
                continue;
            }
            let sample = self.samples[self.next_sample].clone();
            self.next_sample += 1;
            let data = mp4::read_sample(&mut self.file, &sample).map_err(|e| e.to_string())?;
            let Some(mut packet) = to_annex_b(&data, self.nal_length_size) else {
                continue;
            };
            if !self.started {
                // The parameter sets come from the sample entry; send them before the first picture
                self.started = true;
                let mut with_config = self.config.clone();
                with_config.append(&mut packet);
                packet = with_config;
            }
            // A damaged picture is skipped; the next keyframe repairs the picture
            let frame = match self.decoder.decode(&packet) {
                Ok(Some(d)) => Some(to_frame(&d, self.color)),
                _ => None,
            };
            if let Some(mut frame) = frame {
                frame.time = self.next_time();
                self.pending.push_back(frame);
            }
        }
    }
}

fn to_frame(d: &openh264::decoder::DecodedYUV, color: Color) -> SourceFrame {
    use openh264::formats::YUVSource;
    let (w, h) = d.dimensions();
    let (ys, us, _) = d.strides();
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    SourceFrame {
        color,
        width: w,
        height: h,
        y: copy_plane(d.y(), ys, w, h),
        u: copy_plane(d.u(), us, cw, ch),
        v: copy_plane(d.v(), us, cw, ch),
        time: 0.0,
    }
}

// ---------------------------------------------------------------- fitting a picture onto the output canvas

/// Where the picture goes on the canvas (even numbers, so the chroma planes line up): x, y, width, height
fn placement(
    src_w: usize,
    src_h: usize,
    out_w: usize,
    out_h: usize,
) -> (usize, usize, usize, usize) {
    let scale = (out_w as f64 / src_w as f64).min(out_h as f64 / src_h as f64);
    let even = |v: f64| ((v.round() as usize).max(2)) & !1;
    let (w, h) = (
        even(src_w as f64 * scale).min(out_w),
        even(src_h as f64 * scale).min(out_h),
    );
    (((out_w - w) / 2) & !1, ((out_h - h) / 2) & !1, w, h)
}

/// Bilinear resampling of one plane into a rectangle of the destination plane.
fn resample_plane(
    src: &[u8],
    sw: usize,
    sh: usize,
    dst: &mut [u8],
    stride: usize,
    (x0, y0, dw, dh): (usize, usize, usize, usize),
) {
    if sw == dw && sh == dh {
        for row in 0..dh {
            dst[(y0 + row) * stride + x0..(y0 + row) * stride + x0 + dw]
                .copy_from_slice(&src[row * sw..row * sw + sw]);
        }
        return;
    }
    // Sample positions at pixel centres, in 16.16 fixed point
    let step_x = ((sw as u64) << 16) / dw as u64;
    let step_y = ((sh as u64) << 16) / dh as u64;
    let xs: Vec<(usize, usize, u32)> = (0..dw)
        .map(|x| {
            let pos = (x as i64 * step_x as i64 + (step_x as i64 >> 1) - 0x8000)
                .clamp(0, ((sw as i64 - 1) << 16).max(0));
            let i = (pos >> 16) as usize;
            (i, (i + 1).min(sw - 1), (pos & 0xFFFF) as u32)
        })
        .collect();
    for row in 0..dh {
        let pos = (row as i64 * step_y as i64 + (step_y as i64 >> 1) - 0x8000)
            .clamp(0, ((sh as i64 - 1) << 16).max(0));
        let j = (pos >> 16) as usize;
        let j1 = (j + 1).min(sh - 1);
        let fy = (pos & 0xFFFF) as u32;
        let (r0, r1) = (&src[j * sw..j * sw + sw], &src[j1 * sw..j1 * sw + sw]);
        let out = &mut dst[(y0 + row) * stride + x0..(y0 + row) * stride + x0 + dw];
        for (x, o) in out.iter_mut().enumerate() {
            let (i, i1, fx) = xs[x];
            let top = r0[i] as u32 * (65536 - fx) + r0[i1] as u32 * fx;
            let bottom = r1[i] as u32 * (65536 - fx) + r1[i1] as u32 * fx;
            let v = ((top as u64 * (65536 - fy) as u64 + bottom as u64 * fy as u64) >> 32) as u32;
            *o = v.min(255) as u8;
        }
    }
}

/// BT.709 picture values re-expressed in BT.601, the colour matrix the exported video says it uses (see `VuiConfig::bt601`).
/// Returns the coefficients of (Y' - Y, U', V') on (U - 128, V - 128), for limited-range video.
fn matrix_709_to_601() -> [[f64; 2]; 3] {
    let (kr7, kb7) = (0.2126, 0.0722);
    let (kr6, kb6) = (0.299, 0.114);
    let (kg7, kg6) = (1.0 - kr7 - kb7, 1.0 - kr6 - kb6);
    // normalised: y in 0..1, u and v in -0.5..0.5. Decode as 709 (R = y + 2(1-kr)v, B = y + 2(1-kb)u), encode as 601.
    let coef = |u: f64, v: f64| {
        let (r, b) = (2.0 * (1.0 - kr7) * v, 2.0 * (1.0 - kb7) * u); // R - y, B - y
        let g = -(kr7 * r + kb7 * b) / kg7; // G - y
        let y2 = kr6 * r + kg6 * g + kb6 * b; // y' - y
        let u2 = (b - y2) / (2.0 * (1.0 - kb6));
        let v2 = (r - y2) / (2.0 * (1.0 - kr6));
        (y2, u2, v2)
    };
    let (yu, uu, vu) = coef(1.0, 0.0);
    let (yv, uv, vv) = coef(0.0, 1.0);
    // The planes are scaled differently (219 steps of luma, 224 of chroma); the matrix is linear so only the ratio matters
    let k = 224.0 / 219.0;
    [[yu * k, yv * k], [uu, uv], [vu, vv]]
}

/// Draw a decoded picture on a `out_w` x `out_h` canvas of planar 4:2:0 (black around it when the shapes differ).
/// BT.709 pictures (HD video, unless it says otherwise) are converted to the BT.601 the movie is tagged with.
pub fn fit_to_canvas(frame: &SourceFrame, out_w: usize, out_h: usize) -> Vec<u8> {
    let (x0, y0, dw, dh) = placement(frame.width, frame.height, out_w, out_h);
    let mut out = vec![0u8; out_w * out_h * 3 / 2];
    let (y_len, c_len) = (out_w * out_h, out_w * out_h / 4);
    out[..y_len].fill(16);
    out[y_len..].fill(128);
    {
        let (y_plane, rest) = out.split_at_mut(y_len);
        let (u_plane, v_plane) = rest.split_at_mut(c_len);
        let (cw, ch) = (frame.width.div_ceil(2), frame.height.div_ceil(2));
        resample_plane(
            &frame.y,
            frame.width,
            frame.height,
            y_plane,
            out_w,
            (x0, y0, dw, dh),
        );
        resample_plane(
            &frame.u,
            cw,
            ch,
            u_plane,
            out_w / 2,
            (x0 / 2, y0 / 2, dw / 2, dh / 2),
        );
        resample_plane(
            &frame.v,
            cw,
            ch,
            v_plane,
            out_w / 2,
            (x0 / 2, y0 / 2, dw / 2, dh / 2),
        );
        if frame.color.full_range {
            // 0-255 values squeezed into the 16-235 / 16-240 range the movie uses
            let (luma, chroma): (Vec<u8>, Vec<u8>) = (
                (0..256)
                    .map(|v| (16.0 + v as f64 * 219.0 / 255.0).round() as u8)
                    .collect(),
                (0..256)
                    .map(|v| {
                        (128.0 + (v as f64 - 128.0) * 224.0 / 255.0)
                            .round()
                            .clamp(0.0, 255.0) as u8
                    })
                    .collect(),
            );
            for row in y0..y0 + dh {
                for p in &mut y_plane[row * out_w + x0..row * out_w + x0 + dw] {
                    *p = luma[*p as usize];
                }
            }
            for row in y0 / 2..(y0 + dh) / 2 {
                for p in u_plane[row * (out_w / 2) + x0 / 2..row * (out_w / 2) + (x0 + dw) / 2]
                    .iter_mut()
                    .chain(
                        v_plane[row * (out_w / 2) + x0 / 2..row * (out_w / 2) + (x0 + dw) / 2]
                            .iter_mut(),
                    )
                {
                    *p = chroma[*p as usize];
                }
            }
        }
        if frame.color.bt709 {
            let m = matrix_709_to_601();
            let fixed = |c: f64| (c * 65536.0).round() as i32;
            let [[ayu, ayv], [auu, auv], [avu, avv]] = [
                [fixed(m[0][0]), fixed(m[0][1])],
                [fixed(m[1][0]), fixed(m[1][1])],
                [fixed(m[2][0]), fixed(m[2][1])],
            ];
            let clamp = |v: i32| v.clamp(0, 255) as u8;
            // Luma first, with the chroma it is going to be changed by (the original values, so before the chroma is converted)
            for row in y0..y0 + dh {
                for col in x0..x0 + dw {
                    let ci = (row / 2) * (out_w / 2) + col / 2;
                    let (u, v) = (u_plane[ci] as i32 - 128, v_plane[ci] as i32 - 128);
                    let y = y_plane[row * out_w + col] as i32;
                    y_plane[row * out_w + col] = clamp(y + ((ayu * u + ayv * v + 32768) >> 16));
                }
            }
            for row in y0 / 2..(y0 + dh) / 2 {
                for col in x0 / 2..(x0 + dw) / 2 {
                    let ci = row * (out_w / 2) + col;
                    let (u, v) = (u_plane[ci] as i32 - 128, v_plane[ci] as i32 - 128);
                    u_plane[ci] = clamp(128 + ((auu * u + auv * v + 32768) >> 16));
                    v_plane[ci] = clamp(128 + ((avu * u + avv * v + 32768) >> 16));
                }
            }
        }
    }
    out
}

/// A picture from the video as a PNG (the first one shown at or after `at` seconds), 960x540 with black bars when the shape
/// differs: the face of the video on a PowerPoint slide before and after it plays, and the thumbnail for video custom slides.
pub fn poster_png(path: &Path, at: f64) -> Result<Vec<u8>, String> {
    const W: usize = 960;
    const H: usize = 540;
    let pick_frame = |mut reader: FrameReader| -> Result<Option<SourceFrame>, String> {
        let mut chosen: Option<SourceFrame> = None;
        while let Some(frame) = reader.next_frame()? {
            let reached = frame.time >= at;
            chosen = Some(frame);
            if reached {
                break;
            }
        }
        Ok(chosen)
    };
    let chosen = match pick_frame(FrameReader::open_at(path, Some(at))?)? {
        Some(frame) => Some(frame),
        None => pick_frame(FrameReader::open(path)?)?,
    };
    let frame = chosen.ok_or("בסרטון אין תמונות")?;
    let yuv = fit_to_canvas(&frame, W, H);
    let (y_plane, rest) = yuv.split_at(W * H);
    let (u_plane, v_plane) = rest.split_at(W * H / 4);
    let mut rgb = Vec::with_capacity(W * H * 3);
    for row in 0..H {
        for col in 0..W {
            let y = 1.164 * (y_plane[row * W + col] as f64 - 16.0);
            let (u, v) = (
                u_plane[(row / 2) * (W / 2) + col / 2] as f64 - 128.0,
                v_plane[(row / 2) * (W / 2) + col / 2] as f64 - 128.0,
            );
            for c in [y + 1.596 * v, y - 0.392 * u - 0.813 * v, y + 2.017 * u] {
                rgb.push(c.round().clamp(0.0, 255.0) as u8);
            }
        }
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, W as u32, H as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
        writer.write_image_data(&rgb).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_picture_is_centred_and_keeps_its_shape() {
        assert_eq!(placement(1920, 1080, 1920, 1080), (0, 0, 1920, 1080));
        assert_eq!(placement(1280, 720, 1920, 1080), (0, 0, 1920, 1080));
        // 4:3 gets bars left and right
        assert_eq!(placement(640, 480, 1920, 1080), (240, 0, 1440, 1080));
        // a tall picture gets bars above and below
        assert_eq!(placement(1920, 800, 1920, 1080), (0, 140, 1920, 800));
    }

    #[test]
    fn bt709_colours_are_moved_to_bt601() {
        let m = matrix_709_to_601();
        // grey (no chroma) stays grey
        assert!(m.iter().all(|row| row.iter().all(|c| c.is_finite())));
        // Saturated red in 709 limited range is about (Y 63, U 102, V 240); in 601 the same colour is (Y 81, U 90, V 240)
        let (u, v) = (102.0 - 128.0, 240.0 - 128.0);
        let y2 = 63.0 + m[0][0] * u + m[0][1] * v;
        let u2 = 128.0 + m[1][0] * u + m[1][1] * v;
        let v2 = 128.0 + m[2][0] * u + m[2][1] * v;
        assert!((y2 - 81.0).abs() < 2.0, "{}", y2);
        assert!((u2 - 90.0).abs() < 2.0, "{}", u2);
        assert!((v2 - 240.0).abs() < 2.0, "{}", v2);
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    /// SPS of clips x264 made with different colour tags (from the avcC of each file)
    #[test]
    fn colour_description_is_read_from_the_sps() {
        // `-colorspace bt709 -color_range tv`
        assert_eq!(
            sps_colour(&hex(
                "67640028acd940780227e5c05a808080a0000003002000000641e30632c0"
            )),
            (Some(1), Some(false))
        );
        // `-colorspace smpte170m -color_range tv`
        assert_eq!(
            sps_colour(&hex(
                "67640028acd940780227e5c05a83030320000003002000000641e30632c0"
            )),
            (Some(6), Some(false))
        );
        // `-colorspace bt709 -color_range pc`
        assert_eq!(
            sps_colour(&hex(
                "6764001facd9405005bb016e04040280000003008000001e078c18cb"
            )),
            (Some(1), Some(true))
        );
        // no colour tags at all: it says nothing and the picture's height decides
        assert_eq!(
            sps_colour(&hex(
                "67640028acd940780227e5c044000003000400000300c83c60c658"
            )),
            (None, None)
        );
    }

    /// A clip made here: frames encoded by the movie's own encoder, written as an MP4, then probed and decoded again.
    #[test]
    fn a_written_clip_is_probed_and_decoded_back() {
        use crate::video::{VideoEncoder, OUTPUT_H, OUTPUT_W};
        let frame_count = 6usize;
        let mut encoder = VideoEncoder::new(frame_count as u32, false).unwrap();
        let mut samples = Vec::new();
        for n in 0..frame_count {
            // a grey picture that gets brighter, with a darker left half
            let mut yuv = vec![128u8; OUTPUT_W * OUTPUT_H * 3 / 2];
            let left = 40 + (n as u8) * 25;
            let right = left + 60;
            for row in 0..OUTPUT_H {
                let start = row * OUTPUT_W;
                yuv[start..start + OUTPUT_W / 2].fill(left);
                yuv[start + OUTPUT_W / 2..start + OUTPUT_W].fill(right);
            }
            let (data, sync) = encoder.encode(&yuv).unwrap();
            samples.push(mp4::OutSample {
                data,
                duration: 40,
                cts: 0,
                sync,
            });
        }
        let track = mp4::OutTrack {
            handler: *b"vide",
            timescale: 1000,
            sample_entry: mp4::avc1_entry(
                OUTPUT_W as u16,
                OUTPUT_H as u16,
                &encoder.sps,
                &encoder.pps,
            ),
            width: OUTPUT_W as u32,
            height: OUTPUT_H as u32,
            edits: Vec::new(),
            samples,
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.mp4");
        mp4::write_movie(&path, &[track]).unwrap();

        let info = probe(&path).unwrap();
        assert_eq!(
            (info.width, info.height, info.has_audio),
            (1920, 1080, false)
        );
        assert!(
            (info.duration - 0.24).abs() < 0.01 && (info.fps - 25.0).abs() < 0.01,
            "{:?}",
            info
        );

        let mut reader = FrameReader::open(&path).unwrap();
        assert_eq!(reader.frame_count(), frame_count);
        let mut times = Vec::new();
        let mut last = None;
        while let Some(frame) = reader.next_frame().unwrap() {
            assert_eq!((frame.width, frame.height), (1920, 1080));
            times.push(frame.time);
            last = Some(frame);
        }
        assert_eq!(times.len(), frame_count);
        assert!((times[5] - 0.20).abs() < 1e-9 && times.windows(2).all(|w| w[1] > w[0]));
        // the last picture: left half 40 + 5*25 = 165, right half 225
        let frame = last.unwrap();
        assert!(
            (frame.y[100 * 1920 + 400] as i32 - 165).abs() <= 3
                && (frame.y[100 * 1920 + 1500] as i32 - 225).abs() <= 3
        );
        // fitted onto a canvas of another shape the picture keeps its place and the bars are black
        let canvas = fit_to_canvas(&frame, 1280, 1080);
        assert_eq!(canvas.len(), 1280 * 1080 * 3 / 2);
        assert_eq!(canvas[0], 16);
        assert!(canvas[540 * 1280 + 640] > 100);

        // poster_png at midpoint (0.12s = frame 3: left half ~115, right half ~175) yields a 960x540 PNG
        let mid_png = poster_png(&path, info.duration * 0.5).unwrap();
        let (pw, ph) = crate::background::image_dimensions(&mid_png).unwrap();
        assert_eq!((pw, ph), (960, 540));
        let decoder = png::Decoder::new(std::io::Cursor::new(&mid_png));
        let mut png_reader = decoder.read_info().unwrap();
        let mut rgb = vec![0u8; png_reader.output_buffer_size().unwrap()];
        png_reader.next_frame(&mut rgb).unwrap();
        let left_r = rgb[(270 * 960 + 200) * 3];
        let right_r = rgb[(270 * 960 + 760) * 3];
        assert!(right_r > left_r + 35, "left={left_r} right={right_r}");
        assert!(
            (80..=155).contains(&left_r),
            "unexpected mid brightness left={left_r}"
        );
    }

    #[test]
    fn a_file_that_is_not_an_mp4_is_refused_in_hebrew() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.mp4");
        std::fs::write(&path, b"RIFF....WEBMnotamovie").unwrap();
        assert_eq!(probe(&path).unwrap_err(), "הקובץ אינו קובץ MP4 תקין");
    }

    #[test]
    fn annex_b_conversion_replaces_the_length_prefixes() {
        let sample = [0, 0, 0, 2, 0x65, 0x88, 0, 0, 0, 1, 0x41];
        assert_eq!(
            to_annex_b(&sample, 4).unwrap(),
            vec![0, 0, 0, 1, 0x65, 0x88, 0, 0, 0, 1, 0x41]
        );
        assert!(to_annex_b(&[0, 0, 0, 9, 1], 4).is_none());
    }

    /// Decodes the file in H264_TEST_FILE and compares every luma plane with raw frames FFmpeg wrote to H264_TEST_RAW
    /// (`ffmpeg -i file -f rawvideo -pix_fmt yuv420p raw`). Run with `--ignored`.
    /// Pictures without B-frames come out bit for bit; OpenH264 reconstructs some small blocks of B-pictures a little
    /// differently from FFmpeg (a mean difference of 0.1 of 255 on a very noisy test pattern), so the check is on the mean.
    #[test]
    #[ignore]
    fn decoded_pictures_equal_ffmpegs() {
        let (Ok(file), Ok(raw)) = (
            std::env::var("H264_TEST_FILE"),
            std::env::var("H264_TEST_RAW"),
        ) else {
            return;
        };
        let info = probe(Path::new(&file)).unwrap();
        println!("{:?}", info);
        let raw = std::fs::read(raw).unwrap();
        let mut reader = FrameReader::open(Path::new(&file)).unwrap();
        let mut n = 0;
        let mut worst_mean = 0.0f64;
        let mut last_time = -1.0;
        while let Some(f) = reader.next_frame().unwrap() {
            let size = f.width * f.height;
            let expected = &raw[n * size * 3 / 2..n * size * 3 / 2 + size];
            let mean =
                f.y.iter()
                    .zip(expected)
                    .map(|(a, b)| (*a as i32 - *b as i32).unsigned_abs() as u64)
                    .sum::<u64>() as f64
                    / size as f64;
            worst_mean = worst_mean.max(mean);
            assert!(f.time >= last_time, "pictures out of order at {}", n);
            last_time = f.time;
            n += 1;
        }
        println!(
            "{} pictures, worst mean luma difference {:.4}",
            n, worst_mean
        );
        assert_eq!(
            n * info.width as usize * info.height as usize * 3 / 2,
            raw.len()
        );
        assert!(worst_mean < 0.3);
    }
}
