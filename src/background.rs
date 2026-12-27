//! Slide and video backgrounds chosen per song: blank (the performance's background color), Aurora Glow, Spotlight
//! Stage, or an AI-generated picture.
//!
//! Aurora and Spotlight are drawn here from the show's colors (so they follow a custom palette) at 1920x1080.
//! An AI picture is stored at its native 16:9 resolution (`background.jpg` or `background.png`, e.g. 2720x1530 2K):
//! PowerPoint embeds those bytes directly at full resolution (`ai_media`), while `render` decodes and downscales it
//! to 1920x1080 RGB for the video pipeline.

use std::path::PathBuf;

use crate::song::Song;
use crate::theme::{hex_to_rgb, Theme};

pub const WIDTH: usize = 1920;
pub const HEIGHT: usize = 1080;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Blank,
    Aurora,
    Spotlight,
    Ai,
}

/// The song's chosen theme (the `theme` field); anything unknown or missing is blank.
pub fn kind_of(song: &Song) -> Kind {
    match song.theme.as_deref().unwrap_or("blank") {
        "aurora" => Kind::Aurora,
        "spotlight" => Kind::Spotlight,
        "ai" => Kind::Ai,
        _ => Kind::Blank,
    }
}

/// The color Aurora Glow's clouds are made from: the song's own `glow_color`, else its title color.
fn glow_color(song: &Song, theme: &Theme) -> String {
    match song.glow_color.as_deref() {
        Some(c) if crate::theme::is_hex_color(c) => c.to_uppercase(),
        _ => theme.title_color.clone(),
    }
}

fn light_text(theme: &Theme) -> bool {
    luminance(to_f(hex_to_rgb(&theme.text_color))) >= 0.5
}

/// How bright Spotlight Stage's stage is, in percent of the background color: 100 is the color itself, less is darker
/// (toward black), more is lighter (toward white). Unset it is 45 for light text and 150 for dark text.
fn stage_brightness(song: &Song, theme: &Theme) -> f32 {
    match song.stage_brightness {
        Some(v) if (0.0..=200.0).contains(&v) => v as f32,
        _ => {
            if light_text(theme) {
                45.0
            } else {
                150.0
            }
        }
    }
}

/// The color Spotlight Stage's light is made from: the song's own `light_color`, else its title color.
fn light_color(song: &Song, theme: &Theme) -> String {
    match song.light_color.as_deref() {
        Some(c) if crate::theme::is_hex_color(c) => c.to_uppercase(),
        _ => theme.title_color.clone(),
    }
}

/// Where a song's AI background is stored.
pub fn ai_file(song_id: &str) -> PathBuf {
    crate::storage::background_path(song_id)
}

/// The song's stored AI background as `(file_ext, mime_type, raw_bytes)` for direct embedding in PowerPoint
/// at its native resolution (no downscaling or re-encoding).
pub fn ai_media(song_id: &str) -> Option<(&'static str, &'static str, Vec<u8>)> {
    let bytes = std::fs::read(ai_file(song_id)).ok()?;
    let (ext, mime) = image_format(&bytes)?;
    Some((ext, mime, bytes))
}

pub struct Image {
    pub rgb: Vec<u8>,
}

/// A key that is equal for songs whose backgrounds are identical (a deck embeds each picture once).
pub fn cache_key(song: &Song, theme: &Theme) -> Option<String> {
    match kind_of(song) {
        Kind::Blank => None,
        Kind::Aurora => Some(format!(
            "aurora {} {} {}",
            theme.bg_color,
            glow_color(song, theme),
            theme.text_color
        )),
        Kind::Spotlight => Some(format!(
            "spotlight {} {} {} {}",
            theme.bg_color,
            light_color(song, theme),
            theme.text_color,
            stage_brightness(song, theme)
        )),
        Kind::Ai => {
            let id = song.id.as_str();
            let file = ai_file(id);
            let stamp = std::fs::metadata(&file)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            file.exists().then(|| format!("ai {} {}", id, stamp))
        }
    }
}

/// The background picture for a song, or None for a blank one (or an AI one that has no picture).
pub fn render(song: &Song, theme: &Theme) -> Option<Image> {
    match kind_of(song) {
        Kind::Blank => None,
        Kind::Aurora => Some(aurora(theme, &glow_color(song, theme))),
        Kind::Spotlight => Some(spotlight(
            theme,
            &light_color(song, theme),
            stage_brightness(song, theme),
        )),
        Kind::Ai => {
            let bytes = std::fs::read(ai_file(&song.id)).ok()?;
            match decode(&bytes).map(|(w, h, rgb)| fit_to_slide(w, h, &rgb)) {
                Ok(rgb) => Some(Image { rgb }),
                Err(e) => {
                    crate::log::warn(&format!(
                        "The AI background of {} could not be read: {}",
                        song.id, e
                    ));
                    None
                }
            }
        }
    }
}

// ---------------------------------------------------------------- colors

type Rgb = [f32; 3];

fn to_f(c: (u8, u8, u8)) -> Rgb {
    [c.0 as f32 / 255.0, c.1 as f32 / 255.0, c.2 as f32 / 255.0]
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

fn luminance(c: Rgb) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn rgb_to_hsl(c: Rgb) -> (f32, f32, f32) {
    let (max, min) = (c[0].max(c[1]).max(c[2]), c[0].min(c[1]).min(c[2]));
    let l = (max + min) / 2.0;
    if max == min {
        return (0.0, 0.0, l);
    }
    let d = max - min;
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let h = if max == c[0] {
        (c[1] - c[2]) / d + if c[1] < c[2] { 6.0 } else { 0.0 }
    } else if max == c[1] {
        (c[2] - c[0]) / d + 2.0
    } else {
        (c[0] - c[1]) / d + 4.0
    };
    (h * 60.0, s, l)
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> Rgb {
    let h = h.rem_euclid(360.0) / 60.0;
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    [r + m, g + m, b + m]
}

/// A saturated, mid-light version of a color with its hue turned by `shift` degrees (so a show's accent gives a
/// matching palette of glows even when the accent itself is pale or dark).
fn vivid(c: Rgb, shift: f32) -> Rgb {
    let (h, s, _) = rgb_to_hsl(c);
    hsl_to_rgb(h + shift, s.clamp(0.65, 0.95), 0.52)
}

fn to_bytes(c: Rgb) -> [u8; 3] {
    [
        (c[0].clamp(0.0, 1.0) * 255.0).round() as u8,
        (c[1].clamp(0.0, 1.0) * 255.0).round() as u8,
        (c[2].clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

fn paint(f: impl Fn(f32, f32) -> Rgb) -> Image {
    let mut rgb = vec![0u8; WIDTH * HEIGHT * 3];
    for (i, px) in rgb.as_chunks_mut::<3>().0.iter_mut().enumerate() {
        // Both coordinates are in units of the slide's width, so circles stay round
        let (x, y) = (
            (i % WIDTH) as f32 / WIDTH as f32,
            (i / WIDTH) as f32 / WIDTH as f32,
        );
        px.copy_from_slice(&to_bytes(f(x, y)));
    }
    Image { rgb }
}

// ---------------------------------------------------------------- Aurora Glow

/// Soft colored clouds drifting in from the corners over the background color. The middle stays calm for the text.
fn aurora(theme: &Theme, glow: &str) -> Image {
    let base = to_f(hex_to_rgb(&theme.bg_color));
    let title = to_f(hex_to_rgb(glow));
    // (center x, center y, radius, strength, color), in units of the slide's width
    let blobs = [
        (0.10f32, -0.04f32, 0.46f32, 0.62f32, vivid(title, 0.0)),
        (0.97, 0.34, 0.40, 0.58, vivid(title, 70.0)),
        (0.40, 0.66, 0.36, 0.50, vivid(title, 150.0)),
    ];
    paint(|x, y| {
        let mut c = base;
        for (cx, cy, r, strength, color) in blobs {
            let d2 = (x - cx) * (x - cx) + (y - cy) * (y - cy);
            let sigma = r * 0.55;
            c = mix(c, color, strength * (-d2 / (2.0 * sigma * sigma)).exp());
        }
        c
    })
}

// ---------------------------------------------------------------- Spotlight Stage

/// A dark stage lit by a cone of warm light from above, with a pool of light on the floor and a vignette.
fn spotlight(theme: &Theme, light: &str, brightness: f32) -> Image {
    let bg = to_f(hex_to_rgb(&theme.bg_color));
    let title = to_f(hex_to_rgb(light));
    let light_text = light_text(theme);
    // The stage is the background color made darker or lighter by the brightness setting
    let base = if brightness <= 100.0 {
        mix(bg, [0.0; 3], 1.0 - brightness / 100.0)
    } else {
        mix(bg, [1.0; 3], (brightness - 100.0) / 100.0)
    };
    let warm = mix(vivid(title, 0.0), [1.0, 0.93, 0.76], 0.7);
    let lit = if light_text {
        mix(base, vivid(title, 0.0), 0.28)
    } else {
        [1.0; 3]
    };
    let aspect = HEIGHT as f32 / WIDTH as f32;
    paint(|x, y| {
        let mut c = base;
        // The haze around the top of the beam
        let (dx, dy) = ((x - 0.5) / 0.75, (y + 0.08) / 0.75);
        c = mix(
            c,
            lit,
            0.55 * (1.0 - smoothstep(0.0, 1.0, (dx * dx + dy * dy).sqrt())).powf(1.5),
        );
        // The cone: apex just above the top edge, soft sides, fading with distance
        let (ax, ay) = (x - 0.5, y + 0.04 * aspect);
        let angle = ax.atan2(ay).abs().to_degrees();
        let reach = ay / aspect;
        let cone = (1.0 - smoothstep(13.0, 27.0, angle)) * (1.0 - smoothstep(0.15, 1.15, reach));
        c = mix(c, warm, 0.24 * cone);
        // The pool of light on the floor
        let (fx, fy) = ((x - 0.5) / 0.55, (y - 1.06 * aspect) / (0.16 * aspect));
        c = mix(c, warm, 0.32 * (-(fx * fx + fy * fy) * 1.6).exp());
        // Vignette
        let (vx, vy) = ((x - 0.5) / 0.5, (y - 0.5 * aspect) / (0.5 * aspect));
        let edge = smoothstep(0.7, 1.45, (vx * vx + vy * vy).sqrt());
        mix(
            c,
            if light_text { [0.0; 3] } else { base },
            if light_text { 0.45 * edge } else { 0.0 },
        )
    })
}

// ---------------------------------------------------------------- pictures

/// `(extension, mime_type)` of a PNG or JPEG picture from its magic bytes.
pub fn image_format(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        Some(("png", "image/png"))
    } else if bytes.starts_with(&[0xFF, 0xD8]) {
        Some(("jpeg", "image/jpeg"))
    } else {
        None
    }
}

/// PNG bytes of an RGB image of arbitrary dimensions.
pub(crate) fn to_png_sized(w: usize, h: usize, rgb: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, w as u32, h as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_filter(png::Filter::Sub);
        let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
        writer.write_image_data(rgb).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

/// PNG bytes of a WIDTH x HEIGHT RGB image.
pub fn to_png(rgb: &[u8]) -> Result<Vec<u8>, String> {
    to_png_sized(WIDTH, HEIGHT, rgb)
}

/// Pixels (width, height, RGB) of a PNG or JPEG picture.
pub fn decode(bytes: &[u8]) -> Result<(usize, usize, Vec<u8>), String> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; reader.output_buffer_size().ok_or("picture too large")?];
        let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
        let data = &buf[..info.buffer_size()];
        let (w, h) = (info.width as usize, info.height as usize);
        let rgb: Vec<u8> = match info.color_type {
            png::ColorType::Rgb => data.to_vec(),
            png::ColorType::Rgba => data
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|p| [p[0], p[1], p[2]])
                .collect(),
            png::ColorType::Grayscale => data.iter().flat_map(|&g| [g, g, g]).collect(),
            png::ColorType::GrayscaleAlpha => data
                .as_chunks::<2>()
                .0
                .iter()
                .flat_map(|p| [p[0], p[0], p[0]])
                .collect(),
            png::ColorType::Indexed => return Err("unexpected palette picture".into()),
        };
        return Ok((w, h, rgb));
    }
    if bytes.starts_with(&[0xFF, 0xD8]) {
        let mut decoder = jpeg_decoder::Decoder::new(std::io::Cursor::new(bytes));
        let pixels = decoder.decode().map_err(|e| e.to_string())?;
        let info = decoder.info().ok_or("unreadable JPEG")?;
        let rgb = match info.pixel_format {
            jpeg_decoder::PixelFormat::RGB24 => pixels,
            jpeg_decoder::PixelFormat::L8 => pixels.iter().flat_map(|&g| [g, g, g]).collect(),
            _ => return Err("unsupported JPEG color format".into()),
        };
        return Ok((info.width as usize, info.height as usize, rgb));
    }
    Err("the picture is not a PNG or JPEG".into())
}

/// The picture cropped in the middle to 16:9 and resized (bilinear) to the slide size.
pub fn fit_to_slide(w: usize, h: usize, rgb: &[u8]) -> Vec<u8> {
    if w == WIDTH && h == HEIGHT {
        return rgb.to_vec();
    }
    // Cover: scale until both sides are filled, then take the middle
    let scale = (WIDTH as f32 / w as f32).max(HEIGHT as f32 / h as f32);
    let (off_x, off_y) = (
        (w as f32 * scale - WIDTH as f32) / 2.0,
        (h as f32 * scale - HEIGHT as f32) / 2.0,
    );
    let mut out = vec![0u8; WIDTH * HEIGHT * 3];
    for y in 0..HEIGHT {
        let sy = ((y as f32 + 0.5 + off_y) / scale - 0.5).clamp(0.0, (h - 1) as f32);
        let (y0, fy) = (sy.floor() as usize, sy.fract());
        let y1 = (y0 + 1).min(h - 1);
        for x in 0..WIDTH {
            let sx = ((x as f32 + 0.5 + off_x) / scale - 0.5).clamp(0.0, (w - 1) as f32);
            let (x0, fx) = (sx.floor() as usize, sx.fract());
            let x1 = (x0 + 1).min(w - 1);
            for c in 0..3 {
                let p = |xx: usize, yy: usize| rgb[(yy * w + xx) * 3 + c] as f32;
                let top = p(x0, y0) * (1.0 - fx) + p(x1, y0) * fx;
                let bottom = p(x0, y1) * (1.0 - fx) + p(x1, y1) * fx;
                out[(y * WIDTH + x) * 3 + c] = (top * (1.0 - fy) + bottom * fy).round() as u8;
            }
        }
    }
    out
}

/// Center-crop an RGB image to exact 16:9 at its native resolution (no scaling).
fn crop_to_16_9(w: usize, h: usize, rgb: &[u8]) -> (usize, usize, Vec<u8>) {
    let target = WIDTH as f64 / HEIGHT as f64;
    let actual = w as f64 / h as f64;
    if (actual - target).abs() / target <= 0.01 {
        return (w, h, rgb.to_vec());
    }
    if actual > target {
        let cw = ((h as f64 * target).round() as usize).clamp(1, w);
        let x0 = (w - cw) / 2;
        let mut out = Vec::with_capacity(cw * h * 3);
        for y in 0..h {
            let row = (y * w + x0) * 3;
            out.extend_from_slice(&rgb[row..row + cw * 3]);
        }
        (cw, h, out)
    } else {
        let ch = ((w as f64 / target).round() as usize).clamp(1, h);
        let y0 = (h - ch) / 2;
        let start = y0 * w * 3;
        let end = (y0 + ch) * w * 3;
        (w, ch, rgb[start..end].to_vec())
    }
}

/// Validate a PNG or JPEG background and ensure it is 16:9, preserving its native resolution and format.
/// Images already within 1% of 16:9 (such as 2720x1530 2K JPEGs from Nano Banana 3) are returned untouched
/// with zero re-encoding or downscaling; non-16:9 images are center-cropped to 16:9 at native resolution.
pub fn normalize_image(bytes: &[u8]) -> Result<(&'static str, Vec<u8>), String> {
    let (w, h, rgb) = decode(bytes)?;
    if w == 0 || h == 0 {
        return Err("the picture is empty".into());
    }
    let target = WIDTH as f64 / HEIGHT as f64;
    let actual = w as f64 / h as f64;
    if (actual - target).abs() / target <= 0.01 {
        if let Some((_, mime)) = image_format(bytes) {
            return Ok((mime, bytes.to_vec()));
        }
    }
    let (cw, ch, cropped) = crop_to_16_9(w, h, &rgb);
    Ok(("image/png", to_png_sized(cw, ch, &cropped)?))
}

/// A PNG or JPEG as a 16:9, 1920x1080 PNG.
pub fn normalize_to_png(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let (w, h, rgb) = decode(bytes)?;
    if w == 0 || h == 0 {
        return Err("the picture is empty".into());
    }
    to_png(&fit_to_slide(w, h, &rgb))
}

/// Bilinear resize of an RGB buffer to `(dst_w, dst_h)`.
pub fn resize_rgb(w: usize, h: usize, rgb: &[u8], dst_w: usize, dst_h: usize) -> Vec<u8> {
    if w == 0 || h == 0 || dst_w == 0 || dst_h == 0 {
        return vec![0u8; dst_w * dst_h * 3];
    }
    if w == dst_w && h == dst_h {
        return rgb.to_vec();
    }
    let sx_scale = w as f32 / dst_w as f32;
    let sy_scale = h as f32 / dst_h as f32;
    let mut out = vec![0u8; dst_w * dst_h * 3];
    for y in 0..dst_h {
        let sy = ((y as f32 + 0.5) * sy_scale - 0.5).clamp(0.0, (h - 1) as f32);
        let (y0, fy) = (sy.floor() as usize, sy.fract());
        let y1 = (y0 + 1).min(h - 1);
        for x in 0..dst_w {
            let sx = ((x as f32 + 0.5) * sx_scale - 0.5).clamp(0.0, (w - 1) as f32);
            let (x0, fx) = (sx.floor() as usize, sx.fract());
            let x1 = (x0 + 1).min(w - 1);
            for c in 0..3 {
                let p = |xx: usize, yy: usize| rgb[(yy * w + xx) * 3 + c] as f32;
                let top = p(x0, y0) * (1.0 - fx) + p(x1, y0) * fx;
                let bottom = p(x0, y1) * (1.0 - fx) + p(x1, y1) * fx;
                out[(y * dst_w + x) * 3 + c] = (top * (1.0 - fy) + bottom * fy).round() as u8;
            }
        }
    }
    out
}

/// Dimensions (width, height) of a PNG or JPEG without needing to keep the decoded pixels.
pub fn image_dimensions(bytes: &[u8]) -> Result<(usize, usize), String> {
    let (w, h, _) = decode(bytes)?;
    if w == 0 || h == 0 {
        return Err("the picture is empty".into());
    }
    Ok((w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme() -> Theme {
        Theme::default()
    }

    #[test]
    fn unknown_themes_are_blank() {
        let mut song = Song::default();
        assert_eq!(kind_of(&song), Kind::Blank);
        song.theme = Some("aurora".into());
        assert_eq!(kind_of(&song), Kind::Aurora);
        song.theme = Some("nonsense".into());
        assert_eq!(kind_of(&song), Kind::Blank);
    }

    #[test]
    fn procedural_backgrounds_keep_the_middle_calm_and_dark() {
        for img in [
            aurora(&theme(), &theme().title_color),
            spotlight(&theme(), &theme().title_color, 45.0),
        ] {
            assert_eq!(img.rgb.len(), WIDTH * HEIGHT * 3);
            // Light text must stay readable: the middle of the slide is dark
            let mid = (HEIGHT / 2 * WIDTH + WIDTH / 2) * 3;
            let lum: u32 = img.rgb[mid..mid + 3].iter().map(|&v| v as u32).sum::<u32>() / 3;
            assert!(lum < 110, "middle too bright: {}", lum);
        }
    }

    #[test]
    fn a_brighter_stage_is_brighter() {
        let mean =
            |img: Image| img.rgb.iter().map(|&v| v as u64).sum::<u64>() / img.rgb.len() as u64;
        let t = theme();
        let (dim, normal, bright) = (
            mean(spotlight(&t, &t.title_color, 20.0)),
            mean(spotlight(&t, &t.title_color, 45.0)),
            mean(spotlight(&t, &t.title_color, 160.0)),
        );
        assert!(
            dim < normal && normal < bright,
            "{} {} {}",
            dim,
            normal,
            bright
        );
        let mut song = Song::default();
        assert_eq!(stage_brightness(&song, &theme()), 45.0);
        song.stage_brightness = Some(120.0);
        assert_eq!(stage_brightness(&song, &theme()), 120.0);
        song.stage_brightness = Some(900.0);
        assert_eq!(stage_brightness(&song, &theme()), 45.0);
    }

    #[test]
    fn spotlight_light_follows_its_own_color_else_the_title() {
        let mut song = Song::default();
        assert_eq!(light_color(&song, &theme()), theme().title_color);
        song.light_color = Some("#ffcc00".into());
        assert_eq!(light_color(&song, &theme()), "#FFCC00");
    }

    #[test]
    fn aurora_glow_follows_its_own_color_else_the_title() {
        let mut song = Song::default();
        assert_eq!(glow_color(&song, &theme()), theme().title_color);
        song.glow_color = Some("#ff00aa".into());
        assert_eq!(glow_color(&song, &theme()), "#FF00AA");
        song.glow_color = Some("nope".into());
        assert_eq!(glow_color(&song, &theme()), theme().title_color);
    }

    #[test]
    fn png_round_trip_and_crop() {
        let rgb = vec![200u8; WIDTH * HEIGHT * 3];
        let png = to_png(&rgb).unwrap();
        let (w, h, back) = decode(&png).unwrap();
        assert_eq!((w, h), (WIDTH, HEIGHT));
        assert_eq!(back, rgb);
        // A square picture is cropped to the slide's shape
        let square = vec![90u8; 100 * 100 * 3];
        assert_eq!(fit_to_slide(100, 100, &square).len(), WIDTH * HEIGHT * 3);
    }

    #[test]
    fn normalize_image_preserves_native_16_9_and_crops_other_ratios_without_downscaling() {
        // 2720x1530 (2K 16:9) PNG stays at exact 2720x1530 untouched
        let w2k = 2720usize;
        let h2k = 1530usize;
        let png_2k = to_png_sized(w2k, h2k, &vec![42u8; w2k * h2k * 3]).unwrap();
        let (mime, kept) = normalize_image(&png_2k).unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!(kept, png_2k);

        // Non-16:9 (1600x1600 square) is center-cropped to 1600x900, not resized to 1920x1080
        let sq = to_png_sized(1600, 1600, &vec![80u8; 1600 * 1600 * 3]).unwrap();
        let (mime, cropped) = normalize_image(&sq).unwrap();
        assert_eq!(mime, "image/png");
        let (cw, ch, _) = decode(&cropped).unwrap();
        assert_eq!((cw, ch), (1600, 900));
    }
}
