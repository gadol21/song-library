//! A small ISO-BMFF (MP4) reader and writer.
//!
//! Reading covers regular files and fragmented (DASH) ones such as YouTube's separate video and audio streams.
//! Writing produces a regular MP4 with the index first ("fast start"), from tracks whose sample-description box
//! is either copied from a source file (remuxing) or built for freshly encoded H.264 / AAC.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

// ---------------------------------------------------------------- reading

#[derive(Clone, Debug)]
pub struct Sample {
    /// Absolute position of the sample's data in the file
    pub offset: u64,
    pub size: u32,
    /// Decode duration, in the track's timescale
    pub duration: u32,
    /// Composition time offset (presentation minus decode time)
    pub cts: i32,
    pub sync: bool,
}

#[derive(Clone, Debug)]
pub struct Track {
    pub id: u32,
    /// "vide" or "soun"
    pub handler: [u8; 4],
    pub timescale: u32,
    /// The stsd box's single sample entry (e.g. the whole avc1 or mp4a box), copied as is when remuxing
    pub sample_entry: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// Edit list: (segment duration in the movie timescale, media time in the track timescale)
    pub edits: Vec<(u64, i64)>,
    pub mdhd_duration: u64,
    pub samples: Vec<Sample>,
}

impl Track {
    pub fn is_video(&self) -> bool {
        &self.handler == b"vide"
    }
    pub fn is_audio(&self) -> bool {
        &self.handler == b"soun"
    }
    pub fn media_duration(&self) -> u64 {
        let total: u64 = self.samples.iter().map(|s| s.duration as u64).sum();
        if total > 0 {
            total
        } else {
            self.mdhd_duration
        }
    }
}

pub struct Movie {
    pub timescale: u32,
    pub mvhd_duration: u64,
    pub tracks: Vec<Track>,
}

struct Reader;

fn rd_u32(d: &[u8], at: usize) -> u32 {
    d.get(at..at + 4)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
        .unwrap_or(0)
}
fn rd_u64(d: &[u8], at: usize) -> u64 {
    d.get(at..at + 8)
        .map(|b| u64::from_be_bytes(b.try_into().unwrap()))
        .unwrap_or(0)
}

/// Iterate the child boxes of a container body: (type, body start, body end, box start) relative to `d`.
fn children(d: &[u8]) -> Vec<([u8; 4], usize, usize, usize)> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at + 8 <= d.len() {
        let size32 = rd_u32(d, at) as u64;
        let kind: [u8; 4] = d[at + 4..at + 8].try_into().unwrap();
        let (header, size) = match size32 {
            1 => (16usize, rd_u64(d, at + 8)),
            0 => (8usize, (d.len() - at) as u64),
            n => (8usize, n),
        };
        if size < header as u64 || at as u64 + size > d.len() as u64 {
            break;
        }
        out.push((kind, at + header, at + size as usize, at));
        at += size as usize;
    }
    out
}

fn find<'a>(d: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    children(d)
        .into_iter()
        .find(|c| &c.0 == kind)
        .map(|(_, s, e, _)| &d[s..e])
}

impl Reader {
    fn parse_trak(&self, trak: &[u8]) -> Option<Track> {
        let tkhd = find(trak, b"tkhd")?;
        let version = tkhd[0];
        let id = if version == 1 {
            rd_u32(tkhd, 20)
        } else {
            rd_u32(tkhd, 12)
        };
        let (w_at, h_at) = if version == 1 { (88, 92) } else { (76, 80) };
        let width = rd_u32(tkhd, w_at) >> 16;
        let height = rd_u32(tkhd, h_at) >> 16;

        let mut edits = Vec::new();
        if let Some(elst) = find(trak, b"edts").and_then(|e| find(e, b"elst")) {
            let v = elst[0];
            let count = rd_u32(elst, 4) as usize;
            let mut at = 8;
            for _ in 0..count {
                if v == 1 {
                    edits.push((rd_u64(elst, at), rd_u64(elst, at + 8) as i64));
                    at += 20;
                } else {
                    edits.push((rd_u32(elst, at) as u64, rd_u32(elst, at + 4) as i32 as i64));
                    at += 12;
                }
            }
        }

        let mdia = find(trak, b"mdia")?;
        let mdhd = find(mdia, b"mdhd")?;
        let (timescale, mdhd_duration) = if mdhd[0] == 1 {
            (rd_u32(mdhd, 20), rd_u64(mdhd, 24))
        } else {
            (rd_u32(mdhd, 12), rd_u32(mdhd, 16) as u64)
        };
        let hdlr = find(mdia, b"hdlr")?;
        let handler: [u8; 4] = hdlr.get(8..12)?.try_into().ok()?;
        let stbl = find(find(mdia, b"minf")?, b"stbl")?;
        let stsd = find(stbl, b"stsd")?;
        let entry = children(&stsd[8..]).into_iter().next()?;
        let sample_entry = stsd[8 + entry.3..8 + entry.2].to_vec();

        // Sample tables (empty in a fragmented file)
        let mut sizes = Vec::new();
        if let Some(stsz) = find(stbl, b"stsz") {
            let fixed = rd_u32(stsz, 4);
            let count = rd_u32(stsz, 8) as usize;
            for i in 0..count {
                sizes.push(if fixed != 0 {
                    fixed
                } else {
                    rd_u32(stsz, 12 + i * 4)
                });
            }
        }
        let mut durations = Vec::new();
        if let Some(stts) = find(stbl, b"stts") {
            for i in 0..rd_u32(stts, 4) as usize {
                let (n, delta) = (rd_u32(stts, 8 + i * 8), rd_u32(stts, 12 + i * 8));
                durations.extend(std::iter::repeat_n(delta, n as usize));
            }
        }
        let mut ctts = Vec::new();
        if let Some(c) = find(stbl, b"ctts") {
            for i in 0..rd_u32(c, 4) as usize {
                let (n, off) = (rd_u32(c, 8 + i * 8), rd_u32(c, 12 + i * 8) as i32);
                ctts.extend(std::iter::repeat_n(off, n as usize));
            }
        }
        let sync: Option<std::collections::HashSet<u32>> = find(stbl, b"stss").map(|s| {
            (0..rd_u32(s, 4) as usize)
                .map(|i| rd_u32(s, 8 + i * 4))
                .collect()
        });
        let mut chunk_offsets = Vec::new();
        if let Some(stco) = find(stbl, b"stco") {
            chunk_offsets = (0..rd_u32(stco, 4) as usize)
                .map(|i| rd_u32(stco, 8 + i * 4) as u64)
                .collect();
        } else if let Some(co64) = find(stbl, b"co64") {
            chunk_offsets = (0..rd_u32(co64, 4) as usize)
                .map(|i| rd_u64(co64, 8 + i * 8))
                .collect();
        }
        let mut stsc = Vec::new();
        if let Some(s) = find(stbl, b"stsc") {
            stsc = (0..rd_u32(s, 4) as usize)
                .map(|i| (rd_u32(s, 8 + i * 12), rd_u32(s, 12 + i * 12)))
                .collect::<Vec<_>>();
        }

        let mut samples = Vec::with_capacity(sizes.len());
        let mut index = 0usize;
        for (c, &chunk_offset) in chunk_offsets.iter().enumerate() {
            let chunk_no = c as u32 + 1;
            let per_chunk = stsc
                .iter()
                .rev()
                .find(|(first, _)| *first <= chunk_no)
                .map(|e| e.1)
                .unwrap_or(0);
            let mut offset = chunk_offset;
            for _ in 0..per_chunk {
                if index >= sizes.len() {
                    break;
                }
                samples.push(Sample {
                    offset,
                    size: sizes[index],
                    duration: durations.get(index).copied().unwrap_or(0),
                    cts: ctts.get(index).copied().unwrap_or(0),
                    sync: sync
                        .as_ref()
                        .is_none_or(|s| s.contains(&(index as u32 + 1))),
                });
                offset += sizes[index] as u64;
                index += 1;
            }
        }
        Some(Track {
            id,
            handler,
            timescale,
            sample_entry,
            width,
            height,
            edits,
            mdhd_duration,
            samples,
        })
    }

    /// Samples described by one movie fragment.
    fn parse_moof(
        &self,
        moof: &[u8],
        moof_start: u64,
        tracks: &mut [Track],
        trex: &[(u32, u32, u32, u32)],
    ) {
        for (kind, s, e, _) in children(moof) {
            if &kind != b"traf" {
                continue;
            }
            let traf = &moof[s..e];
            let Some(tfhd) = find(traf, b"tfhd") else {
                continue;
            };
            let flags = rd_u32(tfhd, 0) & 0xFFFFFF;
            let track_id = rd_u32(tfhd, 4);
            let defaults = trex
                .iter()
                .find(|t| t.0 == track_id)
                .copied()
                .unwrap_or((track_id, 0, 0, 0));
            let mut at = 8;
            let mut base = moof_start;
            if flags & 0x1 != 0 {
                base = rd_u64(tfhd, at);
                at += 8;
            }
            if flags & 0x2 != 0 {
                at += 4;
            }
            let mut def_dur = defaults.1;
            let mut def_size = defaults.2;
            let mut def_flags = defaults.3;
            if flags & 0x8 != 0 {
                def_dur = rd_u32(tfhd, at);
                at += 4;
            }
            if flags & 0x10 != 0 {
                def_size = rd_u32(tfhd, at);
                at += 4;
            }
            if flags & 0x20 != 0 {
                def_flags = rd_u32(tfhd, at);
            }
            let Some(track) = tracks.iter_mut().find(|t| t.id == track_id) else {
                continue;
            };
            let mut next_offset = base;
            for (k, ts, te, _) in children(traf) {
                if &k != b"trun" {
                    continue;
                }
                let trun = &traf[ts..te];
                let tf = rd_u32(trun, 0) & 0xFFFFFF;
                let count = rd_u32(trun, 4) as usize;
                let mut p = 8;
                let mut offset = next_offset;
                if tf & 0x1 != 0 {
                    offset = (base as i64 + rd_u32(trun, p) as i32 as i64) as u64;
                    p += 4;
                }
                let mut first_flags = None;
                if tf & 0x4 != 0 {
                    first_flags = Some(rd_u32(trun, p));
                    p += 4;
                }
                for i in 0..count {
                    let mut dur = def_dur;
                    let mut size = def_size;
                    let mut sflags = if i == 0 {
                        first_flags.unwrap_or(def_flags)
                    } else {
                        def_flags
                    };
                    let mut cts = 0i32;
                    if tf & 0x100 != 0 {
                        dur = rd_u32(trun, p);
                        p += 4;
                    }
                    if tf & 0x200 != 0 {
                        size = rd_u32(trun, p);
                        p += 4;
                    }
                    if tf & 0x400 != 0 {
                        sflags = rd_u32(trun, p);
                        p += 4;
                    }
                    if tf & 0x800 != 0 {
                        let raw = rd_u32(trun, p);
                        cts = raw as i32;
                        p += 4;
                    }
                    // sample_is_non_sync_sample is bit 16 of the sample flags
                    let sync = sflags & 0x0001_0000 == 0;
                    track.samples.push(Sample {
                        offset,
                        size,
                        duration: dur,
                        cts,
                        sync,
                    });
                    offset += size as u64;
                }
                next_offset = offset;
            }
        }
    }
}

/// Read the structure of an MP4 buffer (sample positions only).
pub fn read_movie_bytes(data: &[u8]) -> Result<Movie, String> {
    let reader = Reader;
    let top = children(data);
    let moov = top
        .iter()
        .find(|c| &c.0 == b"moov")
        .ok_or("not an MP4 file (no moov box)")?;
    let moov_body = &data[moov.1..moov.2];
    let mvhd = find(moov_body, b"mvhd").ok_or("no mvhd box")?;
    let (timescale, mvhd_duration) = if mvhd[0] == 1 {
        (rd_u32(mvhd, 20), rd_u64(mvhd, 24))
    } else {
        (rd_u32(mvhd, 12), rd_u32(mvhd, 16) as u64)
    };
    let mut tracks: Vec<Track> = children(moov_body)
        .into_iter()
        .filter(|c| &c.0 == b"trak")
        .filter_map(|(_, s, e, _)| reader.parse_trak(&moov_body[s..e]))
        .collect();
    let trex: Vec<(u32, u32, u32, u32)> = find(moov_body, b"mvex")
        .map(|mvex| {
            children(mvex)
                .into_iter()
                .filter(|c| &c.0 == b"trex")
                .map(|(_, s, _, _)| {
                    let t = &mvex[s..];
                    (rd_u32(t, 4), rd_u32(t, 12), rd_u32(t, 16), rd_u32(t, 20))
                })
                .collect()
        })
        .unwrap_or_default();
    for (kind, s, e, start) in &top {
        if kind == b"moof" {
            reader.parse_moof(&data[*s..*e], *start as u64, &mut tracks, &trex);
        }
    }
    Ok(Movie {
        timescale,
        mvhd_duration,
        tracks,
    })
}

/// Read the structure of an MP4 file (sample positions only; data is read on demand).
pub fn read_movie(path: &Path) -> Result<Movie, String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    read_movie_bytes(&data)
}

/// Length in seconds as FFmpeg reports it: the longest track, after its edit list.
pub fn duration_seconds(movie: &Movie) -> f64 {
    let mut longest: f64 = 0.0;
    for t in &movie.tracks {
        if t.timescale == 0 {
            continue;
        }
        let media = t.media_duration() as f64 / t.timescale as f64;
        let secs = match t
            .edits
            .iter()
            .filter(|e| e.1 >= 0)
            .map(|e| e.0)
            .sum::<u64>()
        {
            0 => {
                // Without a usable edit list the media time starting point still counts
                let skip = t
                    .edits
                    .iter()
                    .find(|e| e.1 >= 0)
                    .map(|e| e.1 as f64 / t.timescale as f64)
                    .unwrap_or(0.0);
                media - skip
            }
            edited if movie.timescale > 0 => (edited as f64 / movie.timescale as f64).min(media),
            _ => media,
        };
        longest = longest.max(secs);
    }
    longest
}

pub fn read_sample(file: &mut File, s: &Sample) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; s.size as usize];
    file.seek(SeekFrom::Start(s.offset))?;
    file.read_exact(&mut buf)?;
    Ok(buf)
}

/// The H.264 parameters a video track's sample entry (an `avc1`/`avc3` box) carries in its `avcC` box.
pub struct AvcConfig {
    /// Bytes of the length that precedes each NAL unit in a sample (1-4)
    pub nal_length_size: usize,
    /// SPS and PPS NAL units, without start codes
    pub sps: Vec<Vec<u8>>,
    pub pps: Vec<Vec<u8>>,
}

impl Track {
    /// The sample entry's four-character code ("avc1", "mp4a", "hvc1"...)
    pub fn codec(&self) -> [u8; 4] {
        self.sample_entry
            .get(4..8)
            .and_then(|c| c.try_into().ok())
            .unwrap_or([0; 4])
    }

    /// The `avcC` of an H.264 track, or None for any other kind of track.
    pub fn avc_config(&self) -> Option<AvcConfig> {
        if !matches!(&self.codec(), b"avc1" | b"avc3") {
            return None;
        }
        // 8 bytes of box header + the fixed part of a visual sample entry (78 bytes), then the child boxes
        let body = self.sample_entry.get(8 + 78..)?;
        let avcc = find(body, b"avcC")?;
        if avcc.len() < 7 {
            return None;
        }
        let nal_length_size = (avcc[4] & 3) as usize + 1;
        let mut at = 6;
        let read_sets = |count: usize, at: &mut usize| -> Option<Vec<Vec<u8>>> {
            let mut sets = Vec::new();
            for _ in 0..count {
                let len = u16::from_be_bytes(avcc.get(*at..*at + 2)?.try_into().ok()?) as usize;
                sets.push(avcc.get(*at + 2..*at + 2 + len)?.to_vec());
                *at += 2 + len;
            }
            Some(sets)
        };
        let sps = read_sets((avcc[5] & 0x1F) as usize, &mut at)?;
        let pps_count = *avcc.get(at)? as usize;
        at += 1;
        let pps = read_sets(pps_count, &mut at)?;
        Some(AvcConfig {
            nal_length_size,
            sps,
            pps,
        })
    }
}

/// Remove H.264 End-of-Sequence (NAL type 10) and End-of-Stream (NAL type 11) units from a length-prefixed MP4 video
/// sample. YouTube DASH segments often append NAL 10 every ~30 s, which can stall strict hardware decoders when joined
/// into a single MP4. Returns `None` when nothing needs stripping or the sample layout is not clean length-prefixed NALs.
fn strip_h264_eos_nals(sample: &[u8], nal_length_size: usize) -> Option<Vec<u8>> {
    if !(1..=4).contains(&nal_length_size) {
        return None;
    }
    let mut pos = 0usize;
    let mut has_eos = false;
    let mut kept_bytes = 0usize;
    while pos < sample.len() {
        if pos + nal_length_size > sample.len() {
            return None;
        }
        let mut len = 0usize;
        for &b in &sample[pos..pos + nal_length_size] {
            len = (len << 8) | b as usize;
        }
        let nal_start = pos + nal_length_size;
        let nal_end = nal_start.checked_add(len)?;
        if len == 0 || nal_end > sample.len() {
            return None;
        }
        let nal_type = sample[nal_start] & 0x1F;
        if nal_type == 10 || nal_type == 11 {
            has_eos = true;
        } else {
            kept_bytes += nal_length_size + len;
        }
        pos = nal_end;
    }
    if !has_eos || kept_bytes == 0 {
        return None;
    }
    let mut out = Vec::with_capacity(kept_bytes);
    let mut pos = 0usize;
    while pos < sample.len() {
        let mut len = 0usize;
        for &b in &sample[pos..pos + nal_length_size] {
            len = (len << 8) | b as usize;
        }
        let nal_start = pos + nal_length_size;
        let nal_end = nal_start + len;
        let nal_type = sample[nal_start] & 0x1F;
        if nal_type != 10 && nal_type != 11 {
            out.extend_from_slice(&sample[pos..nal_end]);
        }
        pos = nal_end;
    }
    Some(out)
}

fn sample_has_h264_eos_nal(sample: &[u8], nal_length_size: usize) -> bool {
    if !(1..=4).contains(&nal_length_size) {
        return false;
    }
    let mut pos = 0usize;
    let mut has_eos = false;
    let mut has_other = false;
    while pos < sample.len() {
        if pos + nal_length_size > sample.len() {
            return false;
        }
        let mut len = 0usize;
        for &b in &sample[pos..pos + nal_length_size] {
            len = (len << 8) | b as usize;
        }
        let nal_start = pos + nal_length_size;
        let Some(nal_end) = nal_start.checked_add(len) else {
            return false;
        };
        if len == 0 || nal_end > sample.len() {
            return false;
        }
        let nal_type = sample[nal_start] & 0x1F;
        if nal_type == 10 || nal_type == 11 {
            has_eos = true;
        } else {
            has_other = true;
        }
        pos = nal_end;
    }
    has_eos && has_other
}

fn rescale_edits(movie: &Movie, track: &Track) -> Vec<(u64, i64)> {
    track
        .edits
        .iter()
        .map(|(dur, media_time)| {
            (
                if movie.timescale > 0 {
                    rescale(*dur, movie.timescale, MOVIE_TIMESCALE)
                } else {
                    *dur
                },
                *media_time,
            )
        })
        .collect()
}

/// Copy a track's samples (and its sample description and edit list) from an open file for writing into another file.
fn copy_track(path: &Path, movie: &Movie, track: &Track) -> Result<OutTrack, String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let nal_length_size = if track.is_video() {
        track.avc_config().map(|c| c.nal_length_size)
    } else {
        None
    };
    let mut samples = Vec::with_capacity(track.samples.len());
    for s in &track.samples {
        let raw = read_sample(&mut file, s).map_err(|e| e.to_string())?;
        let data = match nal_length_size {
            Some(nls) => strip_h264_eos_nals(&raw, nls).unwrap_or(raw),
            None => raw,
        };
        samples.push(OutSample {
            data,
            duration: s.duration,
            cts: s.cts,
            sync: s.sync,
        });
    }
    Ok(OutTrack {
        handler: track.handler,
        timescale: track.timescale,
        sample_entry: track.sample_entry.clone(),
        width: track.width,
        height: track.height,
        edits: rescale_edits(movie, track),
        samples,
    })
}

/// Copy a track's samples from an in-memory MP4 buffer (stripping H.264 End-of-Sequence NALs).
fn copy_track_from_bytes(buf: &[u8], movie: &Movie, track: &Track) -> Result<OutTrack, String> {
    let nal_length_size = if track.is_video() {
        track.avc_config().map(|c| c.nal_length_size)
    } else {
        None
    };
    let mut samples = Vec::with_capacity(track.samples.len());
    for s in &track.samples {
        let start = usize::try_from(s.offset).map_err(|_| "sample offset overflow".to_string())?;
        let end = start
            .checked_add(s.size as usize)
            .ok_or("sample end overflow")?;
        let slice = buf
            .get(start..end)
            .ok_or("sample extends past end of MP4")?;
        let data = match nal_length_size {
            Some(nls) => strip_h264_eos_nals(slice, nls).unwrap_or_else(|| slice.to_vec()),
            None => slice.to_vec(),
        };
        samples.push(OutSample {
            data,
            duration: s.duration,
            cts: s.cts,
            sync: s.sync,
        });
    }
    Ok(OutTrack {
        handler: track.handler,
        timescale: track.timescale,
        sample_entry: track.sample_entry.clone(),
        width: track.width,
        height: track.height,
        edits: rescale_edits(movie, track),
        samples,
    })
}

/// True when an MP4 buffer has legacy 64-bit/v1 boxes on a <4 GB file, fragmented `moof` boxes, `mdat` before `moov`,
/// or mid-stream H.264 End-of-Sequence (`NAL 10` / `NAL 11`) units that should be remuxed cleanly for PowerPoint.
fn needs_powerpoint_normalization(data: &[u8], movie: &Movie) -> bool {
    let top = children(data);
    let mut moov_pos = None;
    let mut mdat_pos = None;
    let fits_32 = (data.len() as u64) <= u32::MAX as u64;
    for &(kind, s, e, start) in &top {
        if &kind == b"moof" {
            return true;
        }
        if &kind == b"moov" {
            moov_pos = Some(start);
            let moov_body = &data[s..e];
            if fits_32 {
                if let Some(mvhd) = find(moov_body, b"mvhd") {
                    if mvhd.first().copied() == Some(1) {
                        return true;
                    }
                }
                for (tk, ts, te, _) in children(moov_body) {
                    if &tk != b"trak" {
                        continue;
                    }
                    let trak = &moov_body[ts..te];
                    if find(trak, b"tkhd").and_then(|b| b.first().copied()) == Some(1) {
                        return true;
                    }
                    if find(trak, b"edts")
                        .and_then(|edts| find(edts, b"elst"))
                        .and_then(|b| b.first().copied())
                        == Some(1)
                    {
                        return true;
                    }
                    if let Some(mdia) = find(trak, b"mdia") {
                        if find(mdia, b"mdhd").and_then(|b| b.first().copied()) == Some(1) {
                            return true;
                        }
                        if let Some(stbl) = find(mdia, b"minf").and_then(|m| find(m, b"stbl")) {
                            if find(stbl, b"co64").is_some() {
                                return true;
                            }
                            if let Some(ctts) = find(stbl, b"ctts") {
                                if ctts.first().copied() == Some(1) {
                                    // v1 is only needed when negative offsets exist
                                    let count = rd_u32(ctts, 4) as usize;
                                    let has_neg =
                                        (0..count).any(|i| (rd_u32(ctts, 12 + i * 8) as i32) < 0);
                                    if !has_neg {
                                        return true;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if &kind == b"mdat" {
            mdat_pos = Some(start);
            // 64-bit extended mdat header on a <4 GB file
            if fits_32 && rd_u32(data, start) == 1 {
                return true;
            }
        }
    }
    if let (Some(mp), Some(dp)) = (moov_pos, mdat_pos) {
        if dp < mp {
            return true;
        }
    }
    for track in &movie.tracks {
        if !track.is_video() {
            continue;
        }
        let Some(cfg) = track.avc_config() else {
            continue;
        };
        for s in &track.samples {
            let Ok(start) = usize::try_from(s.offset) else {
                continue;
            };
            let Some(end) = start.checked_add(s.size as usize) else {
                continue;
            };
            if let Some(slice) = data.get(start..end) {
                if sample_has_h264_eos_nal(slice, cfg.nal_length_size) {
                    return true;
                }
            }
        }
    }
    false
}

/// Read an MP4 file for embedding in PowerPoint, losslessly remuxing it in memory when it contains legacy 64-bit/v1
/// boxes (on <4 GB files), fragmented/non-fast-start layout, or mid-stream H.264 End-of-Sequence NAL units.
/// Leaves the source file on disk untouched.
pub fn normalize_for_powerpoint(path: &Path) -> Result<Vec<u8>, String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let Ok(movie) = read_movie_bytes(&data) else {
        return Ok(data);
    };
    if !needs_powerpoint_normalization(&data, &movie) {
        return Ok(data);
    }
    let mut video: Option<OutTrack> = None;
    let mut audio: Option<OutTrack> = None;
    for track in &movie.tracks {
        if track.is_video() && video.is_none() {
            video = Some(copy_track_from_bytes(&data, &movie, track)?);
        } else if track.is_audio() && audio.is_none() {
            audio = Some(copy_track_from_bytes(&data, &movie, track)?);
        }
    }
    let tracks: Vec<OutTrack> = video.into_iter().chain(audio).collect();
    if tracks.is_empty() {
        return Ok(data);
    }
    let mut out = Vec::with_capacity(data.len());
    match write_movie_to_writer(&mut out, &tracks) {
        Ok(()) => Ok(out),
        Err(e) => {
            crate::log::warn(&format!(
                "Could not normalize MP4 {} for PowerPoint (using original): {}",
                path.display(),
                e
            ));
            Ok(data)
        }
    }
}

/// Join separately downloaded streams (e.g. YouTube's video-only and audio-only files) into one MP4 without
/// re-encoding: the first video track found and the first audio track found, like FFmpeg's `-c copy` merge.
pub fn merge_streams(files: &[std::path::PathBuf], target: &Path) -> Result<(), String> {
    let mut video: Option<OutTrack> = None;
    let mut audio: Option<OutTrack> = None;
    for path in files {
        let movie = read_movie(path).map_err(|e| format!("{}: {}", path.display(), e))?;
        for track in &movie.tracks {
            if track.is_video() && video.is_none() {
                video = Some(copy_track(path, &movie, track)?);
            } else if track.is_audio() && audio.is_none() {
                audio = Some(copy_track(path, &movie, track)?);
            }
        }
    }
    let tracks: Vec<OutTrack> = video.into_iter().chain(audio).collect();
    if tracks.is_empty() {
        return Err("no video or audio tracks to join".into());
    }
    write_movie(target, &tracks)
}

/// Copy the video track of `src` as is (no re-encoding) and pair it with `new_audio` in `target`.
/// Any initial empty-edit offset on the original audio track is preserved so sound and picture stay in sync.
pub fn replace_audio_track(
    src: &Path,
    target: &Path,
    mut new_audio: OutTrack,
) -> Result<(), String> {
    let movie = read_movie(src).map_err(|e| format!("{}: {}", src.display(), e))?;
    let video_track = movie
        .tracks
        .iter()
        .find(|t| t.is_video())
        .ok_or("no video track in MP4")?;
    let video = copy_track(src, &movie, video_track)?;
    if let Some(orig_audio) = movie.tracks.iter().find(|t| t.is_audio()) {
        let leading_empty: Vec<(u64, i64)> = orig_audio
            .edits
            .iter()
            .take_while(|(_, media_time)| *media_time < 0)
            .map(|(dur, media_time)| {
                (
                    if movie.timescale > 0 {
                        rescale(*dur, movie.timescale, MOVIE_TIMESCALE)
                    } else {
                        *dur
                    },
                    *media_time,
                )
            })
            .collect();
        if !leading_empty.is_empty() {
            let mut edits = leading_empty;
            edits.extend(new_audio.edits);
            new_audio.edits = edits;
        }
    }
    write_movie(target, &[video, new_audio])
}

// ---------------------------------------------------------------- writing

pub struct OutTrack {
    pub handler: [u8; 4],
    pub timescale: u32,
    pub sample_entry: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// Edit list to write: (segment duration in the movie timescale, media time in the track timescale)
    pub edits: Vec<(u64, i64)>,
    pub samples: Vec<OutSample>,
}

pub struct OutSample {
    pub data: Vec<u8>,
    pub duration: u32,
    pub cts: i32,
    pub sync: bool,
}

fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 8);
    out.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out
}

fn full(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut b = vec![
        version,
        (flags >> 16) as u8,
        (flags >> 8) as u8,
        flags as u8,
    ];
    b.extend_from_slice(body);
    bx(kind, &b)
}

trait Be {
    fn u16(&mut self, v: u16);
    fn u32(&mut self, v: u32);
    fn u64(&mut self, v: u64);
}
impl Be for Vec<u8> {
    fn u16(&mut self, v: u16) {
        self.extend_from_slice(&v.to_be_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.extend_from_slice(&v.to_be_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.extend_from_slice(&v.to_be_bytes());
    }
}

const MATRIX: [u32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x40000000];
const MOVIE_TIMESCALE: u32 = 1000;

fn rescale(v: u64, from: u32, to: u32) -> u64 {
    ((v as u128 * to as u128 + from as u128 / 2) / from as u128) as u64
}

fn track_duration_in_movie(t: &OutTrack) -> u64 {
    if !t.edits.is_empty() {
        return t.edits.iter().map(|e| e.0).sum();
    }
    rescale(
        t.samples.iter().map(|s| s.duration as u64).sum(),
        t.timescale,
        MOVIE_TIMESCALE,
    )
}

fn trak_box(t: &OutTrack, id: u32, chunk_offsets: &[u64], use_co64: bool) -> Vec<u8> {
    let media_duration: u64 = t.samples.iter().map(|s| s.duration as u64).sum();
    let movie_duration = track_duration_in_movie(t);
    let video = &t.handler == b"vide";

    // Prefer version 0 (32-bit) for maximum player/PowerPoint compatibility; fall back to version 1 if > u32::MAX
    let mut tkhd = Vec::new();
    let tkhd_v = if movie_duration <= u32::MAX as u64 {
        tkhd.u32(0); // creation time
        tkhd.u32(0); // modification time
        tkhd.u32(id);
        tkhd.u32(0);
        tkhd.u32(movie_duration as u32);
        0u8
    } else {
        tkhd.u64(0); // creation time
        tkhd.u64(0); // modification time
        tkhd.u32(id);
        tkhd.u32(0);
        tkhd.u64(movie_duration);
        1u8
    };
    tkhd.u64(0); // reserved
    tkhd.u16(0); // layer
    tkhd.u16(0); // alternate group
    tkhd.u16(if video { 0 } else { 0x0100 }); // volume
    tkhd.u16(0);
    for m in MATRIX {
        tkhd.u32(m);
    }
    tkhd.u32(t.width << 16);
    tkhd.u32(t.height << 16);
    let tkhd = full(b"tkhd", tkhd_v, 3, &tkhd);

    let edts = if t.edits.is_empty() {
        Vec::new()
    } else {
        let fits_v0 = t.edits.iter().all(|(dur, mt)| {
            *dur <= u32::MAX as u64 && *mt >= i32::MIN as i64 && *mt <= i32::MAX as i64
        });
        let mut elst = Vec::new();
        elst.u32(t.edits.len() as u32);
        for (dur, media_time) in &t.edits {
            if fits_v0 {
                elst.u32(*dur as u32);
                elst.u32(*media_time as i32 as u32);
            } else {
                elst.u64(*dur);
                elst.u64(*media_time as u64);
            }
            elst.u16(1);
            elst.u16(0);
        }
        bx(
            b"edts",
            &full(b"elst", if fits_v0 { 0 } else { 1 }, 0, &elst),
        )
    };

    let mut mdhd = Vec::new();
    let mdhd_v = if media_duration <= u32::MAX as u64 {
        mdhd.u32(0);
        mdhd.u32(0);
        mdhd.u32(t.timescale);
        mdhd.u32(media_duration as u32);
        0u8
    } else {
        mdhd.u64(0);
        mdhd.u64(0);
        mdhd.u32(t.timescale);
        mdhd.u64(media_duration);
        1u8
    };
    mdhd.u16(0x55c4); // language "und"
    mdhd.u16(0);
    let mdhd = full(b"mdhd", mdhd_v, 0, &mdhd);

    let mut hdlr = Vec::new();
    hdlr.u32(0);
    hdlr.extend_from_slice(&t.handler);
    hdlr.extend_from_slice(&[0u8; 12]);
    hdlr.extend_from_slice(if video {
        b"VideoHandler\0"
    } else {
        b"SoundHandler\0"
    });
    let hdlr = full(b"hdlr", 0, 0, &hdlr);

    let media_header = if video {
        full(b"vmhd", 0, 1, &[0u8; 8])
    } else {
        full(b"smhd", 0, 0, &[0u8; 4])
    };
    let dref = full(
        b"dref",
        0,
        0,
        &[&1u32.to_be_bytes()[..], &full(b"url ", 0, 1, &[])].concat(),
    );
    let dinf = bx(b"dinf", &dref);

    let mut stsd = Vec::new();
    stsd.u32(1);
    stsd.extend_from_slice(&t.sample_entry);
    let stsd = full(b"stsd", 0, 0, &stsd);

    // Run-length tables
    let mut stts_entries: Vec<(u32, u32)> = Vec::new();
    for s in &t.samples {
        match stts_entries.last_mut() {
            Some((n, d)) if *d == s.duration => *n += 1,
            _ => stts_entries.push((1, s.duration)),
        }
    }
    let mut stts = Vec::new();
    stts.u32(stts_entries.len() as u32);
    for (n, d) in stts_entries {
        stts.u32(n);
        stts.u32(d);
    }
    let stts = full(b"stts", 0, 0, &stts);

    let ctts = if t.samples.iter().any(|s| s.cts != 0) {
        let mut entries: Vec<(u32, i32)> = Vec::new();
        for s in &t.samples {
            match entries.last_mut() {
                Some((n, c)) if *c == s.cts => *n += 1,
                _ => entries.push((1, s.cts)),
            }
        }
        let has_neg = entries.iter().any(|(_, c)| *c < 0);
        let mut b = Vec::new();
        b.u32(entries.len() as u32);
        for (n, c) in entries {
            b.u32(n);
            b.u32(c as u32);
        }
        full(b"ctts", if has_neg { 1 } else { 0 }, 0, &b)
    } else {
        Vec::new()
    };

    let stss = if t.samples.iter().all(|s| s.sync) {
        Vec::new()
    } else {
        let syncs: Vec<u32> = t
            .samples
            .iter()
            .enumerate()
            .filter(|(_, s)| s.sync)
            .map(|(i, _)| i as u32 + 1)
            .collect();
        let mut b = Vec::new();
        b.u32(syncs.len() as u32);
        for s in syncs {
            b.u32(s);
        }
        full(b"stss", 0, 0, &b)
    };

    // One chunk per CHUNK_SAMPLES samples
    let mut stsc = Vec::new();
    let chunks = chunk_sizes(t.samples.len());
    let mut entries: Vec<(u32, u32)> = Vec::new();
    for (i, &n) in chunks.iter().enumerate() {
        if entries.last().map(|e| e.1) != Some(n as u32) {
            entries.push((i as u32 + 1, n as u32));
        }
    }
    stsc.u32(entries.len() as u32);
    for (first, n) in entries {
        stsc.u32(first);
        stsc.u32(n);
        stsc.u32(1);
    }
    let stsc = full(b"stsc", 0, 0, &stsc);

    let mut stsz = Vec::new();
    stsz.u32(0);
    stsz.u32(t.samples.len() as u32);
    for s in &t.samples {
        stsz.u32(s.data.len() as u32);
    }
    let stsz = full(b"stsz", 0, 0, &stsz);

    let chunk_offset_box = if use_co64 {
        let mut co64 = Vec::new();
        co64.u32(chunk_offsets.len() as u32);
        for &o in chunk_offsets {
            co64.u64(o);
        }
        full(b"co64", 0, 0, &co64)
    } else {
        let mut stco = Vec::new();
        stco.u32(chunk_offsets.len() as u32);
        for &o in chunk_offsets {
            stco.u32(o as u32);
        }
        full(b"stco", 0, 0, &stco)
    };

    let stbl = bx(
        b"stbl",
        &[stsd, stts, ctts, stss, stsc, stsz, chunk_offset_box].concat(),
    );
    let minf = bx(b"minf", &[media_header, dinf, stbl].concat());
    let mdia = bx(b"mdia", &[mdhd, hdlr, minf].concat());
    bx(b"trak", &[tkhd, edts, mdia].concat())
}

const CHUNK_SAMPLES: usize = 32;

fn chunk_sizes(samples: usize) -> Vec<usize> {
    let mut v = vec![CHUNK_SAMPLES; samples / CHUNK_SAMPLES];
    if !samples.is_multiple_of(CHUNK_SAMPLES) {
        v.push(samples % CHUNK_SAMPLES);
    }
    v
}

fn moov_box(tracks: &[OutTrack], offsets: &[Vec<u64>], use_co64: bool) -> Vec<u8> {
    let duration = tracks
        .iter()
        .map(track_duration_in_movie)
        .max()
        .unwrap_or(0);
    let mut mvhd = Vec::new();
    let mvhd_v = if duration <= u32::MAX as u64 {
        mvhd.u32(0);
        mvhd.u32(0);
        mvhd.u32(MOVIE_TIMESCALE);
        mvhd.u32(duration as u32);
        0u8
    } else {
        mvhd.u64(0);
        mvhd.u64(0);
        mvhd.u32(MOVIE_TIMESCALE);
        mvhd.u64(duration);
        1u8
    };
    mvhd.u32(0x00010000); // rate
    mvhd.u16(0x0100); // volume
    mvhd.extend_from_slice(&[0u8; 10]);
    for m in MATRIX {
        mvhd.u32(m);
    }
    mvhd.extend_from_slice(&[0u8; 24]);
    mvhd.u32(tracks.len() as u32 + 1);
    let mut body = full(b"mvhd", mvhd_v, 0, &mvhd);
    for (i, t) in tracks.iter().enumerate() {
        body.extend(trak_box(t, i as u32 + 1, &offsets[i], use_co64));
    }
    bx(b"moov", &body)
}

/// Write the tracks as a fast-start MP4 into any writer: ftyp, moov, then the samples, interleaved chunk by chunk.
/// Uses standard 32-bit boxes (`stco`, v0 headers, 32-bit `mdat`) whenever the output fits in 4 GB.
fn write_movie_to_writer<W: Write>(w: &mut W, tracks: &[OutTrack]) -> Result<(), String> {
    let mut ftyp = Vec::new();
    ftyp.extend_from_slice(b"isom");
    ftyp.u32(0x200);
    for brand in [b"isom", b"iso2", b"avc1", b"mp41"] {
        ftyp.extend_from_slice(brand);
    }
    let ftyp = bx(b"ftyp", &ftyp);

    // Chunk order: interleave the tracks by time, so players read the file front to back
    struct Chunk {
        track: usize,
        first: usize,
        count: usize,
        start: f64,
    }
    let mut chunks = Vec::new();
    for (ti, t) in tracks.iter().enumerate() {
        let mut first = 0;
        let mut time: u64 = 0;
        for n in chunk_sizes(t.samples.len()) {
            chunks.push(Chunk {
                track: ti,
                first,
                count: n,
                start: time as f64 / t.timescale as f64,
            });
            time += t.samples[first..first + n]
                .iter()
                .map(|s| s.duration as u64)
                .sum::<u64>();
            first += n;
        }
    }
    chunks.sort_by(|a, b| {
        a.start
            .partial_cmp(&b.start)
            .unwrap()
            .then(a.track.cmp(&b.track))
    });

    // Measure moov with placeholders: stco vs co64 size is fixed once chosen
    let mut offsets: Vec<Vec<u64>> = tracks
        .iter()
        .map(|t| vec![0; chunk_sizes(t.samples.len()).len()])
        .collect();
    let mdat_payload: u64 = tracks
        .iter()
        .flat_map(|t| t.samples.iter())
        .map(|s| s.data.len() as u64)
        .sum();
    let moov_len_32 = moov_box(tracks, &offsets, false).len() as u64;
    let use_co64 = (ftyp.len() as u64)
        .saturating_add(moov_len_32)
        .saturating_add(8)
        .saturating_add(mdat_payload)
        > u32::MAX as u64;
    let moov_len = if use_co64 {
        moov_box(tracks, &offsets, true).len() as u64
    } else {
        moov_len_32
    };
    let mdat_header: u64 = if use_co64 { 16 } else { 8 };
    let mut pos = ftyp.len() as u64 + moov_len + mdat_header;
    let mut chunk_index: Vec<usize> = vec![0; tracks.len()];
    for c in &chunks {
        offsets[c.track][chunk_index[c.track]] = pos;
        chunk_index[c.track] += 1;
        pos += tracks[c.track].samples[c.first..c.first + c.count]
            .iter()
            .map(|s| s.data.len() as u64)
            .sum::<u64>();
    }
    let moov = moov_box(tracks, &offsets, use_co64);

    let io = |e: std::io::Error| e.to_string();
    w.write_all(&ftyp).map_err(io)?;
    w.write_all(&moov).map_err(io)?;
    if use_co64 {
        w.write_all(&1u32.to_be_bytes()).map_err(io)?;
        w.write_all(b"mdat").map_err(io)?;
        w.write_all(&(mdat_payload + mdat_header).to_be_bytes())
            .map_err(io)?;
    } else {
        w.write_all(&((mdat_payload + mdat_header) as u32).to_be_bytes())
            .map_err(io)?;
        w.write_all(b"mdat").map_err(io)?;
    }
    for c in &chunks {
        for s in &tracks[c.track].samples[c.first..c.first + c.count] {
            w.write_all(&s.data).map_err(io)?;
        }
    }
    w.flush().map_err(io)?;
    Ok(())
}

/// Write the tracks as a fast-start MP4: ftyp, moov, then the samples, interleaved chunk by chunk.
pub fn write_movie(path: &Path, tracks: &[OutTrack]) -> Result<(), String> {
    let file = File::create(path).map_err(|e| e.to_string())?;
    let mut w = std::io::BufWriter::new(file);
    write_movie_to_writer(&mut w, tracks)
}

// ---------------------------------------------------------------- sample entries for freshly encoded streams

/// avc1 sample entry from the stream's SPS and PPS NAL units.
pub fn avc1_entry(width: u16, height: u16, sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let mut avcc = vec![1, sps[1], sps[2], sps[3], 0xFF, 0xE1];
    avcc.u16(sps.len() as u16);
    avcc.extend_from_slice(sps);
    avcc.push(1);
    avcc.u16(pps.len() as u16);
    avcc.extend_from_slice(pps);
    let mut e = vec![0u8; 6];
    e.u16(1); // data reference index
    e.extend_from_slice(&[0u8; 16]);
    e.u16(width);
    e.u16(height);
    e.u32(0x00480000);
    e.u32(0x00480000);
    e.u32(0);
    e.u16(1); // frame count
    e.extend_from_slice(&[0u8; 32]); // compressor name
    e.u16(0x0018);
    e.u16(0xFFFF);
    e.extend(bx(b"avcC", &avcc));
    bx(b"avc1", &e)
}

fn descriptor(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut d = vec![tag];
    let len = body.len();
    d.extend_from_slice(&[
        0x80 | ((len >> 21) & 0x7F) as u8,
        0x80 | ((len >> 14) & 0x7F) as u8,
        0x80 | ((len >> 7) & 0x7F) as u8,
        (len & 0x7F) as u8,
    ]);
    d.extend_from_slice(body);
    d
}

/// mp4a sample entry for AAC with the given AudioSpecificConfig.
pub fn mp4a_entry(channels: u16, sample_rate: u32, asc: &[u8], avg_bitrate: u32) -> Vec<u8> {
    let mut dcd = vec![0x40, 0x15, 0, 0, 0];
    dcd.u32(avg_bitrate);
    dcd.u32(avg_bitrate);
    dcd.extend(descriptor(0x05, asc));
    let mut es = Vec::new();
    es.u16(0); // ES id
    es.push(0);
    es.extend(descriptor(0x04, &dcd));
    es.extend(descriptor(0x06, &[0x02]));
    let esds = full(b"esds", 0, 0, &descriptor(0x03, &es));
    let mut e = vec![0u8; 6];
    e.u16(1);
    e.extend_from_slice(&[0u8; 8]);
    e.u16(channels);
    e.u16(16);
    e.u32(0);
    e.u32(sample_rate << 16);
    e.extend(esds);
    bx(b"mp4a", &e)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_avc_config_of_a_sample_entry_is_read_back() {
        let sps = vec![0x67, 0x64, 0x00, 0x28, 0xAC, 0xD9];
        let pps = vec![0x68, 0xEE, 0x3C, 0x80];
        let track = Track {
            id: 1,
            handler: *b"vide",
            timescale: 1000,
            sample_entry: avc1_entry(1920, 1080, &sps, &pps),
            width: 1920,
            height: 1080,
            edits: Vec::new(),
            mdhd_duration: 0,
            samples: Vec::new(),
        };
        assert_eq!(&track.codec(), b"avc1");
        let config = track.avc_config().unwrap();
        assert_eq!(
            (config.nal_length_size, config.sps, config.pps),
            (4, vec![sps], vec![pps])
        );
        // other codecs are not H.264
        let audio = Track {
            sample_entry: mp4a_entry(2, 44100, &[0x12, 0x10], 128_000),
            handler: *b"soun",
            ..track
        };
        assert!(audio.avc_config().is_none());
    }

    #[test]
    fn strip_h264_eos_nals_removes_type_10_and_11_only() {
        // Slice NAL (type 5, 4 bytes) + End-of-Sequence NAL (type 10, 1 byte)
        let mut sample = Vec::new();
        sample.extend_from_slice(&4u32.to_be_bytes());
        sample.extend_from_slice(&[0x65, 0x88, 0x84, 0x00]);
        sample.extend_from_slice(&1u32.to_be_bytes());
        sample.push(0x0A); // NAL type 10
        let stripped = strip_h264_eos_nals(&sample, 4).unwrap();
        assert_eq!(stripped, [0, 0, 0, 4, 0x65, 0x88, 0x84, 0x00]);

        // Also strips NAL type 11 (End of Stream)
        let mut sample11 = stripped.clone();
        sample11.extend_from_slice(&1u32.to_be_bytes());
        sample11.push(0x0B);
        assert_eq!(strip_h264_eos_nals(&sample11, 4).unwrap(), stripped);

        // Clean sample returns None (no reallocation needed)
        assert!(strip_h264_eos_nals(&stripped, 4).is_none());

        // EOS-only sample is never stripped to empty
        let eos_only = [0, 0, 0, 1, 0x0A];
        assert!(strip_h264_eos_nals(&eos_only, 4).is_none());

        // Malformed sample is left untouched
        let bad = [0, 0, 0, 99, 0x0A];
        assert!(strip_h264_eos_nals(&bad, 4).is_none());
    }

    #[test]
    fn write_movie_uses_standard_32bit_boxes_and_ctts_v0() {
        let sps = vec![0x67, 0x64, 0x00, 0x28, 0xAC, 0xD9];
        let pps = vec![0x68, 0xEE, 0x3C, 0x80];
        let mut slice_with_eos = Vec::new();
        slice_with_eos.extend_from_slice(&4u32.to_be_bytes());
        slice_with_eos.extend_from_slice(&[0x65, 0x88, 0x84, 0x00]);
        slice_with_eos.extend_from_slice(&1u32.to_be_bytes());
        slice_with_eos.push(0x0A);

        let track = OutTrack {
            handler: *b"vide",
            timescale: 12800,
            sample_entry: avc1_entry(1920, 1080, &sps, &pps),
            width: 1920,
            height: 1080,
            edits: vec![(1000, 512)],
            samples: vec![
                OutSample {
                    data: slice_with_eos,
                    duration: 512,
                    cts: 512,
                    sync: true,
                },
                OutSample {
                    data: vec![0, 0, 0, 3, 0x41, 0x9A, 0x01],
                    duration: 512,
                    cts: 0,
                    sync: false,
                },
            ],
        };
        let mut buf = Vec::new();
        write_movie_to_writer(&mut buf, &[track]).unwrap();

        // Top-level mdat must be 32-bit (size != 1)
        let top = children(&buf);
        let mdat = top.iter().find(|c| &c.0 == b"mdat").unwrap();
        assert_ne!(rd_u32(&buf, mdat.3), 1);

        // moov boxes must be v0 + stco + ctts v0
        let moov = top.iter().find(|c| &c.0 == b"moov").unwrap();
        let moov_body = &buf[moov.1..moov.2];
        assert_eq!(find(moov_body, b"mvhd").unwrap()[0], 0);
        let trak = find(moov_body, b"trak").unwrap();
        assert_eq!(find(trak, b"tkhd").unwrap()[0], 0);
        assert_eq!(find(find(trak, b"edts").unwrap(), b"elst").unwrap()[0], 0);
        let mdia = find(trak, b"mdia").unwrap();
        assert_eq!(find(mdia, b"mdhd").unwrap()[0], 0);
        let stbl = find(find(mdia, b"minf").unwrap(), b"stbl").unwrap();
        assert!(find(stbl, b"stco").is_some());
        assert!(find(stbl, b"co64").is_none());
        assert_eq!(find(stbl, b"ctts").unwrap()[0], 0);

        // Round-trips cleanly through read_movie_bytes
        let movie = read_movie_bytes(&buf).unwrap();
        assert_eq!(movie.tracks.len(), 1);
        assert_eq!(movie.tracks[0].samples.len(), 2);
        assert_eq!(movie.tracks[0].edits, vec![(1000, 512)]);
        assert_eq!(movie.tracks[0].samples[0].cts, 512);

        // normalize_for_powerpoint detects the NAL 10 and strips it
        assert!(needs_powerpoint_normalization(&buf, &movie));
        let tmp = std::env::temp_dir().join("singalong_mp4_norm_test.mp4");
        std::fs::write(&tmp, &buf).unwrap();
        let norm = normalize_for_powerpoint(&tmp).unwrap();
        let _ = std::fs::remove_file(&tmp);
        let norm_movie = read_movie_bytes(&norm).unwrap();
        assert!(!needs_powerpoint_normalization(&norm, &norm_movie));
        assert_eq!(norm_movie.tracks[0].samples[0].size, 8); // 13 bytes -> 8 bytes (5-byte EOS NAL stripped)
    }

    #[test]
    fn write_movie_uses_ctts_v1_when_negative_cts_present() {
        let sps = vec![0x67, 0x64, 0x00, 0x28, 0xAC, 0xD9];
        let pps = vec![0x68, 0xEE, 0x3C, 0x80];
        let track = OutTrack {
            handler: *b"vide",
            timescale: 30000,
            sample_entry: avc1_entry(1280, 720, &sps, &pps),
            width: 1280,
            height: 720,
            edits: Vec::new(),
            samples: vec![OutSample {
                data: vec![0, 0, 0, 3, 0x65, 0x88, 0x84],
                duration: 1001,
                cts: -1001,
                sync: true,
            }],
        };
        let mut buf = Vec::new();
        write_movie_to_writer(&mut buf, &[track]).unwrap();
        let moov = find(&buf, b"moov").unwrap();
        let stbl = find(
            find(
                find(find(moov, b"trak").unwrap(), b"mdia").unwrap(),
                b"minf",
            )
            .unwrap(),
            b"stbl",
        )
        .unwrap();
        assert_eq!(find(stbl, b"ctts").unwrap()[0], 1);
        let movie = read_movie_bytes(&buf).unwrap();
        assert_eq!(movie.tracks[0].samples[0].cts, -1001);
        assert!(!needs_powerpoint_normalization(&buf, &movie));
    }

    /// Joins the video-only and audio-only fragmented MP4 files named in MERGE_VIDEO and MERGE_AUDIO (as YouTube serves
    /// them; `ffmpeg -movflags frag_keyframe+empty_moov+default_base_moof`) into MERGE_OUT. Run with `--ignored`.
    #[test]
    #[ignore]
    fn merge_streams_joins_fragmented_files() {
        let (Ok(video), Ok(audio), Ok(out)) = (
            std::env::var("MERGE_VIDEO"),
            std::env::var("MERGE_AUDIO"),
            std::env::var("MERGE_OUT"),
        ) else {
            return;
        };
        merge_streams(&[video.into(), audio.into()], Path::new(&out)).unwrap();
        let movie = read_movie(Path::new(&out)).unwrap();
        assert!(movie
            .tracks
            .iter()
            .any(|t| t.is_video() && !t.samples.is_empty()));
        assert!(movie
            .tracks
            .iter()
            .any(|t| t.is_audio() && !t.samples.is_empty()));
    }
}
