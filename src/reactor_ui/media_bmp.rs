//! Fast uncompressed BMP image encoding, cached backdrop rendering, and pixel-exact
//! `video::ScreenPlan` karaoke slide rendering for `windows_reactor::EncodedImage`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock};

use crate::song::Song;
use crate::theme::Theme as SongTheme;
use crate::{background, video};

/// Encodes a top-down 32-bit BGRA bitmap (54-byte BMP header + BGRA pixels with alpha = 255).
/// Zero compression overhead (~0.2 ms for 960×540) and natively decoded by WinUI `Image`.
pub fn encode_bmp_bgra_top_down(width: u32, height: u32, src: &[u8], stride: usize) -> Arc<[u8]> {
    let w = width as usize;
    let h = height as usize;
    let pixel_bytes = w.saturating_mul(h).saturating_mul(4);
    let file_size = 54 + pixel_bytes;
    let mut out = vec![0u8; file_size];
    write_bmp32_header(&mut out, width, height, pixel_bytes as u32);

    let dst_row_len = w * 4;
    for y in 0..h {
        let src_start = y * stride;
        let dst_start = 54 + y * dst_row_len;
        if src_start + dst_row_len <= src.len() {
            let srow = &src[src_start..src_start + dst_row_len];
            let drow = &mut out[dst_start..dst_start + dst_row_len];
            for (d, s) in drow
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(srow.as_chunks::<4>().0)
            {
                d[0] = s[0];
                d[1] = s[1];
                d[2] = s[2];
                d[3] = 255;
            }
        }
    }
    Arc::from(out)
}

/// Encodes tightly packed RGB8 pixels into a top-down 32-bit BGRA BMP for WinUI `Image`.
pub fn encode_bmp_rgb_top_down(width: u32, height: u32, rgb: &[u8]) -> Arc<[u8]> {
    let w = width as usize;
    let h = height as usize;
    let pixel_bytes = w.saturating_mul(h).saturating_mul(4);
    let mut out = vec![0u8; 54 + pixel_bytes];
    write_bmp32_header(&mut out, width, height, pixel_bytes as u32);

    let dst = &mut out[54..];
    for (d, s) in dst
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(rgb.as_chunks::<3>().0)
    {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
        d[3] = 255;
    }
    Arc::from(out)
}

/// Downsamples an RGB8 frame (`src_w × src_h`) by `div` directly into a top-down 32-bit BMP.
pub fn encode_bmp_rgb_downsampled(src_w: usize, src_h: usize, rgb: &[u8], div: usize) -> Arc<[u8]> {
    let d = div.max(1);
    let dst_w = (src_w / d).max(1);
    let dst_h = (src_h / d).max(1);
    let pixel_bytes = dst_w * dst_h * 4;
    let mut out = vec![0u8; 54 + pixel_bytes];
    write_bmp32_header(&mut out, dst_w as u32, dst_h as u32, pixel_bytes as u32);

    let dst = &mut out[54..];
    for y in 0..dst_h {
        let sy = y * d;
        let row_out = &mut dst[y * dst_w * 4..(y + 1) * dst_w * 4];
        for (x, px) in row_out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let sx = x * d;
            let idx = (sy * src_w + sx) * 3;
            px[0] = rgb[idx + 2];
            px[1] = rgb[idx + 1];
            px[2] = rgb[idx];
            px[3] = 255;
        }
    }
    Arc::from(out)
}

fn write_bmp32_header(buf: &mut [u8], width: u32, height: u32, pixel_bytes: u32) {
    let file_size = 54u32.saturating_add(pixel_bytes);
    buf[0] = b'B';
    buf[1] = b'M';
    buf[2..6].copy_from_slice(&file_size.to_le_bytes());
    buf[10..14].copy_from_slice(&54u32.to_le_bytes());
    // BITMAPINFOHEADER (40 bytes)
    buf[14..18].copy_from_slice(&40u32.to_le_bytes());
    buf[18..22].copy_from_slice(&(width as i32).to_le_bytes());
    // Negative height = top-down scanline order
    buf[22..26].copy_from_slice(&(-(height as i32)).to_le_bytes());
    buf[26..28].copy_from_slice(&1u16.to_le_bytes()); // planes
    buf[28..30].copy_from_slice(&32u16.to_le_bytes()); // bpp (BGRA)
    buf[30..34].copy_from_slice(&0u32.to_le_bytes()); // BI_RGB
    buf[34..38].copy_from_slice(&pixel_bytes.to_le_bytes());
}

// ---------------------------------------------------------------------------
// Cached Song Backdrop Renderer (Aurora / Spotlight / AI) -> BMP
// ---------------------------------------------------------------------------

const BACKDROP_CACHE_CAP: usize = 8;
type BackdropCacheKey = (String, usize, usize);
type BackdropCacheEntry = (BackdropCacheKey, Arc<[u8]>);

fn backdrop_cache() -> &'static Mutex<VecDeque<BackdropCacheEntry>> {
    static CACHE: OnceLock<Mutex<VecDeque<BackdropCacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(VecDeque::with_capacity(BACKDROP_CACHE_CAP)))
}

/// Renders a song's procedural or AI background directly at `1920/scale_div × 1080/scale_div`
/// as an `Arc<[u8]>` BMP ready for `windows_reactor::EncodedImage`.
pub fn render_song_backdrop_bmp(
    song: &Song,
    scale_div: usize,
    in_memory_ai_png: Option<&[u8]>,
) -> Option<Arc<[u8]>> {
    let div = scale_div.max(1);
    let dst_w = (background::WIDTH / div).max(1);
    let dst_h = (background::HEIGHT / div).max(1);

    if background::kind_of(song) == background::Kind::Ai {
        if let Some(png_bytes) = in_memory_ai_png {
            let (w, h, raw) = background::decode(png_bytes).ok()?;
            let rgb = background::fit_to_size(w, h, &raw, dst_w, dst_h);
            return Some(encode_bmp_rgb_top_down(dst_w as u32, dst_h as u32, &rgb));
        }
    }

    let resolved = SongTheme::default().for_song(song);
    let key = background::cache_key(song, &resolved)?;
    let cache_key = (key, dst_w, dst_h);

    if let Ok(mut guard) = backdrop_cache().lock() {
        if let Some(pos) = guard.iter().position(|(k, _)| k == &cache_key) {
            if let Some(entry) = guard.remove(pos) {
                let bmp = Arc::clone(&entry.1);
                guard.push_front(entry);
                return Some(bmp);
            }
        }
    }

    let rgb = background::render_scaled(song, &resolved, dst_w, dst_h)?;
    let bmp = encode_bmp_rgb_top_down(dst_w as u32, dst_h as u32, &rgb);
    if let Ok(mut guard) = backdrop_cache().lock() {
        guard.push_front((cache_key, Arc::clone(&bmp)));
        while guard.len() > BACKDROP_CACHE_CAP {
            guard.pop_back();
        }
    }
    Some(bmp)
}

// ---------------------------------------------------------------------------
// Pixel-Exact Live Karaoke Slide Renderer (reusing src/video.rs ScreenPlan)
// ---------------------------------------------------------------------------

/// Renders live 16:9 karaoke slides using the exact `video::ScreenPlan` + `tiny-skia` +
/// `rustybuzz` engine used for MP4 export, giving pixel-by-pixel RTL/LTR gradual word fill,
/// automatic font-size fitting, line wrapping, drop shadow, text-bg box, and musical notes.
#[derive(Default)]
pub struct StageSlideRenderer {
    fingerprint: String,
    plan: Option<video::ScreenPlan>,
    backdrop: Option<video::Frame>,
    cache: video::ScreenCache,
    last_screen_idx: Option<usize>,
    last_scale_div: usize,
    last_bmp: Option<Arc<[u8]>>,
}

impl StageSlideRenderer {
    pub fn clear(&mut self) {
        self.fingerprint.clear();
        self.plan = None;
        self.backdrop = None;
        self.cache = video::ScreenCache::default();
        self.last_screen_idx = None;
        self.last_bmp = None;
    }

    /// Renders the song's exact karaoke slide at `time` (seconds) downsampled by `scale_div`.
    /// Returns `Some(Arc<[u8]>)` BMP bytes (reusing the same `Arc` when the screen index did not change).
    pub fn render_at(
        &mut self,
        song: &Song,
        duration: f64,
        time: f64,
        scale_div: usize,
        in_memory_ai_png: Option<&[u8]>,
    ) -> Option<Arc<[u8]>> {
        let resolved = SongTheme::default().for_song(song);
        let dur = duration.max(song.duration.unwrap_or(30.0)).max(1.0);
        let fp = slide_fingerprint(song, &resolved, dur, in_memory_ai_png.map(|b| b.len()));

        if self.fingerprint != fp {
            let script = video::generate_ass_subtitles(song, dur, &resolved);
            let plan = video::ScreenPlan::new(&script);
            let bg_img = if background::kind_of(song) == background::Kind::Ai {
                if let Some(png_bytes) = in_memory_ai_png {
                    background::decode(png_bytes)
                        .ok()
                        .map(|(w, h, rgb)| background::Image {
                            rgb: background::fit_to_slide(w, h, &rgb),
                        })
                } else {
                    background::render(song, &resolved)
                }
            } else {
                background::render(song, &resolved)
            };
            let backdrop = video::backdrop(&resolved, bg_img);
            self.fingerprint = fp;
            self.plan = Some(plan);
            self.backdrop = Some(backdrop);
            self.cache = video::ScreenCache::default();
            self.last_screen_idx = None;
            self.last_bmp = None;
        }

        let plan = self.plan.as_ref()?;
        if plan.count() == 0 {
            return None;
        }
        let backdrop = self.backdrop.as_ref()?;

        // Find active screen index i where times[i] <= time < times[i + 1]
        let idx = match plan.times.binary_search_by(|probe| probe.total_cmp(&time)) {
            Ok(i) => i.min(plan.count() - 1),
            Err(i) => i.saturating_sub(1).min(plan.count() - 1),
        };

        if self.last_screen_idx == Some(idx) && self.last_scale_div == scale_div {
            if let Some(bmp) = &self.last_bmp {
                return Some(Arc::clone(bmp));
            }
        }

        let frame = plan.render(idx, backdrop, &mut self.cache).ok()?;
        let bmp = encode_bmp_rgb_downsampled(
            background::WIDTH,
            background::HEIGHT,
            &frame.rgb,
            scale_div,
        );
        self.last_screen_idx = Some(idx);
        self.last_scale_div = scale_div;
        self.last_bmp = Some(Arc::clone(&bmp));
        Some(bmp)
    }
}

fn slide_fingerprint(
    song: &Song,
    theme: &SongTheme,
    duration: f64,
    in_memory_ai_len: Option<usize>,
) -> String {
    let mut s = format!(
        "{}|{}|{}|{:.1}|{}|{}|{}|{}|{:?}|{:?}|{:?}",
        song.id,
        song.title(),
        song.artist(),
        duration,
        theme.bg_color,
        theme.text_color,
        theme.title_color,
        theme.text_bg_color.as_deref().unwrap_or(""),
        background::cache_key(song, theme),
        song.highlight_color,
        in_memory_ai_len
    );
    for v in &song.verses {
        s.push('|');
        s.push_str(v.text());
        s.push(':');
        if let Some(st) = v.start_time {
            s.push_str(&format!("{:.2}", st));
        }
        s.push('-');
        if let Some(et) = v.end_time {
            s.push_str(&format!("{:.2}", et));
        }
        if let Some(lines) = &v.lines {
            for l in lines {
                if let Some(words) = &l.words {
                    for w in words {
                        s.push(',');
                        s.push_str(w.text.as_deref().unwrap_or(""));
                        s.push('@');
                        if let Some(ws) = w.start_time {
                            s.push_str(&format!("{:.2}", ws));
                        }
                        if let Some(we) = w.end_time {
                            s.push_str(&format!("-{:.2}", we));
                        }
                    }
                }
            }
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bmp_encoders_produce_valid_top_down_32bit_bmp() {
        let rgb = vec![10u8, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120];
        let bmp = encode_bmp_rgb_top_down(2, 2, &rgb);
        assert_eq!(&bmp[0..2], b"BM");
        assert_eq!(bmp.len(), 54 + 2 * 2 * 4);
        // First pixel (10, 20, 30) -> BGRA (30, 20, 10, 255)
        assert_eq!(&bmp[54..58], &[30, 20, 10, 255]);

        let bgra = vec![30u8, 20, 10, 0, 60, 50, 40, 128];
        let bmp2 = encode_bmp_bgra_top_down(2, 1, &bgra, 8);
        assert_eq!(&bmp2[54..62], &[30, 20, 10, 255, 60, 50, 40, 255]);
    }

    #[test]
    fn backdrop_bmp_renders_aurora_and_caches() {
        let song = Song {
            theme: Some("aurora".into()),
            ..Song::default()
        };
        let b1 = render_song_backdrop_bmp(&song, 4, None).unwrap();
        let b2 = render_song_backdrop_bmp(&song, 4, None).unwrap();
        assert!(Arc::ptr_eq(&b1, &b2));
        assert_eq!(&b1[0..2], b"BM");
        assert_eq!(b1.len(), 54 + 480 * 270 * 4);
    }
}
