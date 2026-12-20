//! Karaoke videos (the Python app's video_generator.py), without FFmpeg.
//!
//! The layout is still described as an ASS subtitle script on a 1280x720 canvas, built exactly as before; this module
//! then draws it itself the way libass drew it (Arial via HarfBuzz-style shaping, left-to-right base direction,
//! outline and shadow, scaled to 1920x1080), encodes H.264 with OpenH264 and AAC with FDK, and writes the MP4.
//!
//! The picture changes only when a subtitle appears or disappears, so each distinct screen is drawn once. The video
//! has a constant frame rate (plays everywhere); a variable frame rate was dropped because most players run the held
//! frames together.
//!
//! Every screen is drawn over the same backdrop: the background color with music notes in the side margins (`notes.rs`).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::audio::{self, AacEncoder};
use crate::background;
use crate::config::paths;
use crate::h264;
use crate::mp4::{self, OutSample, OutTrack};
use crate::notes::{self, Seg};
use crate::py::{self, Dict};
use crate::scroll::{self, ScrollPlan};
use crate::slides::{self, CustomSlide, ResolvedItem, VideoSlideDurations};
use crate::song::{Song, Verse};
use crate::storage::{self, detect_language};
use crate::text_fit::{fit_font_size, line_height_em};
use crate::theme::{hex_to_rgb, resolve_theme, Theme};

pub const VIDEO_W: f64 = 1280.0; // the canvas the layout is designed on (also the subtitle script size)
pub const VIDEO_H: f64 = 720.0;
pub const OUTPUT_W: usize = 1920; // size of the rendered video; the canvas is scaled up to it
pub const OUTPUT_H: usize = 1080;
// Screen regions (px): title strip at top, next-verse preview at bottom, verse fills the middle
const HEADER_MARGIN_X: i64 = 40;
const HEADER_MARGIN_TOP: i64 = 30;
const HEADER_HEIGHT: f64 = 90.0;
const VERSE_MARGIN_X: i64 = 70;
const VERSE_HEIGHT: f64 = 460.0;
const NEXT_FONT_SIZE: i64 = 30;
const NEXT_MARGIN_BOTTOM: i64 = 40;
const MAX_HEADER_SIZE: f64 = 72.0;
const MAX_VERSE_SIZE: f64 = 160.0;
const MIN_VERSE_SIZE: i64 = 24;
pub const MIN_FRAME_RATE: f64 = 1.0;
pub const MAX_FRAME_RATE: f64 = 30.0;
/// Used when nothing is specified
pub const DEFAULT_FRAME_RATE: f64 = 20.0;

/// A constant rate in frames per second within the allowed range.
pub fn check_frame_rate(frame_rate: f64) -> Result<f64, String> {
    if (MIN_FRAME_RATE..=MAX_FRAME_RATE).contains(&frame_rate) {
        Ok(frame_rate)
    } else {
        Err(format!(
            "קצב הפריימים חייב להיות בין {} ל-{} פריימים לשנייה",
            MIN_FRAME_RATE as i64, MAX_FRAME_RATE as i64
        ))
    }
}

// ---------------------------------------------------------------- the subtitle script (as the Python app wrote it)

/// Seconds as an ASS timestamp H:MM:SS.cs
pub fn format_ass_time(seconds: f64) -> String {
    let h = (seconds / 3600.0).floor() as i64;
    let m = ((seconds % 3600.0) / 60.0).floor() as i64;
    let mut s = (seconds % 60.0).floor() as i64;
    let mut cs = py::round_int((seconds - seconds.trunc()) * 100.0);
    if cs >= 100 {
        s += 1;
        cs -= 100;
    }
    format!("{}:{:02}:{:02}.{:02}", h, m, s, cs)
}

/// #RRGGBB as ASS &HAABBGGRR (alpha 0 = opaque, 255 = transparent).
/// Dark text gets a thin outline of its own color and no shadow: the normal outline and shadow merge with the letters and
/// clog them.
fn is_dark(hex: &str) -> bool {
    let (r, g, b) = hex_to_rgb(hex);
    0.2126 * r as f64 + 0.7152 * g as f64 + 0.0722 * (b as f64) < 128.0
}

fn ass_color(hex: &str, alpha: u8) -> String {
    let (r, g, b) = hex_to_rgb(hex);
    format!("&H{:02X}{:02X}{:02X}{:02X}", alpha, b, g, r)
}

/// Largest ASS Fontsize at which every block of lines fits the box. libass treats Fontsize as the font's line
/// height (ascent + descent), not its em size, so fit in em units and convert.
fn fit_ass_font_size(
    blocks: &[Vec<String>],
    box_width: f64,
    box_height: f64,
    max_size: f64,
) -> i64 {
    let lh = line_height_em();
    let em = fit_font_size(blocks, box_width, box_height, lh, max_size / lh);
    (em * lh) as i64
}

/// The karaoke ramps of a verse that has timed lines (`lines`, as AI line timing stores them): per word (per line where
/// words are not timed) (start, end, letters before it, its letters). The word is colored letter by letter from its start
/// to its end. None when the verse has no usable line timing: it must match the verse's current text line by line, so a
/// verse whose text was edited afterwards is shown plainly.
pub(crate) fn karaoke_steps(verse: &Verse) -> Option<Vec<(f64, f64, usize, usize)>> {
    let timed = verse.lines.as_ref()?;
    let shown = verse.text_lines();
    if timed.len() != shown.len() || timed.is_empty() {
        return None;
    }
    let letters = |s: &str| s.chars().filter(|c| !c.is_whitespace()).count();
    let same = |a: &str, b: &str| a.split_whitespace().eq(b.split_whitespace());
    let mut steps: Vec<(f64, f64, usize, usize)> = Vec::new();
    let mut total = 0;
    for (line, text) in timed.iter().zip(&shown) {
        if !same(line.text.as_deref()?, text) {
            return None;
        }
        let words = line.words.as_ref().filter(|w| !w.is_empty());
        // Compared without spaces: words of a language written without them (Japanese) are single characters
        let words_match = words.is_some_and(|w| {
            w.iter()
                .filter_map(|x| x.text.as_deref())
                .flat_map(str::chars)
                .filter(|c| !c.is_whitespace())
                .eq(text.chars().filter(|c| !c.is_whitespace()))
        });
        if let (Some(words), true) = (words, words_match) {
            for w in words {
                let n = letters(w.text.as_deref()?);
                let start = w.start_time?;
                let end = w.end_time.unwrap_or(start);
                steps.push((start, end.max(start), total, n));
                total += n;
            }
        } else {
            let n = letters(text);
            let start = line.start_time?;
            let end = line.end_time.unwrap_or(start);
            steps.push((start, end.max(start), total, n));
            total += n;
        }
    }
    steps.windows(2).all(|w| w[1].0 >= w[0].0).then_some(steps)
}

/// Letters colored at time t (fractional while a word is being sung).
fn sung_at(steps: &[(f64, f64, usize, usize)], t: f64) -> f64 {
    let Some(&(start, end, before, n)) = steps.iter().rev().find(|s| s.0 <= t) else {
        return 0.0;
    };
    let done = if end > start {
        ((t - start) / (end - start)).clamp(0.0, 1.0)
    } else {
        1.0
    };
    before as f64 + n as f64 * done
}

/// Seconds between the screens of a word being colored in (one video frame at the karaoke frame rate).
const KARAOKE_STEP: f64 = 1.0 / KARAOKE_FRAME_RATE;

/// How long before its first word a verse's slide appears, at most.
pub const SLIDE_LEAD_SECONDS: f64 = 3.0;
/// Silence kept between the last word of a verse and the next verse's slide appearing.
const SLIDE_LEAD_MARGIN: f64 = 0.15;

/// When the voice is done with a verse: the end of its last timed word (or line), else its `end_time`.
fn sung_until(v: &Verse) -> Option<f64> {
    let start = v.start();
    let from_words = karaoke_steps(v).and_then(|_| {
        let line = v.lines.as_ref()?.last()?;
        let word = line
            .words
            .as_ref()
            .and_then(|w| w.last())
            .and_then(|w| w.end_time);
        word.or(line.end_time)
    });
    from_words.or_else(|| v.end()).filter(|&e| e > start)
}

/// When each slide appears, for verses sorted by start: up to `SLIDE_LEAD_SECONDS` before the verse's first word, but never
/// before the previous verse has been sung out (plus a small margin). A verse that follows one whose end is unknown
/// appears exactly at its start.
pub fn slide_starts(verses: &[Verse]) -> Vec<f64> {
    let mut shown: Vec<f64> = Vec::with_capacity(verses.len());
    for (i, v) in verses.iter().enumerate() {
        let start = v.start().max(0.0);
        let earliest = match i {
            0 => 0.0,
            _ => sung_until(&verses[i - 1])
                .map_or(start, |e| e + SLIDE_LEAD_MARGIN)
                .max(shown[i - 1]),
        };
        shown.push((start - SLIDE_LEAD_SECONDS).max(earliest).min(start));
    }
    shown
}

/// The Advanced SubStation Alpha script describing the whole song.
pub fn generate_ass_subtitles(song: &Song, total_duration: f64, theme: &Theme) -> String {
    let title = song.title();
    let artist = song.artist();
    let mut verses: Vec<Verse> = song
        .verses
        .iter()
        .filter(|v| v.is_timed())
        .cloned()
        .collect();
    verses.sort_by(|a, b| {
        a.start()
            .partial_cmp(&b.start())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let header_text = if artist.is_empty() {
        title.to_string()
    } else {
        format!("{} - {}", title, artist)
    };

    // One font size for the whole song: the largest at which its longest verse still fits
    let header_size = fit_ass_font_size(
        &[vec![header_text.clone()]],
        VIDEO_W - 2.0 * HEADER_MARGIN_X as f64,
        HEADER_HEIGHT,
        MAX_HEADER_SIZE,
    );
    let blocks: Vec<Vec<String>> = verses.iter().map(Verse::text_lines).collect();
    let verse_size = MIN_VERSE_SIZE.max(fit_ass_font_size(
        &blocks,
        VIDEO_W - 2.0 * VERSE_MARGIN_X as f64,
        VERSE_HEIGHT,
        MAX_VERSE_SIZE,
    ));

    let title_col = ass_color(&theme.title_color, 0);
    let highlight_col = ass_color(&crate::theme::highlight_color(song, &theme.text_color), 0);
    let text_col = ass_color(&theme.text_color, 0);
    // Next-verse preview: text color, partly transparent so it reads as secondary
    let next_col = ass_color(&theme.text_color, 0x70);

    // (outline color, outline width, shadow) per text color
    let look = |color: &str, outline: u32, shadow: u32| {
        if is_dark(color) {
            ("&H00000000", 1, 0)
        } else {
            ("&H00000000", outline, shadow)
        }
    };
    let (header_outline, header_border, header_shadow) = look(&theme.title_color, 2, 1);
    let (next_outline, next_border, next_shadow) = look(&theme.text_color, 2, 1);
    let (verse_outline, verse_border, verse_shadow) = look(&theme.text_color, 3, 2);

    let mut lines = vec![
        "[Script Info]".to_string(),
        "Title: Karaoke Video".into(),
        "ScriptType: v4.00+".into(),
        "WrapStyle: 0".into(),
        "ScaledBorderAndShadow: yes".into(),
        format!("PlayResX: {}", VIDEO_W as i64),
        format!("PlayResY: {}", VIDEO_H as i64),
    ];
    // Not part of ASS: a private line read back by `parse_script` (a box behind the text; absent = transparent)
    if let Some(c) = &theme.text_bg_color {
        lines.push(format!("TextBackground: {}", ass_color(c, 0)));
    }
    lines.extend([
        String::new(),
        "[V4+ Styles]".into(),
        "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding".into(),
        // Title at the top center
        format!("Style: Header,Arial,{},{},&H00000000,{},&H80000000,1,0,0,0,100,100,0,0,1,{},{},8,{},{},{},1", header_size, title_col, header_outline, header_border, header_shadow, HEADER_MARGIN_X, HEADER_MARGIN_X, HEADER_MARGIN_TOP),
        // Active verse: centered, as large as fits, with a dark outline
        format!("Style: ActiveVerse,Arial,{},{},{},{},&HA0000000,1,0,0,0,100,100,0,0,1,{},{},5,{},{},0,1", verse_size, text_col, highlight_col, verse_outline, verse_border, verse_shadow, VERSE_MARGIN_X, VERSE_MARGIN_X),
        // Next verse preview: bottom, smaller, faded text color
        format!("Style: NextVerse,Arial,{},{},&H00000000,{},&HA0000000,0,0,0,0,100,100,0,0,1,{},{},2,{},{},{},1", NEXT_FONT_SIZE, next_col, next_outline, next_border, next_shadow, VERSE_MARGIN_X, VERSE_MARGIN_X, NEXT_MARGIN_BOTTOM),
        String::new(),
        "[Events]".into(),
        "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text".into(),
        // Persistent title at top for the whole song
        format!("Dialogue: 0,0:00:00.00,{},Header,,0,0,0,,{}", format_ass_time(total_duration), header_text),
    ]);

    let shown = slide_starts(&verses);
    for (idx, v) in verses.iter().enumerate() {
        let start = v.start().max(0.0);
        let show = shown[idx];
        // End: until the next verse starts, or end_time, or start + 6s
        let end_time = v.end();
        let end = match end_time {
            // The last verse stays until the end of the song
            _ if idx + 1 == verses.len() && total_duration > start => total_duration,
            Some(e) if e > start => e,
            _ if idx + 1 < verses.len() => {
                let next = &verses[idx + 1];
                let next_start = next.start_time.filter(|t| *t != 0.0).unwrap_or(start + 5.0);
                (start + 1.0).max(next_start - 0.2)
            }
            _ => total_duration.min(start + 6.0),
        };
        // The next slide may appear before this verse's end: make room for it
        let end = shown
            .get(idx + 1)
            .map_or(end, |&next| end.min(next))
            .max(show);
        let formatted = v.text_lines().join("\\N");
        let (start_s, end_s) = (format_ass_time(show), format_ass_time(end));
        match karaoke_steps(v) {
            // Karaoke: the verse is shown in steps of one frame, the sung part growing letter by letter inside each word
            Some(steps) => {
                let mut at = show;
                let mut current = 0.0;
                let mut t = show;
                while t < end - 0.005 {
                    let next = (t + KARAOKE_STEP).min(end);
                    let value = sung_at(&steps, (t + next) / 2.0);
                    // Frames showing the same thing are one event
                    if (value - current).abs() > 1e-9 {
                        if t > at + 0.005 {
                            lines.push(format!(
                                "Dialogue: 1,{},{},ActiveVerse,,0,0,0,,{{\\hl {:.3}}}{}",
                                format_ass_time(at),
                                format_ass_time(t),
                                current,
                                formatted
                            ));
                            at = t;
                        }
                        current = value;
                    }
                    t = next;
                }
                lines.push(format!(
                    "Dialogue: 1,{},{},ActiveVerse,,0,0,0,,{{\\hl {:.3}}}{}",
                    format_ass_time(at),
                    format_ass_time(end),
                    current,
                    formatted
                ));
            }
            None => lines.push(format!(
                "Dialogue: 1,{},{},ActiveVerse,,0,0,0,,{}",
                start_s, end_s, formatted
            )),
        }
        if idx + 1 < verses.len() {
            let next_lines = verses[idx + 1].text_lines();
            let first_line = next_lines.first().cloned().unwrap_or_default();
            let label = if detect_language(&first_line) == "he" {
                "הבא: "
            } else {
                "Next: "
            };
            lines.push(format!(
                "Dialogue: 0,{},{},NextVerse,,0,0,0,,{}{}",
                start_s, end_s, label, first_line
            ));
        }
    }
    lines.join("\n")
}

/// Seconds from an ASS timestamp (H:MM:SS.cs).
fn parse_ass_time(stamp: &str) -> f64 {
    let mut parts = stamp.splitn(3, ':');
    let h: f64 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0.0);
    let m: f64 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0.0);
    let s: f64 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0.0);
    h * 3600.0 + m * 60.0 + s
}

// ---------------------------------------------------------------- the script, read back

#[derive(Clone)]
struct Style {
    name: String,
    size: f64,
    bold: bool,
    /// (r, g, b, ass alpha) for primary, outline and back (shadow) colors
    primary: (u8, u8, u8, u8),
    /// Karaoke: the color of the part of the text that has been sung
    secondary: (u8, u8, u8, u8),
    outline_color: (u8, u8, u8, u8),
    back: (u8, u8, u8, u8),
    outline: f64,
    shadow: f64,
    alignment: u8,
    margin_l: f64,
    margin_r: f64,
    margin_v: f64,
    /// Box drawn behind each line of text (the script's `TextBackground:` line); none = transparent
    text_box: Option<(u8, u8, u8, u8)>,
}

struct Event {
    layer: i64,
    order: usize,
    start: f64,
    end: f64,
    style: usize,
    text: String,
}

fn parse_color(s: &str) -> (u8, u8, u8, u8) {
    let v =
        u32::from_str_radix(s.trim_start_matches("&H").trim_start_matches("&h"), 16).unwrap_or(0);
    (
        (v & 0xFF) as u8,
        ((v >> 8) & 0xFF) as u8,
        ((v >> 16) & 0xFF) as u8,
        ((v >> 24) & 0xFF) as u8,
    )
}

fn parse_script(script: &str) -> (Vec<Style>, Vec<Event>) {
    let mut styles = Vec::new();
    let mut events = Vec::new();
    let mut text_box = None;
    for line in script.lines() {
        if let Some(rest) = line.strip_prefix("Style: ") {
            let f: Vec<&str> = rest.split(',').collect();
            if f.len() < 23 {
                continue;
            }
            let num = |i: usize| f[i].trim().parse::<f64>().unwrap_or(0.0);
            styles.push(Style {
                name: f[0].to_string(),
                size: num(2),
                bold: f[7].trim() != "0",
                primary: parse_color(f[3]),
                secondary: parse_color(f[4]),
                outline_color: parse_color(f[5]),
                back: parse_color(f[6]),
                outline: num(16),
                shadow: num(17),
                alignment: num(18) as u8,
                margin_l: num(19),
                margin_r: num(20),
                margin_v: num(21),
                text_box: None,
            });
        } else if let Some(rest) = line.strip_prefix("TextBackground: ") {
            text_box = Some(parse_color(rest.trim()));
        } else if let Some(rest) = line.strip_prefix("Dialogue: ") {
            let f: Vec<&str> = rest.splitn(10, ',').collect();
            if f.len() < 10 {
                continue;
            }
            let style = styles.iter().position(|s| s.name == f[3]).unwrap_or(0);
            events.push(Event {
                layer: f[0].trim().parse().unwrap_or(0),
                order: events.len(),
                start: parse_ass_time(f[1]),
                end: parse_ass_time(f[2]),
                style,
                text: f[9].to_string(),
            });
        }
    }
    for style in &mut styles {
        style.text_box = text_box;
    }
    (styles, events)
}

/// ASS event text as lines: "{...}" override blocks are dropped, \N breaks lines, \n is a space (WrapStyle 0)
/// and \h a non-breaking space.
fn event_lines(text: &str) -> Vec<String> {
    let mut lines = vec![String::new()];
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '{' {
            if let Some(close) = chars[i + 1..].iter().position(|&x| x == '}') {
                i += close + 2;
                continue;
            }
        }
        if c == '\\' && i + 1 < chars.len() {
            match chars[i + 1] {
                'N' => {
                    lines.push(String::new());
                    i += 2;
                    continue;
                }
                'n' => {
                    lines.last_mut().unwrap().push(' ');
                    i += 2;
                    continue;
                }
                'h' => {
                    lines.last_mut().unwrap().push('\u{a0}');
                    i += 2;
                    continue;
                }
                _ => {}
            }
        }
        lines.last_mut().unwrap().push(c);
        i += 1;
    }
    lines
}

// ---------------------------------------------------------------- fonts

pub struct Font {
    data: &'static [u8],
    /// OS/2 usWinAscent / usWinDescent (what libass uses for line metrics, like GDI)
    win_ascent: f64,
    win_descent: f64,
}

impl Font {
    fn load(path: &Path) -> Option<Font> {
        let data: &'static [u8] = Box::leak(std::fs::read(path).ok()?.into_boxed_slice());
        let face = ttf_parser::Face::parse(data, 0).ok()?;
        let (asc, desc) = match face.tables().os2 {
            Some(os2) if os2.windows_ascender() as i32 + os2.windows_descender() as i32 != 0 => (
                os2.windows_ascender() as f64,
                os2.windows_descender().unsigned_abs() as f64,
            ),
            _ => (face.ascender() as f64, (face.descender() as f64).abs()),
        };
        Some(Font {
            data,
            win_ascent: asc,
            win_descent: desc,
        })
    }

    fn face(&self) -> rustybuzz::Face<'static> {
        rustybuzz::Face::from_slice(self.data, 0).expect("font parsed before")
    }
}

fn font_candidates(bold: bool) -> Vec<PathBuf> {
    if bold {
        return crate::text_fit::bold_arial_candidates();
    }
    let windir = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    vec![
        windir.join("Fonts").join("arial.ttf"),
        PathBuf::from("/System/Library/Fonts/Supplemental/Arial.ttf"),
        PathBuf::from("/Library/Fonts/Arial.ttf"),
        PathBuf::from("/usr/share/fonts/truetype/msttcorefonts/Arial.ttf"),
        PathBuf::from("/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf"),
        PathBuf::from("/usr/share/fonts/liberation-sans/LiberationSans-Regular.ttf"),
    ]
}

fn font(bold: bool) -> Result<&'static Font, String> {
    static BOLD: OnceLock<Option<Font>> = OnceLock::new();
    static REGULAR: OnceLock<Option<Font>> = OnceLock::new();
    let cell = if bold { &BOLD } else { &REGULAR };
    cell.get_or_init(|| font_candidates(bold).iter().find_map(|p| Font::load(p)))
        .as_ref()
        .ok_or_else(|| format!("Arial{} font not found", if bold { " Bold" } else { "" }))
}

// ---------------------------------------------------------------- text layout (as libass lays it out)

/// A shaped glyph placed on a line: glyph id and pen x, in font units.
struct Placed {
    glyph: u16,
    x: f64,
    dx: f64,
    dy: f64,
    /// Byte offset in the line's text of the character this glyph starts
    cluster: usize,
}

struct ShapedLine {
    glyphs: Vec<Placed>,
    width: f64,
}

/// Shape one line the way the Python app's libass did: glyphs in logical order, left to right, with no bidirectional
/// reordering (checked against libass output pixel by pixel), kerning off as libass leaves it unless the script asks.
fn shape_line(font: &Font, text: &str) -> ShapedLine {
    let face = font.face();
    let mut glyphs = Vec::new();
    let mut pen = 0.0;
    if text.is_empty() {
        return ShapedLine { glyphs, width: 0.0 };
    }
    let mut buffer = rustybuzz::UnicodeBuffer::new();
    buffer.push_str(text);
    buffer.set_direction(rustybuzz::Direction::LeftToRight);
    let kern_off = [rustybuzz::Feature::new(
        ttf_parser::Tag::from_bytes(b"kern"),
        0,
        ..,
    )];
    let out = rustybuzz::shape(&face, &kern_off, buffer);
    for (info, pos) in out.glyph_infos().iter().zip(out.glyph_positions()) {
        glyphs.push(Placed {
            glyph: info.glyph_id as u16,
            x: pen,
            dx: pos.x_offset as f64,
            dy: pos.y_offset as f64,
            cluster: info.cluster as usize,
        });
        pen += pos.x_advance as f64;
    }
    ShapedLine { glyphs, width: pen }
}

/// Width of a line in font units.
fn line_width(font: &Font, text: &str) -> f64 {
    shape_line(font, text).width
}

/// libass's smart wrapping (WrapStyle 0) for a line wider than the box: break at the last space before the overflow,
/// then move words between neighboring lines while that evens out their lengths.
fn wrap_line(font: &Font, text: &str, max_units: f64) -> Vec<String> {
    if line_width(font, text) <= max_units || !text.contains(' ') {
        return vec![text.to_string()];
    }
    let words: Vec<&str> = text.split(' ').collect();
    // Greedy: a new line starts at the first breakable point after overflow
    let mut breaks: Vec<usize> = Vec::new(); // word index starting each line after the first
    let mut start = 0;
    for i in 1..=words.len() {
        if i == words.len() {
            break;
        }
        let candidate = words[start..=i].join(" ");
        if line_width(font, &candidate) >= max_units {
            breaks.push(i);
            start = i;
        }
    }
    // Rebalance neighboring lines
    let measure = |from: usize, to: usize| line_width(font, &words[from..to].join(" "));
    loop {
        let mut changed = false;
        let mut bounds: Vec<usize> = vec![0];
        bounds.extend(&breaks);
        bounds.push(words.len());
        for k in 0..breaks.len() {
            let (s1, s2, s3) = (bounds[k], bounds[k + 1], bounds[k + 2]);
            if s2 - s1 < 2 {
                continue; // moving the only word would merge lines
            }
            let (l1, l2) = (measure(s1, s2), measure(s2, s3));
            let (n1, n2) = (measure(s1, s2 - 1), measure(s2 - 1, s3));
            if (n1 - n2).abs() < (l1 - l2).abs() {
                breaks[k] -= 1;
                changed = true;
                break;
            }
        }
        if !changed {
            break;
        }
    }
    let mut bounds: Vec<usize> = vec![0];
    bounds.extend(&breaks);
    bounds.push(words.len());
    bounds
        .windows(2)
        .map(|w| words[w[0]..w[1]].join(" "))
        .collect()
}

// ---------------------------------------------------------------- drawing

struct PathSink<'a> {
    pb: &'a mut tiny_skia::PathBuilder,
    x: f32,
    y: f32,
    scale: f32,
}

impl ttf_parser::OutlineBuilder for PathSink<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.pb
            .move_to(self.x + x * self.scale, self.y - y * self.scale);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.pb
            .line_to(self.x + x * self.scale, self.y - y * self.scale);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.pb.quad_to(
            self.x + x1 * self.scale,
            self.y - y1 * self.scale,
            self.x + x * self.scale,
            self.y - y * self.scale,
        );
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.pb.cubic_to(
            self.x + x1 * self.scale,
            self.y - y1 * self.scale,
            self.x + x2 * self.scale,
            self.y - y2 * self.scale,
            self.x + x * self.scale,
            self.y - y * self.scale,
        );
    }
    fn close(&mut self) {
        self.pb.close();
    }
}

/// An RGB frame.
#[derive(Clone)]
pub struct Frame {
    pub rgb: Vec<u8>,
}

impl Frame {
    fn new(bg: (u8, u8, u8)) -> Frame {
        let mut rgb = vec![0u8; OUTPUT_W * OUTPUT_H * 3];
        for px in rgb.as_chunks_mut::<3>().0 {
            *px = [bg.0, bg.1, bg.2];
        }
        Frame { rgb }
    }

    /// Blend a color through a coverage mask placed at (left, top).
    fn blend(
        &mut self,
        mask: &[u8],
        mw: usize,
        mh: usize,
        left: i64,
        top: i64,
        color: (u8, u8, u8, u8),
    ) {
        let opacity = (255 - color.3 as u32) as f32 / 255.0;
        if opacity <= 0.0 {
            return;
        }
        for my in 0..mh {
            let y = top + my as i64;
            if y < 0 || y >= OUTPUT_H as i64 {
                continue;
            }
            for mx in 0..mw {
                let m = mask[my * mw + mx];
                if m == 0 {
                    continue;
                }
                let x = left + mx as i64;
                if x < 0 || x >= OUTPUT_W as i64 {
                    continue;
                }
                let a = m as f32 / 255.0 * opacity;
                let p = (y as usize * OUTPUT_W + x as usize) * 3;
                for (c, v) in [color.0, color.1, color.2].iter().enumerate() {
                    let old = self.rgb[p + c] as f32;
                    self.rgb[p + c] = (old + (*v as f32 - old) * a).round() as u8;
                }
            }
        }
    }
}

/// Coverage mask of a path (filled, or stroked with round joins) within a box.
fn coverage(
    path: &tiny_skia::Path,
    stroke_width: Option<f32>,
    w: usize,
    h: usize,
    dx: f32,
    dy: f32,
) -> Vec<u8> {
    let mut mask = tiny_skia::Mask::new(w as u32, h as u32).expect("mask size");
    let transform = tiny_skia::Transform::from_translate(dx, dy);
    match stroke_width {
        None => mask.fill_path(path, tiny_skia::FillRule::Winding, true, transform),
        Some(width) => {
            let stroke = tiny_skia::Stroke {
                width,
                line_join: tiny_skia::LineJoin::Round,
                line_cap: tiny_skia::LineCap::Round,
                ..Default::default()
            };
            if let Some(stroked) = path.stroke(&stroke, 1.0) {
                mask.fill_path(&stroked, tiny_skia::FillRule::Winding, true, transform);
            }
        }
    }
    mask.data().to_vec()
}

/// The `{\hl N}` override at the start of an event's text: how many letters (spaces not counted) are already sung; the
/// fraction is the part of the next letter that is colored so far (a word fills in gradually).
fn sung_letters(text: &str) -> f64 {
    text.strip_prefix("{\\hl")
        .and_then(|rest| rest.split('}').next())
        .and_then(|n| n.trim().parse().ok())
        .unwrap_or(0.0)
}

/// The text of an event without its leading `{\hl N}` override.
fn without_hl(text: &str) -> &str {
    match text.strip_prefix("{\\hl") {
        Some(rest) => rest.split_once('}').map_or(text, |(_, plain)| plain),
        None => text,
    }
}

/// One glyph of a karaoke event with its coverage mask, ready to be drawn in the sung color.
struct SungGlyph {
    /// Which letter of the event (spaces not counted) this glyph belongs to
    index: usize,
    left: i64,
    top: i64,
    w: usize,
    h: usize,
    mask: Vec<u8>,
    /// Pen position of this glyph and of the next one, in pixels
    x: f32,
    next_x: f32,
    /// Sung in the right-to-left direction (Hebrew, Arabic): the color fills the glyph from its right edge
    rtl: bool,
}

/// The glyphs of a karaoke event (one with a `{\hl N}` override). The event is drawn plain once; each screen then only
/// colors the sung glyphs on top, which is much cheaper than laying the text out and stroking its outline again.
#[derive(Default)]
struct KaraokeGlyphs {
    glyphs: Vec<SungGlyph>,
}

/// Color the first `sung` letters of a karaoke event (see `sung_letters`) over its plainly drawn text.
fn draw_sung(frame: &mut Frame, style: &Style, karaoke: &KaraokeGlyphs, sung: f64) {
    let (whole, part) = (sung.floor() as usize, sung.fract());
    for g in &karaoke.glyphs {
        if g.index < whole {
            draw_glyph(frame, style, g, 1.0);
        } else if g.index == whole && part > 0.0 {
            draw_glyph(frame, style, g, part);
        }
    }
}

/// Color a glyph, its first `part` (0..1] of the way along its width (from the left, or from the right in a right-to-left
/// glyph) only when the letter is being sung right now.
fn draw_glyph(frame: &mut Frame, style: &Style, g: &SungGlyph, part: f64) {
    if part >= 1.0 {
        frame.blend(&g.mask, g.w, g.h, g.left, g.top, style.secondary);
        return;
    }
    let mut mask = g.mask.clone();
    if g.rtl {
        let clip = g.next_x - (g.next_x - g.x) * part as f32;
        let cut = ((clip - g.left as f32).round().max(0.0) as usize).min(g.w);
        if cut == g.w {
            return;
        }
        for row in mask.chunks_mut(g.w) {
            row[..cut].fill(0);
        }
    } else {
        let clip = g.x + (g.next_x - g.x) * part as f32;
        let cut = ((clip - g.left as f32).round().max(0.0) as usize).min(g.w);
        if cut == 0 {
            return;
        }
        for row in mask.chunks_mut(g.w) {
            row[cut..].fill(0);
        }
    }
    frame.blend(&mask, g.w, g.h, g.left, g.top, style.secondary);
}

/// A rectangle of the frame in pixels: left, top, right, bottom (the last two excluded).
type Rect = (usize, usize, usize, usize);
/// The encoded samples, then the codec configuration records (SPS and PPS)
type Encoded = (Vec<OutSample>, Vec<u8>, Vec<u8>);

fn glyph_rect(g: &SungGlyph) -> Option<Rect> {
    let (l, t) = (g.left.max(0), g.top.max(0));
    let (r, b) = (
        (g.left + g.w as i64).min(OUTPUT_W as i64),
        (g.top + g.h as i64).min(OUTPUT_H as i64),
    );
    (r > l && b > t).then_some((l as usize, t as usize, r as usize, b as usize))
}

fn union(a: Option<Rect>, b: Rect) -> Rect {
    a.map_or(b, |a| {
        (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))
    })
}

/// Whether glyph `i` of a shaped line sits in a right-to-left stretch: the glyphs go left to right on screen, so there the
/// text positions (clusters) run backwards. Judged from the nearest glyph of another cluster, the right one first; a lone
/// glyph is judged by its character.
fn glyph_is_rtl(glyphs: &[Placed], i: usize, text: &str) -> bool {
    let cluster = glyphs[i].cluster;
    if let Some(n) = glyphs[i + 1..].iter().find(|n| n.cluster != cluster) {
        return n.cluster < cluster;
    }
    if let Some(p) = glyphs[..i].iter().rev().find(|p| p.cluster != cluster) {
        return p.cluster > cluster;
    }
    text.get(cluster..).and_then(|t| t.chars().next()).is_some_and(|c| matches!(c, '\u{590}'..='\u{8ff}' | '\u{fb1d}'..='\u{fdff}' | '\u{fe70}'..='\u{fefc}'))
}

/// The box behind each line of text: a rounded rectangle around the line's width, one line high, with some padding.
/// `place` is (left margin, text area width, first baseline) and `metrics` (font units to pixels, ascent, line height).
fn draw_text_boxes(
    frame: &mut Frame,
    shaped: &[ShapedLine],
    lines: &[String],
    style: &Style,
    color: (u8, u8, u8, u8),
    place: (f64, f64, f64),
    metrics: (f64, f64, f64),
) {
    let (margin_l, max_width_px, first_baseline) = place;
    let (units_to_px, asc, line_h) = metrics;
    let pad_x = line_h * 0.3;
    let pad_y = line_h * 0.04;
    let radius = line_h * 0.22;
    for (i, line) in shaped.iter().enumerate() {
        if lines[i].trim().is_empty() {
            continue;
        }
        let width_px = line.width * units_to_px;
        let x0 = match (style.alignment.max(1) - 1) % 3 {
            0 => margin_l,
            2 => margin_l + max_width_px - width_px,
            _ => margin_l + (max_width_px - width_px) / 2.0,
        };
        let top = first_baseline + i as f64 * line_h - asc - pad_y;
        let (l, t) = ((x0 - pad_x).floor(), top.floor());
        let (r, b) = (
            (x0 + width_px + pad_x).ceil(),
            (top + line_h + 2.0 * pad_y).ceil(),
        );
        let (w, h) = ((r - l) as usize, (b - t) as usize);
        if w == 0 || h == 0 {
            continue;
        }
        let mut pb = tiny_skia::PathBuilder::new();
        let rr = (radius as f32).min(w as f32 / 2.0).min(h as f32 / 2.0);
        let (wf, hf) = (w as f32, h as f32);
        pb.move_to(rr, 0.0);
        pb.line_to(wf - rr, 0.0);
        pb.quad_to(wf, 0.0, wf, rr);
        pb.line_to(wf, hf - rr);
        pb.quad_to(wf, hf, wf - rr, hf);
        pb.line_to(rr, hf);
        pb.quad_to(0.0, hf, 0.0, hf - rr);
        pb.line_to(0.0, rr);
        pb.quad_to(0.0, 0.0, rr, 0.0);
        pb.close();
        if let Some(path) = pb.finish() {
            let mask = coverage(&path, None, w, h, 0.0, 0.0);
            frame.blend(&mask, w, h, l as i64, t as i64, color);
        }
    }
}

/// Draw one subtitle event onto the frame as libass does: shadow, then outline, then the text. A karaoke event is drawn
/// without any sung part; its glyphs come back for `draw_sung`.
fn draw_event(
    frame: &mut Frame,
    style: &Style,
    text: &str,
) -> Result<Option<KaraokeGlyphs>, String> {
    let collect = text.starts_with("{\\hl");
    let font = font(style.bold)?;
    let scale = OUTPUT_H as f64 / VIDEO_H; // ScaledBorderAndShadow: borders scale with the canvas too
    let font_px = style.size * scale; // libass: Fontsize is the line height (win ascent + descent)
    let units_to_px = font_px / (font.win_ascent + font.win_descent);
    let asc = font.win_ascent * units_to_px;
    let line_h = font_px;
    let margin_l = style.margin_l * scale;
    let max_width_px = (VIDEO_W - style.margin_r) * scale - margin_l;

    let mut lines: Vec<String> = Vec::new();
    for l in event_lines(text) {
        lines.extend(wrap_line(font, &l, max_width_px / units_to_px));
    }
    if lines.iter().all(|l| l.trim().is_empty()) {
        return Ok(collect.then(KaraokeGlyphs::default));
    }
    let shaped: Vec<ShapedLine> = lines.iter().map(|l| shape_line(font, l)).collect();
    let mut sung_glyphs: Vec<SungGlyph> = Vec::new();
    let mut sung_before_line = 0usize;
    let text_h = line_h * lines.len() as f64;
    let first_baseline = match (style.alignment.max(1) - 1) / 3 {
        // top (7, 8, 9)
        2 => style.margin_v * scale + asc,
        // middle (4, 5, 6)
        1 => VIDEO_H / 2.0 * scale - text_h / 2.0 + asc,
        // bottom (1, 2, 3)
        _ => (VIDEO_H - style.margin_v) * scale - text_h + asc,
    };

    // All glyph outlines of the event, positioned
    let face = ttf_parser::Face::parse(font.data, 0).map_err(|e| e.to_string())?;
    let mut pb = tiny_skia::PathBuilder::new();
    for (i, line) in shaped.iter().enumerate() {
        let letters_before = sung_before_line;
        sung_before_line += lines[i].chars().filter(|c| !c.is_whitespace()).count();
        let width_px = line.width * units_to_px;
        // Numpad alignment: 1,4,7 left; 2,5,8 center; 3,6,9 right
        let x0 = match (style.alignment.max(1) - 1) % 3 {
            0 => margin_l,
            2 => margin_l + max_width_px - width_px,
            _ => margin_l + (max_width_px - width_px) / 2.0,
        };
        let baseline = first_baseline + i as f64 * line_h;
        for (gi, g) in line.glyphs.iter().enumerate() {
            let mut sink = PathSink {
                pb: &mut pb,
                x: (x0 + (g.x + g.dx) * units_to_px) as f32,
                y: (baseline - g.dy * units_to_px) as f32,
                scale: units_to_px as f32,
            };
            face.outline_glyph(ttf_parser::GlyphId(g.glyph), &mut sink);
            if collect {
                let mut glyph_pb = tiny_skia::PathBuilder::new();
                let mut sink = PathSink {
                    pb: &mut glyph_pb,
                    x: (x0 + (g.x + g.dx) * units_to_px) as f32,
                    y: (baseline - g.dy * units_to_px) as f32,
                    scale: units_to_px as f32,
                };
                face.outline_glyph(ttf_parser::GlyphId(g.glyph), &mut sink);
                if let Some(glyph_path) = glyph_pb.finish() {
                    let b = glyph_path.bounds();
                    let (gl, gt) = (
                        (b.left() as f64).floor() as i64 - 1,
                        (b.top() as f64).floor() as i64 - 1,
                    );
                    let gw = ((b.right() as f64).ceil() as i64 - gl + 1).max(1) as usize;
                    let gh = ((b.bottom() as f64).ceil() as i64 - gt + 1).max(1) as usize;
                    let next = line
                        .glyphs
                        .iter()
                        .find(|n| n.x > g.x)
                        .map_or(line.width, |n| n.x);
                    let rtl = glyph_is_rtl(&line.glyphs, gi, &lines[i]);
                    sung_glyphs.push(SungGlyph {
                        index: letters_before
                            + lines[i].get(..g.cluster).map_or(0, |head| {
                                head.chars().filter(|c| !c.is_whitespace()).count()
                            }),
                        left: gl,
                        top: gt,
                        w: gw,
                        h: gh,
                        mask: coverage(&glyph_path, None, gw, gh, -gl as f32, -gt as f32),
                        x: (x0 + g.x * units_to_px) as f32,
                        next_x: (x0 + next * units_to_px) as f32,
                        rtl,
                    });
                }
            }
        }
    }
    let karaoke = collect.then_some(KaraokeGlyphs {
        glyphs: sung_glyphs,
    });
    if let Some(color) = style.text_box {
        draw_text_boxes(
            frame,
            &shaped,
            &lines,
            style,
            color,
            (margin_l, max_width_px, first_baseline),
            (units_to_px, asc, line_h),
        );
    }
    let Some(path) = pb.finish() else {
        return Ok(karaoke);
    };

    let border = style.outline * scale;
    let shadow = style.shadow * scale;
    let b = path.bounds();
    let pad = border + shadow + 3.0;
    let left = (b.left() as f64 - pad).floor() as i64;
    let top = (b.top() as f64 - pad).floor() as i64;
    let w = ((b.right() as f64 + pad).ceil() as i64 - left).max(1) as usize;
    let h = ((b.bottom() as f64 + pad).ceil() as i64 - top).max(1) as usize;
    let (dx, dy) = (-left as f32, -top as f32);

    let glyph_mask = coverage(&path, None, w, h, dx, dy);
    let mut outline_mask = glyph_mask.clone();
    if border > 0.0 {
        let ring = coverage(&path, Some((2.0 * border) as f32), w, h, dx, dy);
        for (o, r) in outline_mask.iter_mut().zip(ring) {
            *o = (*o).max(r);
        }
    }
    let primary_opaque = style.primary.3 == 0;
    if shadow > 0.0 && border > 0.0 {
        // Shadow: the outlined shape, offset
        let mut shadow_mask = coverage(&path, None, w, h, dx + shadow as f32, dy + shadow as f32);
        let ring = coverage(
            &path,
            Some((2.0 * border) as f32),
            w,
            h,
            dx + shadow as f32,
            dy + shadow as f32,
        );
        for (s, r) in shadow_mask.iter_mut().zip(ring) {
            *s = (*s).max(r);
        }
        frame.blend(&shadow_mask, w, h, left, top, style.back);
    }
    if border > 0.0 {
        if !primary_opaque {
            // Semi-transparent text: the outline doesn't continue under the letters (libass fix_outline)
            for (o, g) in outline_mask.iter_mut().zip(&glyph_mask) {
                *o = if *o > *g { *o - *g / 2 } else { 0 };
            }
        }
        frame.blend(&outline_mask, w, h, left, top, style.outline_color);
    }
    frame.blend(&glyph_mask, w, h, left, top, style.primary);
    Ok(karaoke)
}

/// The background every screen is drawn on: the background color (or the song's background picture) with the music
/// notes around the edge.
pub fn backdrop(theme: &Theme, picture: Option<background::Image>) -> Frame {
    let mut frame = match picture {
        Some(image) if image.rgb.len() == OUTPUT_W * OUTPUT_H * 3 => Frame { rgb: image.rgb },
        _ => Frame::new(hex_to_rgb(&theme.bg_color)),
    };
    let (r, g, b) = hex_to_rgb(&notes::note_color(theme));
    let scale = (OUTPUT_H as f64 / VIDEO_H) as f32;
    for note in notes::frame_notes() {
        let (l, t, rt, bt) = notes::bounds(&note);
        let left = (l * scale as f64).floor() as i64 - 1;
        let top = (t * scale as f64).floor() as i64 - 1;
        let w = ((rt * scale as f64).ceil() as i64 - left + 2) as usize;
        let h = ((bt * scale as f64).ceil() as i64 - top + 2) as usize;
        let (dx, dy) = (-left as f32, -top as f32);
        // Each part filled on its own, then united, so overlaps keep one color
        let mut mask = vec![0u8; w * h];
        for part in &note {
            let mut pb = tiny_skia::PathBuilder::new();
            for seg in part {
                match *seg {
                    Seg::Move(x, y) => pb.move_to(x as f32 * scale, y as f32 * scale),
                    Seg::Line(x, y) => pb.line_to(x as f32 * scale, y as f32 * scale),
                    Seg::Cubic(x1, y1, x2, y2, x, y) => pb.cubic_to(
                        x1 as f32 * scale,
                        y1 as f32 * scale,
                        x2 as f32 * scale,
                        y2 as f32 * scale,
                        x as f32 * scale,
                        y as f32 * scale,
                    ),
                }
            }
            pb.close();
            if let Some(path) = pb.finish() {
                for (m, c) in mask.iter_mut().zip(coverage(&path, None, w, h, dx, dy)) {
                    *m = (*m).max(c);
                }
            }
        }
        frame.blend(&mask, w, h, left, top, (r, g, b, 0));
    }
    frame
}

/// The distinct screens of a script: change times, and per screen the events on it (in drawing order).
pub struct ScreenPlan {
    pub times: Vec<f64>,
    styles: Vec<Style>,
    events: Vec<Event>,
}

impl ScreenPlan {
    pub fn new(script: &str) -> ScreenPlan {
        let (styles, mut events) = parse_script(script);
        let mut times: Vec<f64> = events.iter().flat_map(|e| [e.start, e.end]).collect();
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        times.dedup();
        events.sort_by_key(|e| (e.layer, e.order));
        ScreenPlan {
            times,
            styles,
            events,
        }
    }

    pub fn count(&self) -> usize {
        self.times.len().saturating_sub(1)
    }

    /// Draw screen i (shown from times[i] to times[i + 1]) over the backdrop. Screens that differ only in how much of a
    /// karaoke verse is sung share one plainly drawn picture (kept in `cache`, so a caller should render consecutive
    /// screens with the same cache and always over the same backdrop); the sung part is added on top of it.
    pub fn render(
        &self,
        i: usize,
        backdrop: &Frame,
        cache: &mut ScreenCache,
    ) -> Result<Frame, String> {
        let active = self.prepare(i, backdrop, cache)?;
        let mut frame = cache.base.clone().expect("base was just drawn");
        // Sung parts go over everything else; the only karaoke events are on the topmost layer
        let mut next = 0;
        for e in &active {
            if e.text.starts_with("{\\hl") {
                draw_sung(
                    &mut frame,
                    &self.styles[e.style],
                    &cache.karaoke[next],
                    sung_letters(&e.text),
                );
                next += 1;
            }
        }
        Ok(frame)
    }

    /// The same screen as `render`, as the YUV picture the encoder takes. Karaoke screens that follow each other change
    /// only around the letters sung since the previous one, so only that part is drawn and converted again.
    pub fn render_yuv(
        &self,
        i: usize,
        backdrop: &Frame,
        cache: &mut ScreenCache,
    ) -> Result<Vec<u8>, String> {
        let active = self.prepare(i, backdrop, cache)?;
        let karaoke_events: Vec<&&Event> = active
            .iter()
            .filter(|e| e.text.starts_with("{\\hl"))
            .collect();
        if cache.base_yuv.is_none() {
            cache.base_yuv = Some(to_yuv420(cache.base.as_ref().expect("base was just drawn")));
        }
        let base_yuv = cache.base_yuv.as_ref().expect("just made");
        let [event] = karaoke_events[..] else {
            return if karaoke_events.is_empty() {
                Ok(base_yuv.clone())
            } else {
                Ok(to_yuv420(&self.render(i, backdrop, cache)?))
            };
        };
        let style = &self.styles[event.style];
        let (whole, part) = {
            let sung = sung_letters(&event.text);
            (sung.floor() as usize, sung.fract())
        };
        let base = cache.base.as_ref().expect("base was just drawn");
        // Start over from the plain picture when there is no working picture yet or the song went backwards
        if cache.work.is_none() || whole < cache.applied {
            cache.work = Some(base.clone());
            cache.current = base_yuv.clone();
            cache.applied = 0;
            cache.partial = None;
        }
        let work = cache.work.as_mut().expect("just made");
        let glyphs = &cache.karaoke[0].glyphs;
        // The letter sung part-way last time is reconverted too (it is put back to plain below)
        let mut dirty = cache.partial.take();
        for g in glyphs
            .iter()
            .filter(|g| g.index >= cache.applied && g.index < whole)
        {
            draw_glyph(work, style, g, 1.0);
            if let Some(r) = glyph_rect(g) {
                dirty = Some(union(dirty, r));
            }
        }
        cache.applied = whole;
        // The letter being sung now: drawn for this screen only, its plain pixels are kept to put back
        let mut saved: Option<(Rect, Vec<u8>)> = None;
        if part > 0.0 {
            let partial_glyphs: Vec<&SungGlyph> =
                glyphs.iter().filter(|g| g.index == whole).collect();
            if let Some(rect) = partial_glyphs
                .iter()
                .filter_map(|g| glyph_rect(g))
                .fold(None, |acc, r| Some(union(acc, r)))
            {
                saved = Some((rect, copy_rect(&work.rgb, rect)));
                for g in partial_glyphs {
                    draw_glyph(work, style, g, part);
                }
                dirty = Some(union(dirty, rect));
            }
        }
        if let Some(rect) = dirty {
            convert_region(&work.rgb, &mut cache.current, rect);
        }
        let out = cache.current.clone();
        if let Some((rect, plain)) = saved {
            paste_rect(&mut work.rgb, rect, &plain);
            cache.partial = Some(rect);
        }
        Ok(out)
    }

    /// Make sure `cache` holds the plain picture of screen i, and return the events shown on it.
    fn prepare(
        &self,
        i: usize,
        backdrop: &Frame,
        cache: &mut ScreenCache,
    ) -> Result<Vec<&Event>, String> {
        let t = self.times[i];
        let active: Vec<&Event> = self
            .events
            .iter()
            .filter(|e| e.start <= t && t < e.end)
            .collect();
        let key: Vec<(usize, &str)> = active
            .iter()
            .map(|e| (e.style, without_hl(&e.text)))
            .collect();
        let cached = cache.base.is_some()
            && cache.key.len() == key.len()
            && cache
                .key
                .iter()
                .zip(&key)
                .all(|(a, b)| a.0 == b.0 && a.1 == b.1);
        if !cached {
            let mut base = backdrop.clone();
            let mut karaoke = Vec::new();
            for e in &active {
                if let Some(glyphs) = draw_event(&mut base, &self.styles[e.style], &e.text)? {
                    karaoke.push(glyphs);
                }
            }
            cache.key = key.iter().map(|&(s, text)| (s, text.to_string())).collect();
            cache.base = Some(base);
            cache.karaoke = karaoke;
            cache.base_yuv = None;
            cache.work = None;
        }
        Ok(active)
    }
}

/// What `ScreenPlan::render` keeps from the previous screen.
#[derive(Default)]
pub struct ScreenCache {
    key: Vec<(usize, String)>,
    base: Option<Frame>,
    karaoke: Vec<KaraokeGlyphs>,
    /// For `render_yuv`: the plain picture as YUV; a working copy of the plain picture with the letters sung so far
    /// (fewer than `applied` letters, without the one being sung) and the YUV of the last screen made from it
    base_yuv: Option<Vec<u8>>,
    work: Option<Frame>,
    current: Vec<u8>,
    applied: usize,
    /// Where the last screen colored a letter part-way
    partial: Option<Rect>,
}

fn copy_rect(rgb: &[u8], (x0, y0, x1, y1): Rect) -> Vec<u8> {
    (y0..y1)
        .flat_map(|y| {
            rgb[(y * OUTPUT_W + x0) * 3..(y * OUTPUT_W + x1) * 3]
                .iter()
                .copied()
        })
        .collect()
}

fn paste_rect(rgb: &mut [u8], (x0, y0, x1, y1): Rect, rows: &[u8]) {
    let width = (x1 - x0) * 3;
    for (row, y) in rows.chunks_exact(width).zip(y0..y1) {
        rgb[(y * OUTPUT_W + x0) * 3..(y * OUTPUT_W + x1) * 3].copy_from_slice(row);
    }
}

// ---------------------------------------------------------------- encoding

/// BT.601 limited-range 4:2:0, as FFmpeg converted the drawn screens.
fn to_yuv420(frame: &Frame) -> Vec<u8> {
    let mut out = vec![0u8; OUTPUT_W * OUTPUT_H * 3 / 2];
    convert_region(&frame.rgb, &mut out, (0, 0, OUTPUT_W, OUTPUT_H));
    out
}

/// Convert a rectangle of an RGB frame into an existing YUV 4:2:0 picture (the rest of it is left as it is). The
/// rectangle grows to even coordinates, as a chroma sample covers 2x2 pixels.
fn convert_region(rgb: &[u8], out: &mut [u8], (x0, y0, x1, y1): Rect) {
    let (w, h) = (OUTPUT_W, OUTPUT_H);
    let (x0, y0, x1, y1) = (
        x0 & !1,
        y0 & !1,
        ((x1 + 1) & !1).min(w),
        ((y1 + 1) & !1).min(h),
    );
    let (y_plane, uv) = out.split_at_mut(w * h);
    let (u_plane, v_plane) = uv.split_at_mut(w * h / 4);
    for y in y0..y1 {
        for x in x0..x1 {
            let p = (y * w + x) * 3;
            let (r, g, b) = (rgb[p] as f32, rgb[p + 1] as f32, rgb[p + 2] as f32);
            y_plane[y * w + x] = (16.0 + (65.481 * r + 128.553 * g + 24.966 * b) / 255.0)
                .round()
                .clamp(0.0, 255.0) as u8;
        }
    }
    for cy in y0 / 2..y1 / 2 {
        for cx in x0 / 2..x1 / 2 {
            let mut sum = [0f32; 3];
            for (dy, dx) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                let p = ((cy * 2 + dy) * w + cx * 2 + dx) * 3;
                for c in 0..3 {
                    sum[c] += rgb[p + c] as f32;
                }
            }
            let (r, g, b) = (sum[0] / 4.0, sum[1] / 4.0, sum[2] / 4.0);
            u_plane[cy * (w / 2) + cx] = (128.0 + (-37.797 * r - 74.203 * g + 112.0 * b) / 255.0)
                .round()
                .clamp(0.0, 255.0) as u8;
            v_plane[cy * (w / 2) + cx] = (128.0 + (112.0 * r - 93.786 * g - 18.214 * b) / 255.0)
                .round()
                .clamp(0.0, 255.0) as u8;
        }
    }
}

pub(crate) struct VideoEncoder {
    encoder: openh264::encoder::Encoder,
    pub(crate) sps: Vec<u8>,
    pub(crate) pps: Vec<u8>,
}

impl VideoEncoder {
    /// `imported`: pictures of a video that was already compressed, which come out about as large as it was (and a
    /// hair below its quality) at the looser quantizers; the sharp edges of drawn lyrics get the finer ones.
    pub(crate) fn new(keyframe_interval: u32, imported: bool) -> Result<VideoEncoder, String> {
        use openh264::encoder::*;
        let config = EncoderConfig::new()
            .skip_frames(false)
            .rate_control_mode(RateControlMode::Quality)
            .bitrate(BitRate::from_bps(8_000_000))
            .qp(if imported {
                QpRange::new(28, 36)
            } else {
                QpRange::new(18, 26)
            })
            .usage_type(UsageType::CameraVideoRealTime) // ScreenContentRealTime gave the same picture and size, 3x slower
            .intra_frame_period(IntraFramePeriod::from_num_frames(keyframe_interval))
            .scene_change_detect(true)
            .adaptive_quantization(false)
            .background_detection(false)
            .vui(VuiConfig::bt601());
        let mut encoder = Encoder::with_api_config(openh264::OpenH264API::from_source(), config)
            .map_err(|e| e.to_string())?;
        // OpenH264 logs "bEnableFrameSkip = 0, bitrate can't be controlled..." while initializing (on the first
        // frame), before the crate applies its own quiet level. Frame skipping must stay off (every screen has to
        // appear on time), so silence the log first. 25 = ENCODER_OPTION_TRACE_LEVEL, 0 = WELS_LOG_QUIET.
        unsafe {
            let mut level: i32 = 0;
            encoder
                .raw_api()
                .set_option(25, std::ptr::addr_of_mut!(level).cast());
        }
        Ok(VideoEncoder {
            encoder,
            sps: Vec::new(),
            pps: Vec::new(),
        })
    }

    /// Encode one frame; returns (length-prefixed NAL units, is keyframe).
    pub(crate) fn encode(&mut self, yuv: &[u8]) -> Result<(Vec<u8>, bool), String> {
        let src = openh264::formats::YUVSlices::new(
            (
                &yuv[..OUTPUT_W * OUTPUT_H],
                &yuv[OUTPUT_W * OUTPUT_H..OUTPUT_W * OUTPUT_H * 5 / 4],
                &yuv[OUTPUT_W * OUTPUT_H * 5 / 4..],
            ),
            (OUTPUT_W, OUTPUT_H),
            (OUTPUT_W, OUTPUT_W / 2, OUTPUT_W / 2),
        );
        let bs = self.encoder.encode(&src).map_err(|e| e.to_string())?;
        let key = matches!(bs.frame_type(), openh264::encoder::FrameType::IDR);
        let mut sample = Vec::new();
        for l in 0..bs.num_layers() {
            let layer = bs.layer(l).unwrap();
            for n in 0..layer.nal_count() {
                let nal = layer.nal_unit(n).unwrap();
                let start = if nal.starts_with(&[0, 0, 0, 1]) {
                    4
                } else if nal.starts_with(&[0, 0, 1]) {
                    3
                } else {
                    0
                };
                let body = &nal[start..];
                if body.is_empty() {
                    continue;
                }
                match body[0] & 0x1F {
                    7 => self.sps = body.to_vec(),
                    8 => self.pps = body.to_vec(),
                    _ => {
                        sample.extend_from_slice(&(body.len() as u32).to_be_bytes());
                        sample.extend_from_slice(body);
                    }
                }
            }
        }
        Ok((sample, key))
    }
}

/// How far an export has got, in thousandths (0..=1000), readable from another thread while it runs.
pub type Progress = std::sync::Arc<std::sync::atomic::AtomicU32>;

/// Share of the bar given to drawing and encoding the pictures; the rest is the audio encoding and writing the file.
const PICTURE_SHARE: f64 = 0.99;

/// Like `report`, but never moves the bar back (several threads report at once and may arrive out of order).
fn report_at_least(progress: &Option<Progress>, fraction: f64) {
    if let Some(p) = progress {
        p.fetch_max(
            (fraction.clamp(0.0, 1.0) * 1000.0) as u32,
            std::sync::atomic::Ordering::Relaxed,
        );
    }
}

fn report(progress: &Option<Progress>, fraction: f64) {
    if let Some(p) = progress {
        p.store(
            (fraction.clamp(0.0, 1.0) * 1000.0) as u32,
            std::sync::atomic::Ordering::Relaxed,
        );
    }
}

/// A song's lyrics screens: how to draw them and which screen each of the song's frames shows. The pictures themselves
/// are never kept (a 1080p picture is 3 MB, and a word-timed song has a new one almost every frame): each worker of
/// `Movie::encode_video` draws a picture right before encoding it and drops it.
struct LyricsSong {
    plan: ScreenPlan,
    backdrop: Frame,
    /// Runs of frames showing the same screen: (screen, frames); `usize::MAX` is the bare backdrop
    runs: Vec<(usize, usize)>,
    frames: usize,
}

// ---------------------------------------------------------------- Step-Up Scrolling Window (Option 2)

const SCROLL_FOCUS_Y: f64 = 470.0;
const SCROLL_ROW_PITCH: f64 = 165.0;
const SCROLL_TOP_CLIP: i64 = 195;
const SCROLL_TOP_FADE_END: f64 = 265.0;
const SCROLL_BOT_FADE_START: f64 = 945.0;
const SCROLL_BOT_CLIP: i64 = 1020;
const SCROLL_MAX_ASS_SIZE: f64 = 88.0; // 132 px on 1080p, fits cleanly inside 165 px row pitch

/// One timed word's highlight coverage mask in line-centered 1080p pixel coordinates.
struct ScrollWordMask {
    left: i64,
    top: i64,
    w: usize,
    h: usize,
    start: f64,
    end: f64,
    rtl: bool,
    mask: Vec<u8>,
}

/// Straight-alpha RGBA sprite positioned relative to its line's `(center_x, center_y)`.
struct LineSprite {
    left: i64,
    top: i64,
    w: usize,
    h: usize,
    rgba: Vec<u8>,
}

/// Pre-rasterized assets for one line of a scrolling karaoke song.
struct ScrollLineAsset {
    plain: LineSprite,
    sung: LineSprite,
    words: Vec<ScrollWordMask>,
}

/// A song rendered in Step-Up Scrolling Window mode on 1920x1080.
struct ScrollingSong {
    plan: ScrollPlan,
    /// Backdrop with song header (shown before `plan.window_appears`).
    intro_backdrop: Frame,
    /// Backdrop with song header + subtle translucent focus band behind Lane 0.
    lyrics_backdrop: Frame,
    lines: Vec<ScrollLineAsset>,
    highlight_color: (u8, u8, u8, u8),
    fps: f64,
    frames: usize,
}

/// Shape a line visually (handling RTL Hebrew + embedded LTR numbers/English) while preserving exact UTF-8 byte
/// offsets in `Placed::cluster` so spans map directly to glyphs.
fn shape_scroll_line(font: &Font, text: &str, is_rtl: bool) -> ShapedLine {
    let face = font.face();
    let mut glyphs = Vec::new();
    let mut pen = 0.0;
    let mut push_run = |slice: &str, byte_offset: usize, rtl: bool| {
        if slice.is_empty() {
            return;
        }
        let mut buf = rustybuzz::UnicodeBuffer::new();
        buf.push_str(slice);
        buf.set_direction(if rtl {
            rustybuzz::Direction::RightToLeft
        } else {
            rustybuzz::Direction::LeftToRight
        });
        let out = rustybuzz::shape(&face, &[], buf);
        for (info, pos) in out.glyph_infos().iter().zip(out.glyph_positions()) {
            glyphs.push(Placed {
                glyph: info.glyph_id as u16,
                x: pen,
                dx: pos.x_offset as f64,
                dy: pos.y_offset as f64,
                cluster: byte_offset + info.cluster as usize,
            });
            pen += pos.x_advance as f64;
        }
    };
    if is_rtl && text.chars().any(|c| c.is_ascii_alphanumeric()) {
        for (s, e, rtl) in split_card_rtl_runs(text).into_iter().rev() {
            push_run(&text[s..e], s, rtl);
        }
    } else {
        push_run(text, 0, is_rtl);
    }
    ShapedLine { glyphs, width: pen }
}

/// Straight-alpha source-over blend of a coverage mask onto an RGBA sprite buffer.
fn blend_mask_onto_rgba(
    rgba: &mut [u8],
    (sw, sh): (usize, usize),
    mask: &[u8],
    (mw, mh): (usize, usize),
    (dst_x, dst_y): (i64, i64),
    color: (u8, u8, u8, u8),
) {
    let src_op = (255 - color.3 as u32) as f32 / 255.0;
    if src_op <= 0.0 {
        return;
    }
    for my in 0..mh {
        let y = dst_y + my as i64;
        if y < 0 || y >= sh as i64 {
            continue;
        }
        for mx in 0..mw {
            let m = mask[my * mw + mx];
            if m == 0 {
                continue;
            }
            let x = dst_x + mx as i64;
            if x < 0 || x >= sw as i64 {
                continue;
            }
            let sa = (m as f32 / 255.0) * src_op;
            let p = (y as usize * sw + x as usize) * 4;
            let da = rgba[p + 3] as f32 / 255.0;
            let out_a = sa + da * (1.0 - sa);
            if out_a > 0.0 {
                let mix = |sc: u8, dc: u8| {
                    ((sc as f32 * sa + dc as f32 * da * (1.0 - sa)) / out_a)
                        .round()
                        .clamp(0.0, 255.0) as u8
                };
                rgba[p] = mix(color.0, rgba[p]);
                rgba[p + 1] = mix(color.1, rgba[p + 1]);
                rgba[p + 2] = mix(color.2, rgba[p + 2]);
                rgba[p + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// Smooth vertical edge attenuation inside the scroll viewport `[SCROLL_TOP_CLIP, SCROLL_BOT_CLIP]`.
fn scroll_edge_fade(y: i64) -> f32 {
    if !(SCROLL_TOP_CLIP..SCROLL_BOT_CLIP).contains(&y) {
        return 0.0;
    }
    let yf = y as f64;
    if yf < SCROLL_TOP_FADE_END {
        ((yf - SCROLL_TOP_CLIP as f64) / (SCROLL_TOP_FADE_END - SCROLL_TOP_CLIP as f64)) as f32
    } else if yf > SCROLL_BOT_FADE_START {
        ((SCROLL_BOT_CLIP as f64 - yf) / (SCROLL_BOT_CLIP as f64 - SCROLL_BOT_FADE_START)) as f32
    } else {
        1.0
    }
}

/// Opacity of a scrolling line as a function of `rel = line_index - step_pos` (matches `scroll-lyrics.ts`).
fn scroll_lane_opacity(rel: f64) -> f32 {
    if !(-1.5..=2.6).contains(&rel) {
        return 0.0;
    }
    if rel < -0.5 {
        let fade = (1.0 - (-rel - 1.0) / 0.5).clamp(0.0, 1.0);
        (0.36 * fade) as f32
    } else if rel <= 0.5 {
        (1.0 - rel.abs() * 0.22) as f32
    } else if rel <= 1.5 {
        let u = rel - 0.5;
        (0.86 - u * 0.14) as f32
    } else {
        let fade = (1.0 - (rel - 2.0) / 0.6).clamp(0.0, 1.0);
        (0.44 * fade) as f32
    }
}

/// Composite a pre-rasterized RGBA sprite centered at `(cx, cy)` onto `frame` with `opacity` and viewport edge fade.
fn composite_scroll_sprite(frame: &mut Frame, sprite: &LineSprite, cx: i64, cy: i64, opacity: f32) {
    if opacity <= 0.004 || sprite.w == 0 || sprite.h == 0 {
        return;
    }
    let base_x = cx + sprite.left;
    let base_y = cy + sprite.top;
    for sy in 0..sprite.h {
        let y = base_y + sy as i64;
        let ef = scroll_edge_fade(y);
        if ef <= 0.0 {
            continue;
        }
        let row_op = opacity * ef;
        let dst_row = y as usize * OUTPUT_W;
        let src_row = sy * sprite.w;
        for sx in 0..sprite.w {
            let sp = (src_row + sx) * 4;
            let a = sprite.rgba[sp + 3];
            if a == 0 {
                continue;
            }
            let x = base_x + sx as i64;
            if x < 0 || x >= OUTPUT_W as i64 {
                continue;
            }
            let alpha = (a as f32 / 255.0) * row_op;
            let dp = (dst_row + x as usize) * 3;
            for c in 0..3 {
                let old = frame.rgb[dp + c] as f32;
                frame.rgb[dp + c] =
                    (old + (sprite.rgba[sp + c] as f32 - old) * alpha).round() as u8;
            }
        }
    }
}

/// Blend a single word's highlight mask at `(cx, cy)` clipped to `fill` (0..=1) in its reading direction.
fn draw_scroll_word_mask(
    frame: &mut Frame,
    wm: &ScrollWordMask,
    cx: i64,
    cy: i64,
    fill: f64,
    color: (u8, u8, u8, u8),
) {
    if fill <= 0.0 || wm.w == 0 || wm.h == 0 {
        return;
    }
    let left = cx + wm.left;
    let top = cy + wm.top;
    if fill >= 1.0 {
        frame.blend(&wm.mask, wm.w, wm.h, left, top, color);
        return;
    }
    let cut = ((wm.w as f64 * fill).round() as usize).min(wm.w);
    if cut == 0 {
        return;
    }
    let mut clipped = wm.mask.clone();
    if wm.rtl {
        let keep_from = wm.w - cut;
        for row in clipped.chunks_mut(wm.w) {
            row[..keep_from].fill(0);
        }
    } else {
        for row in clipped.chunks_mut(wm.w) {
            row[cut..].fill(0);
        }
    }
    frame.blend(&clipped, wm.w, wm.h, left, top, color);
}

fn scroll_word_rect(wm: &ScrollWordMask, cx: i64, cy: i64) -> Option<Rect> {
    let l = (cx + wm.left).max(0);
    let t = (cy + wm.top).max(0);
    let r = (cx + wm.left + wm.w as i64).min(OUTPUT_W as i64);
    let b = (cy + wm.top + wm.h as i64).min(OUTPUT_H as i64);
    (r > l && b > t).then_some((l as usize, t as usize, r as usize, b as usize))
}

/// Draw a subtle horizontal focus band behind Lane 0 (`SCROLL_FOCUS_Y`) onto the lyrics backdrop.
fn draw_focus_band(frame: &mut Frame, title_hex: &str) {
    let (tr, tg, tb) = hex_to_rgb(title_hex);
    let y0 = (SCROLL_FOCUS_Y - 72.0).round().max(0.0) as usize;
    let y1 = (SCROLL_FOCUS_Y + 72.0).round().min(OUTPUT_H as f64) as usize;
    let x0 = 120usize;
    let x1 = OUTPUT_W - 120;
    let fade_w = 200.0_f32;
    for y in y0..y1 {
        let is_border = y < y0 + 2 || y + 2 >= y1;
        let base_a = if is_border { 0.22_f32 } else { 0.09_f32 };
        let row = y * OUTPUT_W;
        for x in x0..x1 {
            let edge_l = ((x - x0) as f32 / fade_w).min(1.0);
            let edge_r = ((x1 - 1 - x) as f32 / fade_w).min(1.0);
            let a = base_a * edge_l.min(edge_r);
            let p = (row + x) * 3;
            frame.rgb[p] =
                (frame.rgb[p] as f32 + (tr as f32 - frame.rgb[p] as f32) * a).round() as u8;
            frame.rgb[p + 1] =
                (frame.rgb[p + 1] as f32 + (tg as f32 - frame.rgb[p + 1] as f32) * a).round() as u8;
            frame.rgb[p + 2] =
                (frame.rgb[p + 2] as f32 + (tb as f32 - frame.rgb[p + 2] as f32) * a).round() as u8;
        }
    }
}

/// Pre-rasterize all sprites and backdrops for a song in Step-Up Scrolling Window mode.
/// Returns `Ok(None)` when the song has no usable per-line/word timing (caller falls back to verse-by-verse).
fn build_scrolling_song(
    song: &Song,
    theme: &Theme,
    base_backdrop: Frame,
    duration: f64,
    fps: f64,
) -> Result<Option<ScrollingSong>, String> {
    let Some(plan) = scroll::build_scroll_plan(&song.verses) else {
        return Ok(None);
    };
    let bold_font = font(true)?;
    let face = ttf_parser::Face::parse(bold_font.data, 0).map_err(|e| e.to_string())?;

    // Header on backdrop (matches generate_ass_subtitles Header style)
    let title = song.title();
    let artist = song.artist();
    let header_text = if artist.is_empty() {
        title.to_string()
    } else {
        format!("{} - {}", title, artist)
    };
    let header_size = fit_ass_font_size(
        &[vec![header_text.clone()]],
        VIDEO_W - 2.0 * HEADER_MARGIN_X as f64,
        HEADER_HEIGHT,
        MAX_HEADER_SIZE,
    );
    let title_rgb = hex_to_rgb(&theme.title_color);
    let text_rgb = hex_to_rgb(&theme.text_color);
    let hi_rgb = hex_to_rgb(&crate::theme::highlight_color(song, &theme.text_color));
    let dark_title = is_dark(&theme.title_color);
    let dark_text = is_dark(&theme.text_color);
    let text_box_col = theme.text_bg_color.as_deref().map(|c| {
        let (r, g, b) = hex_to_rgb(c);
        (r, g, b, 0u8)
    });

    let header_style = Style {
        name: "Header".into(),
        size: header_size as f64,
        bold: true,
        primary: (title_rgb.0, title_rgb.1, title_rgb.2, 0),
        secondary: (0, 0, 0, 0),
        outline_color: (0, 0, 0, 0),
        back: (0, 0, 0, 0x80),
        outline: if dark_title { 1.0 } else { 2.0 },
        shadow: if dark_title { 0.0 } else { 1.0 },
        alignment: 8,
        margin_l: HEADER_MARGIN_X as f64,
        margin_r: HEADER_MARGIN_X as f64,
        margin_v: HEADER_MARGIN_TOP as f64,
        text_box: text_box_col,
    };
    let mut intro_backdrop = base_backdrop;
    let _ = draw_event(&mut intro_backdrop, &header_style, &header_text)?;
    let mut lyrics_backdrop = intro_backdrop.clone();
    draw_focus_band(&mut lyrics_backdrop, &theme.title_color);

    // One uniform font size fitting every single line cleanly within the 16:9 width and 1-row height
    let blocks: Vec<Vec<String>> = plan.lines.iter().map(|l| vec![l.text.clone()]).collect();
    let ass_size = MIN_VERSE_SIZE.max(fit_ass_font_size(
        &blocks,
        VIDEO_W - 2.0 * VERSE_MARGIN_X as f64,
        SCROLL_MAX_ASS_SIZE,
        SCROLL_MAX_ASS_SIZE,
    ));
    let scale = OUTPUT_H as f64 / VIDEO_H;
    let font_px = ass_size as f64 * scale;
    let units_to_px = font_px / (bold_font.win_ascent + bold_font.win_descent);
    let asc = bold_font.win_ascent * units_to_px;
    let desc = bold_font.win_descent * units_to_px;
    let baseline = (asc - desc) / 2.0; // line-centered vertical coordinate
    let border = if dark_text { 1.0 } else { 3.0 } * scale;
    let shadow = if dark_text { 0.0 } else { 2.0 } * scale;
    let primary_col = (text_rgb.0, text_rgb.1, text_rgb.2, 0u8);
    let highlight_col = (hi_rgb.0, hi_rgb.1, hi_rgb.2, 0u8);
    let outline_col = (0u8, 0u8, 0u8, 0u8);
    let shadow_col = (0u8, 0u8, 0u8, 0xA0u8);

    let mut line_assets = Vec::with_capacity(plan.lines.len());
    for line in &plan.lines {
        let is_rtl = detect_language(&line.text) == "he";
        let shaped = shape_scroll_line(bold_font, &line.text, is_rtl);
        let width_px = shaped.width * units_to_px;
        let x0 = -width_px / 2.0;

        let mut pb = tiny_skia::PathBuilder::new();
        for g in &shaped.glyphs {
            let mut sink = PathSink {
                pb: &mut pb,
                x: (x0 + (g.x + g.dx) * units_to_px) as f32,
                y: (baseline - g.dy * units_to_px) as f32,
                scale: units_to_px as f32,
            };
            face.outline_glyph(ttf_parser::GlyphId(g.glyph), &mut sink);
        }

        let (plain, sung) = if let Some(path) = pb.finish() {
            let b = path.bounds();
            let pad = border + shadow + 3.0;
            let mut left = (b.left() as f64 - pad).floor() as i64;
            let mut top = (b.top() as f64 - pad).floor() as i64;
            let mut right = (b.right() as f64 + pad).ceil() as i64;
            let mut bottom = (b.bottom() as f64 + pad).ceil() as i64;

            // Optional rounded pill behind the line
            let pill = text_box_col.and_then(|col| {
                let pad_x = font_px * 0.3;
                let pad_y = font_px * 0.04;
                let pl = (x0 - pad_x).floor() as i64;
                let pt = (baseline - asc - pad_y).floor() as i64;
                let pr = (x0 + width_px + pad_x).ceil() as i64;
                let pb_y = (baseline - asc + font_px + pad_y).ceil() as i64;
                let pw = (pr - pl).max(0) as usize;
                let ph = (pb_y - pt).max(0) as usize;
                if pw == 0 || ph == 0 {
                    return None;
                }
                left = left.min(pl);
                top = top.min(pt);
                right = right.max(pr);
                bottom = bottom.max(pb_y);
                let mut rpb = tiny_skia::PathBuilder::new();
                let rr = ((font_px * 0.22) as f32)
                    .min(pw as f32 / 2.0)
                    .min(ph as f32 / 2.0);
                let (wf, hf) = (pw as f32, ph as f32);
                rpb.move_to(rr, 0.0);
                rpb.line_to(wf - rr, 0.0);
                rpb.quad_to(wf, 0.0, wf, rr);
                rpb.line_to(wf, hf - rr);
                rpb.quad_to(wf, hf, wf - rr, hf);
                rpb.line_to(rr, hf);
                rpb.quad_to(0.0, hf, 0.0, hf - rr);
                rpb.line_to(0.0, rr);
                rpb.quad_to(0.0, 0.0, rr, 0.0);
                rpb.close();
                rpb.finish()
                    .map(|p| (coverage(&p, None, pw, ph, 0.0, 0.0), pl, pt, pw, ph, col))
            });

            let w = (right - left).max(1) as usize;
            let h = (bottom - top).max(1) as usize;
            let (dx, dy) = (-left as f32, -top as f32);

            let glyph_mask = coverage(&path, None, w, h, dx, dy);
            let mut outline_mask = glyph_mask.clone();
            if border > 0.0 {
                let ring = coverage(&path, Some((2.0 * border) as f32), w, h, dx, dy);
                for (o, r) in outline_mask.iter_mut().zip(ring) {
                    *o = (*o).max(r);
                }
            }

            let mut base_rgba = vec![0u8; w * h * 4];
            if let Some((pmask, pl, pt, pw, ph, pcol)) = pill {
                blend_mask_onto_rgba(
                    &mut base_rgba,
                    (w, h),
                    &pmask,
                    (pw, ph),
                    (pl - left, pt - top),
                    pcol,
                );
            }
            if shadow > 0.0 && border > 0.0 {
                let mut shadow_mask =
                    coverage(&path, None, w, h, dx + shadow as f32, dy + shadow as f32);
                let ring = coverage(
                    &path,
                    Some((2.0 * border) as f32),
                    w,
                    h,
                    dx + shadow as f32,
                    dy + shadow as f32,
                );
                for (s, r) in shadow_mask.iter_mut().zip(ring) {
                    *s = (*s).max(r);
                }
                blend_mask_onto_rgba(
                    &mut base_rgba,
                    (w, h),
                    &shadow_mask,
                    (w, h),
                    (0, 0),
                    shadow_col,
                );
            }
            if border > 0.0 {
                blend_mask_onto_rgba(
                    &mut base_rgba,
                    (w, h),
                    &outline_mask,
                    (w, h),
                    (0, 0),
                    outline_col,
                );
            }
            let mut plain_rgba = base_rgba.clone();
            let mut sung_rgba = base_rgba;
            blend_mask_onto_rgba(
                &mut plain_rgba,
                (w, h),
                &glyph_mask,
                (w, h),
                (0, 0),
                primary_col,
            );
            blend_mask_onto_rgba(
                &mut sung_rgba,
                (w, h),
                &glyph_mask,
                (w, h),
                (0, 0),
                highlight_col,
            );
            (
                LineSprite {
                    left,
                    top,
                    w,
                    h,
                    rgba: plain_rgba,
                },
                LineSprite {
                    left,
                    top,
                    w,
                    h,
                    rgba: sung_rgba,
                },
            )
        } else {
            (
                LineSprite {
                    left: 0,
                    top: 0,
                    w: 0,
                    h: 0,
                    rgba: Vec::new(),
                },
                LineSprite {
                    left: 0,
                    top: 0,
                    w: 0,
                    h: 0,
                    rgba: Vec::new(),
                },
            )
        };

        // Per-word highlight masks (0.0 px aligned with the stationary active line)
        let mut word_masks = Vec::with_capacity(line.spans.len());
        for span in &line.spans {
            let mut w_pb = tiny_skia::PathBuilder::new();
            for g in &shaped.glyphs {
                if g.cluster >= span.byte_start && g.cluster < span.byte_end {
                    let mut sink = PathSink {
                        pb: &mut w_pb,
                        x: (x0 + (g.x + g.dx) * units_to_px) as f32,
                        y: (baseline - g.dy * units_to_px) as f32,
                        scale: units_to_px as f32,
                    };
                    face.outline_glyph(ttf_parser::GlyphId(g.glyph), &mut sink);
                }
            }
            if let Some(w_path) = w_pb.finish() {
                let wb = w_path.bounds();
                let wl = (wb.left() as f64).floor() as i64 - 1;
                let wt = (wb.top() as f64).floor() as i64 - 1;
                let ww = ((wb.right() as f64).ceil() as i64 - wl + 1).max(1) as usize;
                let wh = ((wb.bottom() as f64).ceil() as i64 - wt + 1).max(1) as usize;
                let word_text = &line.text[span.byte_start..span.byte_end];
                let word_rtl = if is_rtl {
                    detect_language(word_text) == "he"
                        || !word_text.chars().any(|c| c.is_ascii_alphanumeric())
                } else {
                    false
                };
                word_masks.push(ScrollWordMask {
                    left: wl,
                    top: wt,
                    w: ww,
                    h: wh,
                    start: span.start,
                    end: span.end,
                    rtl: word_rtl,
                    mask: coverage(&w_path, None, ww, wh, -wl as f32, -wt as f32),
                });
            }
        }

        line_assets.push(ScrollLineAsset {
            plain,
            sung,
            words: word_masks,
        });
    }

    let frames = ((duration * fps) - 1e-9).ceil().max(1.0) as usize;
    Ok(Some(ScrollingSong {
        plan,
        intro_backdrop,
        lyrics_backdrop,
        lines: line_assets,
        highlight_color: highlight_col,
        fps,
        frames,
    }))
}

/// Worker-local cache for rendering consecutive frames of a `ScrollingSong` with minimal YUV conversions.
#[derive(Default)]
struct ScrollRenderCache {
    intro_yuv: Option<Vec<u8>>,
    lyrics_bg_yuv: Option<Vec<u8>>,
    cached_step: Option<usize>,
    step_base_rgb: Option<Frame>,
    step_base_yuv: Vec<u8>,
    work_rgb: Option<Frame>,
    current_yuv: Vec<u8>,
    applied_words: usize,
    partial_rect: Option<Rect>,
    scratch_rgb: Option<Frame>,
}

impl ScrollingSong {
    /// Render frame `frame_idx` as a YUV 4:2:0 buffer. Stationary frames reuse the cached 4-row step layout and only
    /// update the active word's dirty rectangle; transition frames composite the 4-5 gliding sprites cleanly.
    fn render_frame_yuv(&self, frame_idx: usize, cache: &mut ScrollRenderCache) -> Vec<u8> {
        let t = (frame_idx as f64 + 0.5) / self.fps;
        if t < self.plan.window_appears {
            return cache
                .intro_yuv
                .get_or_insert_with(|| to_yuv420(&self.intro_backdrop))
                .clone();
        }

        let cx = (OUTPUT_W / 2) as i64;
        let (pos, active_step, in_transition) = self.plan.position_at(t);

        if !in_transition {
            // Rebuild the 4-row stationary base only when the active step index changes
            if cache.cached_step != Some(active_step) || cache.step_base_rgb.is_none() {
                let mut base = self.lyrics_backdrop.clone();
                for offset in -1isize..=2isize {
                    let li = active_step as isize + offset;
                    if li < 0 || li >= self.lines.len() as isize {
                        continue;
                    }
                    let asset = &self.lines[li as usize];
                    let sprite = if offset < 0 {
                        &asset.sung
                    } else {
                        &asset.plain
                    };
                    let cy = (SCROLL_FOCUS_Y + offset as f64 * SCROLL_ROW_PITCH).round() as i64;
                    let op = scroll_lane_opacity(offset as f64);
                    composite_scroll_sprite(&mut base, sprite, cx, cy, op);
                }
                let base_yuv = to_yuv420(&base);
                cache.work_rgb = Some(base.clone());
                cache.step_base_rgb = Some(base);
                cache.step_base_yuv = base_yuv.clone();
                cache.current_yuv = base_yuv;
                cache.cached_step = Some(active_step);
                cache.applied_words = 0;
                cache.partial_rect = None;
            }

            let words = &self.lines[active_step].words;
            let done_count = words.iter().take_while(|w| t >= w.end).count();
            if done_count < cache.applied_words {
                cache.work_rgb = cache.step_base_rgb.clone();
                cache.current_yuv = cache.step_base_yuv.clone();
                cache.applied_words = 0;
                cache.partial_rect = None;
            }

            let cy = SCROLL_FOCUS_Y.round() as i64;
            let work = cache.work_rgb.as_mut().expect("work_rgb initialized");
            let mut dirty = cache.partial_rect.take();
            for wm in &words[cache.applied_words..done_count] {
                draw_scroll_word_mask(work, wm, cx, cy, 1.0, self.highlight_color);
                if let Some(r) = scroll_word_rect(wm, cx, cy) {
                    dirty = Some(union(dirty, r));
                }
            }
            cache.applied_words = done_count;

            // Any words currently mid-sweep (usually at most 1)
            let mut saved: Vec<(Rect, Vec<u8>)> = Vec::new();
            for wm in &words[done_count..] {
                if t > wm.start && t < wm.end {
                    let fill = ((t - wm.start) / (wm.end - wm.start).max(1e-6)).clamp(0.0, 1.0);
                    if let Some(rect) = scroll_word_rect(wm, cx, cy) {
                        saved.push((rect, copy_rect(&work.rgb, rect)));
                        draw_scroll_word_mask(work, wm, cx, cy, fill, self.highlight_color);
                        dirty = Some(union(dirty, rect));
                    }
                }
            }

            if let Some(rect) = dirty {
                convert_region(&work.rgb, &mut cache.current_yuv, rect);
            }
            let out = cache.current_yuv.clone();
            if !saved.is_empty() {
                let mut combined: Option<Rect> = None;
                for (rect, plain) in saved.into_iter().rev() {
                    paste_rect(&mut work.rgb, rect, &plain);
                    combined = Some(union(combined, rect));
                }
                cache.partial_rect = combined;
            }
            return out;
        }

        // Smooth glide frame (only ~9 frames per line transition): composite 4-5 visible lines onto lyrics_backdrop
        let bg_yuv = cache
            .lyrics_bg_yuv
            .get_or_insert_with(|| to_yuv420(&self.lyrics_backdrop));
        let scratch = cache
            .scratch_rgb
            .get_or_insert_with(|| self.lyrics_backdrop.clone());
        let band_y0 = (SCROLL_TOP_CLIP.max(0) as usize) & !1;
        let band_y1 = ((SCROLL_BOT_CLIP as usize + 1) & !1).min(OUTPUT_H);
        let row_bytes = OUTPUT_W * 3;
        scratch.rgb[band_y0 * row_bytes..band_y1 * row_bytes]
            .copy_from_slice(&self.lyrics_backdrop.rgb[band_y0 * row_bytes..band_y1 * row_bytes]);

        let first = active_step.saturating_sub(1);
        let last = (active_step + 3).min(self.lines.len().saturating_sub(1));
        for (li, asset) in self.lines.iter().enumerate().take(last + 1).skip(first) {
            let rel = li as f64 - pos;
            let op = scroll_lane_opacity(rel);
            if op <= 0.004 {
                continue;
            }
            let sprite = if li <= active_step {
                &asset.sung
            } else {
                &asset.plain
            };
            let cy = (SCROLL_FOCUS_Y + rel * SCROLL_ROW_PITCH).round() as i64;
            composite_scroll_sprite(scratch, sprite, cx, cy, op);
        }

        let mut out = bg_yuv.clone();
        convert_region(&scratch.rgb, &mut out, (0, band_y0, OUTPUT_W, band_y1));
        out
    }
}

/// A stretch of the movie
enum Segment {
    /// A song's lyrics screens, drawn while the movie is encoded
    Lyrics(LyricsSong),
    /// A song in Step-Up Scrolling Window mode, drawn frame-by-frame from pre-rasterized line sprites
    ScrollingLyrics(ScrollingSong),
    /// A karaoke video imported as it is: its pictures are decoded and fitted while the movie is encoded, so that a
    /// whole song of different pictures never has to be held in memory at once. `frames` pictures at the movie's rate.
    Imported { path: PathBuf, frames: usize },
    /// One static 1920x1080 frame held for `frames` frames (hida question/answer slide or custom image/text slide)
    Still { frame: Frame, frames: usize },
}

/// What a group of pictures is made of
enum Work<'a> {
    /// Frames `start..end` of a song's lyrics screens, drawn right before they are encoded
    Lyrics {
        song: &'a LyricsSong,
        start: usize,
        end: usize,
    },
    /// Frames `start..end` of a Step-Up Scrolling Window song
    ScrollingLyrics {
        song: &'a ScrollingSong,
        start: usize,
        end: usize,
    },
    /// Pictures of an imported video, still to be fitted onto the canvas
    Video(Vec<std::sync::Arc<h264::SourceFrame>>),
    /// A static frame repeated `frames` times
    Still { frame: &'a Frame, frames: usize },
}

/// Pictures encoded together: they start with a keyframe and need nothing from other groups
struct Group<'a> {
    work: Work<'a>,
    keyframe_interval: u32,
    /// Pictures of an imported video (see `VideoEncoder::new`)
    imported: bool,
}

/// Pictures per group of an imported video (a keyframe every two seconds at 25 pictures per second)
const IMPORT_GROUP: usize = 50;

/// Every frame lasts one tick of this many per frame (one tick per thousandth of a frame keeps every frame the same length)
const FRAME_TICKS: u64 = 1000;

/// Encode one group of pictures (the first of them a keyframe). The pictures are made one at a time and let go as soon as
/// they are encoded, so the memory use does not depend on how long the movie is.
fn encode_group(
    group: &Group,
    frames_done: &std::sync::atomic::AtomicUsize,
    total_frames: usize,
    progress: &Option<Progress>,
) -> Result<Encoded, String> {
    let mut encoder = VideoEncoder::new(group.keyframe_interval, group.imported)?;
    let mut samples: Vec<OutSample> = Vec::new();
    let mut encode_frame = |encoder: &mut VideoEncoder, yuv: &[u8]| -> Result<(), String> {
        let (data, sync) = encoder.encode(yuv)?;
        match samples.last_mut() {
            // A skipped frame: the previous picture just lasts longer
            Some(last) if data.is_empty() => last.duration += FRAME_TICKS as u32,
            _ => samples.push(OutSample {
                data,
                duration: FRAME_TICKS as u32,
                cts: 0,
                sync,
            }),
        }
        // Every frame counts, so the bar moves smoothly instead of once per group of pictures
        let finished = frames_done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        report_at_least(
            progress,
            PICTURE_SHARE * finished as f64 / total_frames as f64,
        );
        Ok(())
    };
    match &group.work {
        Work::Lyrics { song, start, end } => {
            let mut cache = ScreenCache::default();
            let mut n = *start;
            while n < *end {
                // The run of frames with the same screen that frame n is in (cut at the end of the group)
                let (mut run_start, mut ri) = (0, 0);
                while run_start + song.runs[ri].1 <= n {
                    run_start += song.runs[ri].1;
                    ri += 1;
                }
                let (screen, run_len) = song.runs[ri];
                let take = (run_start + run_len - n).min(end - n);
                let yuv = if screen == usize::MAX {
                    to_yuv420(&song.backdrop)
                } else {
                    song.plan.render_yuv(screen, &song.backdrop, &mut cache)?
                };
                for _ in 0..take {
                    encode_frame(&mut encoder, &yuv)?;
                }
                n += take;
            }
        }
        Work::ScrollingLyrics { song, start, end } => {
            let mut cache = ScrollRenderCache::default();
            for n in *start..*end {
                let yuv = song.render_frame_yuv(n, &mut cache);
                encode_frame(&mut encoder, &yuv)?;
            }
        }
        Work::Video(frames) => {
            // Pictures of an imported video repeat when the movie runs at a higher rate: fit each one only once
            let mut fitted: Option<(*const h264::SourceFrame, Vec<u8>)> = None;
            for frame in frames {
                if !matches!(&fitted, Some((seen, _)) if std::ptr::eq(*seen, std::sync::Arc::as_ptr(frame)))
                {
                    fitted = Some((
                        std::sync::Arc::as_ptr(frame),
                        h264::fit_to_canvas(frame, OUTPUT_W, OUTPUT_H),
                    ));
                }
                if let Some((_, yuv)) = &fitted {
                    encode_frame(&mut encoder, yuv)?;
                }
            }
        }
        Work::Still { frame, frames } => {
            let yuv = to_yuv420(frame);
            for _ in 0..*frames {
                encode_frame(&mut encoder, &yuv)?;
            }
        }
    }
    Ok((samples, encoder.sps, encoder.pps))
}

/// Encoded tracks being assembled (a song, or a whole performance one song after another).
struct Movie {
    progress: Option<Progress>,
    fps: f64,
    /// What to encode, in order (encoded in finish, a group of pictures per thread)
    segments: Vec<Segment>,
    keyframe_interval: usize,
    video_timescale: u32,
    /// Video time of the frames added so far, in the video timescale
    video_time: u64,
    pcm: Vec<f32>,
    audio_rate: u32,
    audio_channels: usize,
}

impl Movie {
    fn new(
        fps: f64,
        audio_rate: u32,
        audio_channels: usize,
        progress: Option<Progress>,
    ) -> Result<Movie, String> {
        // x264's default keyframe interval
        let timescale = (fps * FRAME_TICKS as f64).round() as u32;
        Ok(Movie {
            progress,
            fps,
            segments: Vec::new(),
            keyframe_interval: 250,
            video_timescale: timescale,
            video_time: 0,
            pcm: Vec::new(),
            audio_rate,
            audio_channels,
        })
    }

    /// Draw and encode everything collected. Every group of pictures starts with a keyframe and is independent of the
    /// others, so the groups are encoded on all cores at once; one thread feeds them (an imported video is decoded there,
    /// one group at a time, so only a few groups are ever in memory; a song's lyrics are drawn by the encoding threads,
    /// each picture right before it is encoded). Keeping all drawn pictures took several GB for a long performance, and
    /// the system ended the app when it ran out.
    fn encode_video(&self) -> Result<Encoded, String> {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let keyint = self.keyframe_interval.max(1);
        let total_frames: usize = self
            .segments
            .iter()
            .map(|s| match s {
                Segment::Lyrics(song) => song.frames,
                Segment::ScrollingLyrics(song) => song.frames,
                Segment::Imported { frames, .. } => *frames,
                Segment::Still { frames, .. } => *frames,
            })
            .sum::<usize>()
            .max(1);
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .max(1);
        let (sender, receiver) = std::sync::mpsc::sync_channel::<(usize, Group)>(workers);
        let receiver = std::sync::Mutex::new(receiver);
        let failed = AtomicBool::new(false);
        let frames_done = AtomicUsize::new(0);
        type Done = (usize, Vec<OutSample>, Vec<u8>, Vec<u8>);
        type Collected = (Result<(), String>, Vec<Result<Vec<Done>, String>>);
        let (produced, results): Collected = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..workers)
                .map(|_| {
                    scope.spawn(|| -> Result<Vec<Done>, String> {
                        let mut done = Vec::new();
                        let mut error: Option<String> = None;
                        loop {
                            let next = receiver.lock().unwrap_or_else(|e| e.into_inner()).recv();
                            let Ok((i, group)) = next else { break };
                            if error.is_some() {
                                continue; // keep emptying the channel so the feeding thread never blocks
                            }
                            match encode_group(&group, &frames_done, total_frames, &self.progress) {
                                Ok((samples, sps, pps)) => done.push((i, samples, sps, pps)),
                                Err(e) => {
                                    failed.store(true, Ordering::Relaxed);
                                    error = Some(e);
                                }
                            }
                        }
                        match error {
                            Some(e) => Err(e),
                            None => Ok(done),
                        }
                    })
                })
                .collect();
            let produced = self.feed_groups(keyint, &sender, &failed);
            drop(sender);
            let results = handles
                .into_iter()
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err("video encoder thread failed".into()))
                })
                .collect();
            (produced, results)
        });
        let mut all: Vec<Done> = Vec::new();
        for r in results {
            all.extend(r?);
        }
        produced?;
        all.sort_by_key(|d| d.0);
        let (mut samples, mut sps, mut pps) = (Vec::new(), Vec::new(), Vec::new());
        for (i, s, a, b) in all {
            if i == 0 {
                sps = a;
                pps = b;
            }
            samples.extend(s);
        }
        Ok((samples, sps, pps))
    }

    /// Hand the groups of pictures to the encoding threads, in order.
    fn feed_groups<'a>(
        &'a self,
        keyint: usize,
        sender: &std::sync::mpsc::SyncSender<(usize, Group<'a>)>,
        failed: &std::sync::atomic::AtomicBool,
    ) -> Result<(), String> {
        use std::sync::atomic::Ordering;
        let mut index = 0;
        let mut send = |group: Group<'a>| -> bool {
            let sent = sender.send((index, group)).is_ok();
            index += 1;
            sent && !failed.load(Ordering::Relaxed)
        };
        for segment in &self.segments {
            match segment {
                Segment::Lyrics(song) => {
                    for start in (0..song.frames).step_by(keyint) {
                        let work = Work::Lyrics {
                            song,
                            start,
                            end: (start + keyint).min(song.frames),
                        };
                        if !send(Group {
                            work,
                            keyframe_interval: keyint as u32,
                            imported: false,
                        }) {
                            return Ok(());
                        }
                    }
                }
                Segment::ScrollingLyrics(song) => {
                    for start in (0..song.frames).step_by(keyint) {
                        let work = Work::ScrollingLyrics {
                            song,
                            start,
                            end: (start + keyint).min(song.frames),
                        };
                        if !send(Group {
                            work,
                            keyframe_interval: keyint as u32,
                            imported: false,
                        }) {
                            return Ok(());
                        }
                    }
                }
                Segment::Imported { path, frames } => {
                    let mut reader = h264::FrameReader::open(path)?;
                    let mut current: Option<std::sync::Arc<h264::SourceFrame>> = None;
                    let mut upcoming = reader.next_frame()?;
                    let mut pictures: Vec<std::sync::Arc<h264::SourceFrame>> = Vec::new();
                    for n in 0..*frames {
                        // The picture shown at this moment of the video: the last one that has started
                        let at = n as f64 / self.fps + 0.001;
                        while upcoming
                            .as_ref()
                            .is_some_and(|f| f.time <= at || current.is_none())
                        {
                            current = upcoming.take().map(std::sync::Arc::new);
                            upcoming = reader.next_frame()?;
                        }
                        pictures.push(current.clone().ok_or("בסרטון אין תמונות")?);
                        if pictures.len() >= IMPORT_GROUP
                            && !send(Group {
                                work: Work::Video(std::mem::take(&mut pictures)),
                                keyframe_interval: IMPORT_GROUP as u32,
                                imported: true,
                            })
                        {
                            return Ok(());
                        }
                    }
                    if !pictures.is_empty()
                        && !send(Group {
                            work: Work::Video(pictures),
                            keyframe_interval: IMPORT_GROUP as u32,
                            imported: true,
                        })
                    {
                        return Ok(());
                    }
                }
                Segment::Still { frame, frames } => {
                    for start in (0..*frames).step_by(keyint) {
                        let count = (start + keyint).min(*frames) - start;
                        if !send(Group {
                            work: Work::Still {
                                frame,
                                frames: count,
                            },
                            keyframe_interval: keyint as u32,
                            imported: false,
                        }) {
                            return Ok(());
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Add one song: its screens for `length` seconds and its audio (padded or cut to the same length). Nothing is
    /// drawn yet; that happens in `encode_video`.
    fn add_song(
        &mut self,
        plan: ScreenPlan,
        backdrop: Frame,
        length: f64,
        pcm: Option<&audio::Pcm>,
    ) -> Result<(), String> {
        let count = plan.count();
        let segment_start = self.video_time;
        let fps = self.fps;
        // Each change moves to the first frame at or after it, so every screen lasts whole frames
        let first_frame: Vec<i64> = plan
            .times
            .iter()
            .map(|t| (py::round_to(t * fps, 6)).ceil() as i64)
            .collect();
        let frames = ((length * fps) - 1e-9).ceil().max(1.0) as i64;
        // Runs of frames showing the same screen: (screen, frames)
        let valid: Vec<usize> = (0..count)
            .filter(|&i| first_frame[i + 1] > first_frame[i])
            .collect();
        let mut runs: Vec<(usize, usize)> = Vec::new();
        let mut at = 0;
        for n in 0..frames {
            while at + 1 < valid.len() && first_frame[valid[at + 1]] <= n {
                at += 1;
            }
            let screen = match valid.get(at) {
                _ if count == 0 => usize::MAX,
                Some(&i) if first_frame[i] <= n => i,
                _ => 0,
            };
            match runs.last_mut() {
                Some(last) if last.0 == screen => last.1 += 1,
                _ => runs.push((screen, 1)),
            }
        }
        let frames = frames as usize;
        self.segments.push(Segment::Lyrics(LyricsSong {
            plan,
            backdrop,
            runs,
            frames,
        }));
        self.video_time += frames as u64 * FRAME_TICKS;
        self.add_audio(segment_start, pcm);
        Ok(())
    }

    /// Add one regular song (Step-Up Scrolling Window when enabled & line-timed, else classic verse-by-verse).
    fn add_lyrics_song(
        &mut self,
        song: &Song,
        song_theme: &Theme,
        duration: f64,
        pcm: Option<&audio::Pcm>,
    ) -> Result<(), String> {
        let bd = backdrop(song_theme, background::render(song, song_theme));
        if song.uses_scrolling_lyrics() {
            if let Some(scrolling) =
                build_scrolling_song(song, song_theme, bd.clone(), duration, self.fps)?
            {
                let segment_start = self.video_time;
                let frames = scrolling.frames;
                self.segments.push(Segment::ScrollingLyrics(scrolling));
                self.video_time += frames as u64 * FRAME_TICKS;
                self.add_audio(segment_start, pcm);
                return Ok(());
            }
        }
        let script = generate_ass_subtitles(song, duration, song_theme);
        let plan = ScreenPlan::new(&script);
        self.add_song(plan, bd, duration, pcm)
    }

    /// Add a karaoke video as it is, for `length` seconds, with its own sound (padded or cut to the same length).
    fn add_imported(
        &mut self,
        path: &Path,
        length: f64,
        pcm: Option<&audio::Pcm>,
    ) -> Result<(), String> {
        let segment_start = self.video_time;
        let frames = ((length * self.fps) - 1e-9).ceil().max(1.0) as usize;
        self.segments.push(Segment::Imported {
            path: path.to_path_buf(),
            frames,
        });
        self.video_time += frames as u64 * FRAME_TICKS;
        self.add_audio(segment_start, pcm);
        Ok(())
    }

    /// Add one static 1920x1080 slide held for `length` seconds, with optional background audio (or silence).
    fn add_still(
        &mut self,
        frame: Frame,
        length: f64,
        pcm: Option<&audio::Pcm>,
    ) -> Result<(), String> {
        let segment_start = self.video_time;
        let frames = ((length * self.fps) - 1e-9).ceil().max(1.0) as usize;
        self.segments.push(Segment::Still { frame, frames });
        self.video_time += frames as u64 * FRAME_TICKS;
        self.add_audio(segment_start, pcm);
        Ok(())
    }

    /// Audio covering the same span as the video added since `segment_start`
    fn add_audio(&mut self, segment_start: u64, pcm: Option<&audio::Pcm>) {
        let video_secs = (self.video_time - segment_start) as f64 / self.video_timescale as f64;
        let want = (video_secs * self.audio_rate as f64).round() as usize * self.audio_channels;
        let start = self.pcm.len();
        if let Some(p) = pcm {
            let converted = convert_pcm(p, self.audio_rate, self.audio_channels);
            self.pcm
                .extend_from_slice(&converted[..converted.len().min(want)]);
        }
        self.pcm.resize(start + want, 0.0);
    }

    fn finish(self, out_path: &Path, audio_bitrate: u32) -> Result<(), String> {
        let (video_samples, sps, pps) = self.encode_video()?;
        report(&self.progress, PICTURE_SHARE);
        let mut aac = AacEncoder::new(self.audio_rate, self.audio_channels, audio_bitrate)?;
        let frames = self.pcm.len() / self.audio_channels;
        let units = aac.encode_all(&self.pcm)?;
        let audio_samples: Vec<OutSample> = units
            .into_iter()
            .map(|data| OutSample {
                data,
                duration: 1024,
                cts: 0,
                sync: true,
            })
            .collect();
        let video = OutTrack {
            handler: *b"vide",
            timescale: self.video_timescale,
            sample_entry: mp4::avc1_entry(OUTPUT_W as u16, OUTPUT_H as u16, &sps, &pps),
            width: OUTPUT_W as u32,
            height: OUTPUT_H as u32,
            edits: Vec::new(),
            samples: video_samples,
        };
        // The edit list skips the encoder's priming samples, so sound and picture start together
        let audio_ms = (frames as u64 * 1000 + self.audio_rate as u64 / 2) / self.audio_rate as u64;
        let audio = OutTrack {
            handler: *b"soun",
            timescale: self.audio_rate,
            sample_entry: mp4::mp4a_entry(
                self.audio_channels as u16,
                self.audio_rate,
                &aac.config,
                audio_bitrate,
            ),
            width: 0,
            height: 0,
            edits: vec![(audio_ms, aac.delay as i64)],
            samples: audio_samples,
        };
        let progress = self.progress;
        mp4::write_movie(out_path, &[video, audio])?;
        report(&progress, 1.0);
        Ok(())
    }
}

/// Audio resampled (linear) and remixed to the movie's format, for a performance whose songs differ.
fn convert_pcm(p: &audio::Pcm, rate: u32, channels: usize) -> Vec<f32> {
    let p_channels = p.channels.max(1);
    let frames_in = p.samples.len() / p_channels;
    let pick = |frame: usize, ch: usize| -> f32 {
        let base = frame * p_channels;
        if channels == p_channels {
            p.samples[base + ch]
        } else if channels == 1 {
            (0..p_channels.min(2))
                .map(|c| p.samples[base + c])
                .sum::<f32>()
                / p_channels.min(2) as f32
        } else {
            p.samples[base + ch.min(p_channels - 1)]
        }
    };
    if p.rate == rate && channels == p_channels {
        return p.samples.clone();
    }
    let frames_out = (frames_in as f64 * rate as f64 / p.rate as f64).round() as usize;
    let mut out = Vec::with_capacity(frames_out * channels);
    for n in 0..frames_out {
        let pos = n as f64 * p.rate as f64 / rate as f64;
        let i = pos.floor() as usize;
        let frac = (pos - i as f64) as f32;
        for ch in 0..channels {
            let a = if i < frames_in { pick(i, ch) } else { 0.0 };
            let b = if i + 1 < frames_in {
                pick(i + 1, ch)
            } else {
                a
            };
            out.push(a + (b - a) * frac);
        }
    }
    out
}

/// A song's audio (decoded) and length: the audio file's length as ffprobe reported it, else the song's stored
/// duration, else derived from the verses.
fn song_audio(song: &Song) -> (Option<audio::Pcm>, f64) {
    // An imported karaoke video brings its own sound; use the pitch-shifted copy when pitch_semitones != 0
    let audio_path = if song.is_video() {
        song.effective_video_file()
    } else {
        song.effective_audio_file()
    };
    let mut duration = song.duration.unwrap_or(0.0);
    let mut pcm = None;
    if let Some(path) = &audio_path {
        let probed = audio::probe_duration(path);
        if probed > 0.0 {
            duration = probed;
        }
        match audio::decode(path) {
            Ok(p) => pcm = Some(audio::to_stereo_or_mono(p)),
            Err(e) => crate::log::warn(&format!(
                "Audio of {} could not be decoded: {}",
                path.display(),
                e
            )),
        }
    }
    if duration <= 0.0 {
        let verses: Vec<&Verse> = song.verses.iter().filter(|v| v.is_timed()).collect();
        duration = if verses.is_empty() {
            15.0
        } else {
            verses
                .iter()
                .map(|v| v.end().unwrap_or_else(|| v.start() + 5.0))
                .fold(f64::NEG_INFINITY, f64::max)
                + 3.0
        };
    }
    (pcm, duration)
}

fn output_path(prefix: &str) -> Result<PathBuf, String> {
    let dir = &paths().videos;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    Ok(dir.join(format!(
        "{}_{}.mp4",
        py::clean_prefix(prefix),
        py::time_now() as i64
    )))
}

/// Constant frame rate used at least for songs whose words are highlighted one by one: at low rates two words sung
/// within a few frames of each other would light up on the same frame.
pub const KARAOKE_FRAME_RATE: f64 = 25.0;

fn has_word_timing(song: &Song) -> bool {
    song.verses.iter().any(|v| karaoke_steps(v).is_some())
}

fn imported_video(song: &Song) -> Option<PathBuf> {
    song.imported_video_path()
}

/// Render several songs one after another into one MP4.
fn render_songs(
    songs: &[Song],
    theme: &Theme,
    frame_rate: f64,
    out_path: &Path,
    progress: Option<Progress>,
) -> Result<(), String> {
    let frame_rate = if songs.iter().any(has_word_timing) {
        frame_rate.max(KARAOKE_FRAME_RATE)
    } else {
        frame_rate
    };
    // An imported video keeps its own smoothness: the movie runs at least at its rate (the whole movie has one rate)
    let mut frame_rate = frame_rate;
    for song in songs {
        if song.is_video() && imported_video(song).is_none() {
            return Err(format!("קובץ הסרטון של השיר \"{}\" חסר", song.title()));
        }
        if let Some(path) = imported_video(song) {
            let info = h264::probe(&path).map_err(|e| format!("{}: {}", song.title(), e))?;
            frame_rate = frame_rate.max(info.fps.round().min(MAX_FRAME_RATE));
        }
    }
    let prepared: Vec<(Option<audio::Pcm>, f64)> = songs.iter().map(song_audio).collect();
    // One audio format for the whole file: the first song's, else 44.1 kHz stereo (as the silent track was)
    let (rate, channels, bitrate) = match prepared.iter().find_map(|(p, _)| p.as_ref()) {
        Some(p) => (p.rate, p.channels, 192_000),
        None => (44_100, 2, 128_000),
    };
    let mut movie = Movie::new(frame_rate, rate, channels, progress)?;
    for (song, (pcm, duration)) in songs.iter().zip(&prepared) {
        if let Some(path) = imported_video(song) {
            movie.add_imported(&path, *duration, pcm.as_ref())?;
            continue;
        }
        let theme = &theme.for_song(song);
        movie.add_lyrics_song(song, theme, *duration, pcm.as_ref())?;
    }
    movie.finish(out_path, bitrate)
}

/// Render a 1080p MP4 karaoke video for a song; returns its path.
pub fn generate_karaoke_video(
    song: &Song,
    filename_prefix: &str,
    theme: Option<&Dict>,
    frame_rate: f64,
    progress: Option<Progress>,
) -> Result<PathBuf, String> {
    let frame_rate = check_frame_rate(frame_rate)?;
    let theme = resolve_theme(theme);
    let id = if song.id.is_empty() {
        filename_prefix
    } else {
        &song.id
    };
    let out = output_path(id)?;
    render_songs(
        std::slice::from_ref(song),
        &theme,
        frame_rate,
        &out,
        progress,
    )?;
    Ok(out)
}

/// Blit an RGB image `(iw, ih)` onto `frame` at `(dst_x, dst_y)`, optionally with a white border.
fn blit_rgb(
    frame: &mut Frame,
    img: &[u8],
    iw: usize,
    ih: usize,
    dst_x: i64,
    dst_y: i64,
    white_border: i64,
) {
    if white_border > 0 {
        let bx0 = (dst_x - white_border).max(0) as usize;
        let by0 = (dst_y - white_border).max(0) as usize;
        let bx1 = (dst_x + iw as i64 + white_border).min(OUTPUT_W as i64) as usize;
        let by1 = (dst_y + ih as i64 + white_border).min(OUTPUT_H as i64) as usize;
        for y in by0..by1 {
            for x in bx0..bx1 {
                let off = (y * OUTPUT_W + x) * 3;
                frame.rgb[off] = 255;
                frame.rgb[off + 1] = 255;
                frame.rgb[off + 2] = 255;
            }
        }
    }
    for y in 0..ih {
        let dy = dst_y + y as i64;
        if dy < 0 || dy >= OUTPUT_H as i64 {
            continue;
        }
        for x in 0..iw {
            let dx = dst_x + x as i64;
            if dx < 0 || dx >= OUTPUT_W as i64 {
                continue;
            }
            let src = (y * iw + x) * 3;
            let dst = (dy as usize * OUTPUT_W + dx as usize) * 3;
            frame.rgb[dst..dst + 3].copy_from_slice(&img[src..src + 3]);
        }
    }
}

/// Split an RTL line into alternating RTL and embedded ASCII-alphanumeric LTR runs so Hebrew + numbers/English
/// render cleanly in visual order on MP4 hida & custom slides.
fn split_card_rtl_runs(text: &str) -> Vec<(usize, usize, bool)> {
    let mut runs = Vec::new();
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut i = 0;
    let mut rtl_start = 0;
    while i < chars.len() {
        if chars[i].1.is_ascii_alphanumeric() {
            let ltr_start = chars[i].0;
            let mut j = i + 1;
            let mut last_alnum = i;
            while j < chars.len() {
                let c = chars[j].1;
                if c.is_ascii_alphanumeric() {
                    last_alnum = j;
                    j += 1;
                } else if matches!(c, ' ' | '-' | '.' | ':' | '/' | ',' | '\'' | '–') {
                    j += 1;
                } else {
                    break;
                }
            }
            let ltr_end = chars.get(last_alnum + 1).map_or(text.len(), |&(b, _)| b);
            if ltr_start > rtl_start {
                runs.push((rtl_start, ltr_start, true));
            }
            runs.push((ltr_start, ltr_end, false));
            i = last_alnum + 1;
            rtl_start = ltr_end;
        } else {
            i += 1;
        }
    }
    if rtl_start < text.len() {
        runs.push((rtl_start, text.len(), true));
    }
    runs
}

/// Shape one line visually (handling RTL Hebrew + embedded LTR numbers/English).
fn shape_card_line(font: &Font, text: &str, is_rtl: bool) -> ShapedLine {
    let face = font.face();
    let mut glyphs = Vec::new();
    let mut pen = 0.0;
    let mut push_run = |slice: &str, rtl: bool| {
        if slice.is_empty() {
            return;
        }
        let mut buf = rustybuzz::UnicodeBuffer::new();
        buf.push_str(slice);
        buf.set_direction(if rtl {
            rustybuzz::Direction::RightToLeft
        } else {
            rustybuzz::Direction::LeftToRight
        });
        let out = rustybuzz::shape(&face, &[], buf);
        for (info, pos) in out.glyph_infos().iter().zip(out.glyph_positions()) {
            glyphs.push(Placed {
                glyph: info.glyph_id as u16,
                x: pen,
                dx: pos.x_offset as f64,
                dy: pos.y_offset as f64,
                cluster: info.cluster as usize,
            });
            pen += pos.x_advance as f64;
        }
    };
    if is_rtl {
        for (s, e, rtl) in split_card_rtl_runs(text).into_iter().rev() {
            push_run(&text[s..e], rtl);
        }
    } else {
        push_run(text, false);
    }
    ShapedLine { glyphs, width: pen }
}

/// Wrap text into visual lines fitting `max_width_px` using the given font & scale.
fn wrap_card_lines(
    font: &Font,
    text: &str,
    units_to_px: f64,
    max_width_px: f64,
    is_rtl: bool,
) -> Vec<String> {
    let mut out = Vec::new();
    for para in text.split('\n') {
        let para = para.trim();
        if para.is_empty() {
            out.push(String::new());
            continue;
        }
        let words: Vec<&str> = para.split_whitespace().collect();
        let mut cur = String::new();
        for word in words {
            let candidate = if cur.is_empty() {
                word.to_string()
            } else {
                format!("{} {}", cur, word)
            };
            if !cur.is_empty()
                && shape_card_line(font, &candidate, is_rtl).width * units_to_px > max_width_px
            {
                out.push(cur);
                cur = word.to_string();
            } else {
                cur = candidate;
            }
        }
        if !cur.is_empty() {
            out.push(cur);
        }
    }
    out
}

/// Render a 1920x1080 frame for a hida (question/answer) or custom image/text slide.
fn render_card_frame(
    label: Option<(&str, (u8, u8, u8))>,
    body: &str,
    image_path: Option<&Path>,
    short_caption: bool,
    bold_body: bool,
) -> Result<Frame, String> {
    let full_text = match label {
        Some((lbl, _)) if !body.trim().is_empty() => format!("{} {}", lbl, body.trim()),
        Some((lbl, _)) => lbl.to_string(),
        None => body.trim().to_string(),
    };
    let has_text = !full_text.is_empty();
    let decoded = image_path
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| background::decode(&b).ok());
    let img_dims = decoded.as_ref().map(|(w, h, _)| (*w, *h));

    let mut frame = if !has_text {
        Frame::new((0, 0, 0))
    } else {
        Frame {
            rgb: slides::card_gradient_rgb(),
        }
    };

    let is_rtl = detect_language(&full_text) == "he";
    let (text_rect, img_rect) = slides::card_layout(has_text, img_dims, is_rtl, short_caption);

    if let (Some((iw, ih, rgb)), Some(ir)) = (decoded, img_rect) {
        let dw = (ir.w.round() as usize).max(1);
        let dh = (ir.h.round() as usize).max(1);
        let resized = background::resize_rgb(iw, ih, &rgb, dw, dh);
        let border = if has_text { 6 } else { 0 };
        blit_rgb(
            &mut frame,
            &resized,
            dw,
            dh,
            ir.x.round() as i64,
            ir.y.round() as i64,
            border,
        );
    }

    if let Some(tr) = text_rect {
        let f = font(bold_body || short_caption)?;
        let face = ttf_parser::Face::parse(f.data, 0).map_err(|e| e.to_string())?;
        let max_px = if short_caption { 86.0 } else { 62.0 };
        let min_px = 28.0;
        let mut font_px = max_px;
        let mut lines = Vec::new();
        while font_px >= min_px {
            let u2px = font_px / (f.win_ascent + f.win_descent);
            let candidate = wrap_card_lines(f, &full_text, u2px, tr.w, is_rtl);
            let total_h = candidate.len() as f64 * font_px * 1.28;
            if total_h <= tr.h || font_px <= min_px + 2.0 {
                lines = candidate;
                break;
            }
            font_px -= 3.0;
        }
        let u2px = font_px / (f.win_ascent + f.win_descent);
        let asc = f.win_ascent * u2px;
        let line_h = font_px * 1.28;
        let total_h = lines.len() as f64 * line_h;
        let start_y = tr.y + ((tr.h - total_h) / 2.0).max(0.0) + asc;
        let side_by_side = img_rect.is_some() && tr.w < 1400.0;
        let text_color = if short_caption {
            (30u8, 58u8, 95u8, 0u8)
        } else {
            (30u8, 41u8, 59u8, 0u8)
        };
        let label_color = label.map(|(_, c)| (c.0, c.1, c.2, 0u8));

        for (i, line) in lines.iter().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let shaped = shape_card_line(f, line, is_rtl);
            let width_px = shaped.width * u2px;
            let x0 = if side_by_side {
                if is_rtl {
                    tr.x + tr.w - width_px
                } else {
                    tr.x
                }
            } else {
                tr.x + (tr.w - width_px) / 2.0
            };
            let baseline = start_y + i as f64 * line_h;
            let mut pb = tiny_skia::PathBuilder::new();
            for g in &shaped.glyphs {
                let mut sink = PathSink {
                    pb: &mut pb,
                    x: (x0 + (g.x + g.dx) * u2px) as f32,
                    y: (baseline - g.dy * u2px) as f32,
                    scale: u2px as f32,
                };
                face.outline_glyph(ttf_parser::GlyphId(g.glyph), &mut sink);
            }
            if let Some(path) = pb.finish() {
                let b = path.bounds();
                let left = (b.left() as f64 - 2.0).floor() as i64;
                let top = (b.top() as f64 - 2.0).floor() as i64;
                let w = ((b.right() as f64 + 2.0).ceil() as i64 - left).max(1) as usize;
                let h = ((b.bottom() as f64 + 2.0).ceil() as i64 - top).max(1) as usize;
                let mask = coverage(&path, None, w, h, -left as f32, -top as f32);
                let col = match label_color {
                    Some(lc) if i == 0 && lines.len() == 1 => lc,
                    _ => text_color,
                };
                frame.blend(&mask, w, h, left, top, col);
            }
        }
    }

    Ok(frame)
}

fn custom_slide_audio(slide: &CustomSlide, default_sec: f64) -> (Option<audio::Pcm>, f64) {
    let media_path = if slide.kind == "video" {
        slide.video_file()
    } else {
        slide.audio_file()
    };
    let mut pcm = None;
    let mut probed = slide.duration.unwrap_or(0.0);
    if let Some(path) = &media_path {
        let d = audio::probe_duration(path);
        if d > 0.0 {
            probed = d;
        }
        if let Ok(p) = audio::decode(path) {
            pcm = Some(audio::to_stereo_or_mono(p));
        }
    }
    let fallback = if probed > 0.0 { probed } else { default_sec };
    let dur = slide.mp4_duration.filter(|d| *d > 0.0).unwrap_or(fallback);
    (pcm, dur)
}

/// Render a full performance (songs, hidot, and custom slides) into one continuous MP4.
pub fn generate_performance_video_items(
    items: &[ResolvedItem],
    filename_prefix: &str,
    theme: Option<&Dict>,
    frame_rate: f64,
    slide_durations: VideoSlideDurations,
    progress: Option<Progress>,
) -> Result<PathBuf, String> {
    let frame_rate = check_frame_rate(frame_rate)?;
    if items.is_empty() {
        return Err("No songs or slides provided for performance video".into());
    }
    // Single song with no hida: preserve legacy filename convention
    if items.len() == 1 {
        if let ResolvedItem::Song { song, hida: None } = &items[0] {
            return generate_karaoke_video(song, filename_prefix, theme, frame_rate, progress);
        }
    }
    let theme = resolve_theme(theme);
    let out = output_path(filename_prefix)?;

    let mut frame_rate = frame_rate;
    for item in items {
        match item {
            ResolvedItem::Song { song, .. } => {
                if has_word_timing(song) {
                    frame_rate = frame_rate.max(KARAOKE_FRAME_RATE);
                }
                if song.is_video() && imported_video(song).is_none() {
                    return Err(format!("קובץ הסרטון של השיר \"{}\" חסר", song.title()));
                }
                if let Some(path) = imported_video(song) {
                    let info =
                        h264::probe(&path).map_err(|e| format!("{}: {}", song.title(), e))?;
                    frame_rate = frame_rate.max(info.fps.round().min(MAX_FRAME_RATE));
                }
            }
            ResolvedItem::CustomSlide(slide) => {
                if slide.kind == "video" {
                    if let Some(vp) = slide.video_file() {
                        let info =
                            h264::probe(&vp).map_err(|e| format!("{}: {}", slide.title, e))?;
                        frame_rate = frame_rate.max(info.fps.round().min(MAX_FRAME_RATE));
                    }
                }
            }
        }
    }

    // Decode all audio upfront to choose one consistent audio format for the whole movie
    enum PreparedItem {
        Song(Option<audio::Pcm>, f64),
        Slide(Option<audio::Pcm>, f64),
    }
    let prepared: Vec<PreparedItem> = items
        .iter()
        .map(|item| match item {
            ResolvedItem::Song { song, .. } => {
                let (pcm, dur) = song_audio(song);
                PreparedItem::Song(pcm, dur)
            }
            ResolvedItem::CustomSlide(slide) => {
                let (pcm, dur) = custom_slide_audio(slide, slide_durations.custom_slide_sec);
                PreparedItem::Slide(pcm, dur)
            }
        })
        .collect();

    let first_pcm = prepared.iter().find_map(|p| match p {
        PreparedItem::Song(pcm, _) | PreparedItem::Slide(pcm, _) => pcm.as_ref(),
    });
    let (rate, channels, bitrate) = match first_pcm {
        Some(p) => (p.rate, p.channels, 192_000),
        None => (44_100, 2, 128_000),
    };

    let mut movie = Movie::new(frame_rate, rate, channels, progress)?;
    for (item, prep) in items.iter().zip(&prepared) {
        match (item, prep) {
            (ResolvedItem::CustomSlide(slide), PreparedItem::Slide(pcm, dur)) => {
                if slide.kind == "video" {
                    if let Some(vp) = slide.video_file() {
                        movie.add_imported(&vp, *dur, pcm.as_ref())?;
                        continue;
                    }
                }
                let text = slide.text.trim();
                let short_caption =
                    !text.is_empty() && text.chars().count() <= 80 && !text.contains('\n');
                let img_path = slide.image_file();
                let frame =
                    render_card_frame(None, text, img_path.as_deref(), short_caption, true)?;
                movie.add_still(frame, *dur, pcm.as_ref())?;
            }
            (ResolvedItem::Song { song, hida }, PreparedItem::Song(pcm, dur)) => {
                if let Some(h) = hida {
                    let (q_label, q_body) = slides::hida_label_and_body(h.question_text(), false);
                    let q_img = h
                        .question_image
                        .as_deref()
                        .and_then(|f| storage::hida_image_path(&song.id, f));
                    let q_frame = render_card_frame(
                        Some((q_label, (30, 58, 138))),
                        &q_body,
                        q_img.as_deref(),
                        false,
                        false,
                    )?;
                    movie.add_still(q_frame, slide_durations.hida_question_sec, None)?;

                    let (a_label, a_body) = slides::hida_label_and_body(h.answer_text(), true);
                    let a_img = h
                        .effective_answer_image()
                        .and_then(|f| storage::hida_image_path(&song.id, f));
                    let a_frame = render_card_frame(
                        Some((a_label, (6, 95, 70))),
                        &a_body,
                        a_img.as_deref(),
                        false,
                        false,
                    )?;
                    movie.add_still(a_frame, slide_durations.hida_answer_sec, None)?;
                }
                if let Some(path) = imported_video(song) {
                    movie.add_imported(&path, *dur, pcm.as_ref())?;
                    continue;
                }
                let song_theme = theme.for_song(song);
                movie.add_lyrics_song(song, &song_theme, *dur, pcm.as_ref())?;
            }
            _ => {}
        }
    }
    movie.finish(&out, bitrate)?;
    Ok(out)
}

/// Render one MP4 with all songs of a performance, one after another; returns its path.
pub fn generate_performance_video(
    songs: &[Song],
    filename_prefix: &str,
    theme: Option<&Dict>,
    frame_rate: f64,
    progress: Option<Progress>,
) -> Result<PathBuf, String> {
    let frame_rate = check_frame_rate(frame_rate)?;
    if songs.is_empty() {
        return Err("No songs provided for performance video".into());
    }
    if songs.len() == 1 {
        return generate_karaoke_video(&songs[0], filename_prefix, theme, frame_rate, progress);
    }
    let theme = resolve_theme(theme);
    let out = output_path(filename_prefix)?;
    render_songs(songs, &theme, frame_rate, &out, progress)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_background_is_drawn_behind_the_text_only_when_set() {
        let render = |box_color: Option<&str>| {
            let mut script = String::from("[Script Info]\nPlayResX: 1280\nPlayResY: 720\n");
            if let Some(c) = box_color {
                script.push_str(&format!("TextBackground: {}\n", ass_color(c, 0)));
            }
            script.push_str("[V4+ Styles]\nStyle: A,Arial,60,&H00FFFFFF,&H00FFFFFF,&H00000000,&HA0000000,1,0,0,0,100,100,0,0,1,0,0,5,20,20,0,1\n");
            script.push_str("[Events]\nDialogue: 0,0:00:00.00,0:00:01.00,A,,0,0,0,,Hello\n");
            let plan = ScreenPlan::new(&script);
            let backdrop = Frame::new((0, 0, 0));
            plan.render(0, &backdrop, &mut ScreenCache::default())
                .unwrap()
        };
        // A pixel just left of the word, inside the padding
        let (plain, boxed) = (render(None), render(Some("#FF0000")));
        let row = OUTPUT_H / 2;
        let red = |f: &Frame| {
            (0..OUTPUT_W)
                .filter(|x| f.rgb[(row * OUTPUT_W + x) * 3..][..3] == [255, 0, 0])
                .count()
        };
        assert_eq!(red(&plain), 0);
        assert!(red(&boxed) > 100);
        // The corners of the frame are untouched
        assert_eq!(boxed.rgb[0..3], [0, 0, 0]);
    }

    #[test]
    fn ass_times() {
        assert_eq!(format_ass_time(1.5), "0:00:01.50");
        assert_eq!(format_ass_time(22.0), "0:00:22.00");
        assert_eq!(format_ass_time(3725.999), "1:02:06.00");
        assert_eq!(parse_ass_time("0:01:13.40"), 73.4);
    }

    fn steps_of(verse: &serde_json::Value) -> Option<Vec<(f64, f64, usize, usize)>> {
        karaoke_steps(&Verse::from_value(verse.clone()))
    }

    fn verses_of(values: Vec<serde_json::Value>) -> Vec<Verse> {
        values.into_iter().map(Verse::from_value).collect()
    }

    #[test]
    fn karaoke_steps_follow_the_words_and_ignore_stale_lines() {
        let verse = serde_json::json!({
            "text": "Listen, baby\nNo way",
            "start_time": 1.0, "end_time": 5.0,
            "lines": [
                {"text": "Listen, baby", "start_time": 1.0, "end_time": 2.0, "words": [
                    {"text": "Listen,", "start_time": 1.0, "end_time": 1.5}, {"text": "baby", "start_time": 1.5, "end_time": 2.0}]},
                {"text": "No way", "start_time": 3.0, "end_time": 4.0, "words": []}]
        });
        // Per word: (start, end, letters before, letters): "Listen," 7, "baby" 4, then the whole line "No way" (5 letters)
        assert_eq!(
            steps_of(&verse),
            Some(vec![(1.0, 1.5, 0, 7), (1.5, 2.0, 7, 4), (3.0, 4.0, 11, 5)])
        );
        let steps = steps_of(&verse).unwrap();
        assert_eq!(sung_at(&steps, 0.5), 0.0);
        assert_eq!(sung_at(&steps, 1.25), 3.5);
        assert_eq!(sung_at(&steps, 2.5), 11.0);
        assert_eq!(sung_at(&steps, 3.5), 13.5);
        let mut edited = verse.clone();
        edited["text"] = serde_json::json!("Listen, baby\nNo way out");
        assert_eq!(steps_of(&edited), None);
        assert_eq!(sung_letters("{\\hl 7.5}Listen, baby"), 7.5);
        assert_eq!(sung_letters("Listen"), 0.0);
    }

    #[test]
    fn karaoke_steps_accept_one_word_per_character() {
        // Japanese is written without spaces, so its words are single characters whose join has no spaces either
        let verse = serde_json::json!({
            "text": "LINE だって",
            "start_time": 1.0, "end_time": 3.0,
            "lines": [{"text": "LINE だって", "start_time": 1.0, "end_time": 2.0, "words": [
                {"text": "LINE", "start_time": 1.0, "end_time": 1.4},
                {"text": "だ", "start_time": 1.4, "end_time": 1.6},
                {"text": "っ", "start_time": 1.6, "end_time": 1.8},
                {"text": "て", "start_time": 1.8, "end_time": 2.0}]}]
        });
        assert_eq!(
            steps_of(&verse),
            Some(vec![
                (1.0, 1.4, 0, 4),
                (1.4, 1.6, 4, 1),
                (1.6, 1.8, 5, 1),
                (1.8, 2.0, 6, 1)
            ])
        );
    }

    #[test]
    fn sung_part_over_a_cached_plain_screen_matches_a_fresh_draw() {
        if font(true).is_err() {
            return; // no Arial / Liberation Sans on this machine
        }
        let script = "[Script Info]\nPlayResX: 1280\nPlayResY: 720\n\n[V4+ Styles]\n\
            Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
            Style: ActiveVerse,Arial,60,&H00FFFFFF,&H0000FF00,&H00000000,&HA0000000,1,0,0,0,100,100,0,0,1,3,2,5,50,50,0,1\n\n[Events]\n\
            Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
            Dialogue: 1,0:00:00.00,0:00:01.00,ActiveVerse,,0,0,0,,{\\hl 0.000}Hello there world\n\
            Dialogue: 1,0:00:01.00,0:00:02.00,ActiveVerse,,0,0,0,,{\\hl 7.500}Hello there world\n\
            Dialogue: 1,0:00:02.00,0:00:03.00,ActiveVerse,,0,0,0,,{\\hl 14.000}Hello there world\n";
        let plan = ScreenPlan::new(script);
        let backdrop = Frame::new((10, 20, 30));
        let mut shared = ScreenCache::default();
        let mut frames = Vec::new();
        for i in 0..plan.count() {
            let cached = plan.render(i, &backdrop, &mut shared).unwrap();
            let fresh = plan
                .render(i, &backdrop, &mut ScreenCache::default())
                .unwrap();
            assert!(
                cached.rgb == fresh.rgb,
                "screen {i} differs when the plain picture is reused"
            );
            frames.push(cached);
        }
        // More of the text is colored on every screen: the green sung color shows up and grows
        let green = |f: &Frame| {
            f.rgb
                .as_chunks::<3>()
                .0
                .iter()
                .filter(|p| p[1] > 200 && p[0] < 100)
                .count()
        };
        assert_eq!(green(&frames[0]), 0);
        assert!(green(&frames[1]) > 0 && green(&frames[2]) > green(&frames[1]));
        // The incremental YUV pictures equal a full conversion, going forward and then back again
        let full_yuv: Vec<Vec<u8>> = frames.iter().map(to_yuv420).collect();
        let mut yuv_cache = ScreenCache::default();
        for i in (0..plan.count()).chain((0..plan.count()).rev()) {
            let yuv = plan.render_yuv(i, &backdrop, &mut yuv_cache).unwrap();
            assert!(
                yuv == full_yuv[i],
                "yuv of screen {i} differs from a full conversion"
            );
        }
    }

    #[test]
    fn hebrew_letters_fill_from_the_right() {
        if font(true).is_err() {
            return;
        }
        let script = |text: &str| {
            format!("[Script Info]\nPlayResX: 1280\nPlayResY: 720\n\n[V4+ Styles]\n\
            Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
            Style: ActiveVerse,Arial,200,&H00FFFFFF,&H0000FF00,&H00000000,&HA0000000,1,0,0,0,100,100,0,0,1,0,0,5,50,50,0,1\n\n[Events]\n\
            Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
            Dialogue: 1,0:00:00.00,0:00:01.00,ActiveVerse,,0,0,0,,{{\\hl 0.500}}{text}\n")
        };
        // The x range of the colored and of the uncolored part of a lone letter sung to its middle
        let ranges = |text: &str| {
            let plan = ScreenPlan::new(&script(text));
            let frame = plan
                .render(0, &Frame::new((0, 0, 0)), &mut ScreenCache::default())
                .unwrap();
            let (mut green, mut white) = ((usize::MAX, 0), (usize::MAX, 0));
            for (i, p) in frame.rgb.as_chunks::<3>().0.iter().enumerate() {
                let x = i % OUTPUT_W;
                let range = if p[1] > 200 && p[0] < 100 {
                    &mut green
                } else if p[0] > 200 && p[2] > 200 {
                    &mut white
                } else {
                    continue;
                };
                *range = (range.0.min(x), range.1.max(x));
            }
            (green, white)
        };
        let (green, white) = ranges("a");
        assert!(
            green.1 <= white.0 + 6,
            "Latin letter: sung part on the left, got {green:?} {white:?}"
        );
        let (green, white) = ranges("ש");
        assert!(
            white.1 <= green.0 + 6,
            "Hebrew letter: sung part on the right, got {green:?} {white:?}"
        );
    }

    #[test]
    fn gradual_yuv_matches_full_conversion_on_many_small_steps() {
        if font(true).is_err() {
            return;
        }
        let mut script = "[Script Info]\nPlayResX: 1280\nPlayResY: 720\n\n[V4+ Styles]\n\
            Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
            Style: ActiveVerse,Arial,70,&H00FFFFFF,&H0000FF00,&H00000000,&HA0000000,1,0,0,0,100,100,0,0,1,3,2,5,50,50,0,1\n\n[Events]\n\
            Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n".to_string();
        // Cover plain frame, repeated partial updates on one glyph, glyph boundary, word space,
        // multi-glyph jump, line 1 -> line 2 transition, and full verse completion.
        for (n, hl) in [0.0, 0.37, 0.74, 1.11, 5.4, 8.8, 16.3, 16.9, 26.0]
            .into_iter()
            .enumerate()
        {
            script += &format!("Dialogue: 1,{},{},ActiveVerse,,0,0,0,,{{\\hl {:.3}}}Hello there world\\Nsecond line\n", format_ass_time(n as f64 * 0.04), format_ass_time((n + 1) as f64 * 0.04), hl);
        }
        let plan = ScreenPlan::new(&script);
        let backdrop = Frame::new((10, 20, 30));
        let (mut a, mut b) = (ScreenCache::default(), ScreenCache::default());
        for i in 0..plan.count() {
            let full = to_yuv420(&plan.render(i, &backdrop, &mut a).unwrap());
            assert!(
                plan.render_yuv(i, &backdrop, &mut b).unwrap() == full,
                "screen {i}"
            );
        }
    }

    /// Timing of the pieces of drawing a karaoke screen: `cargo test --release --lib drawing_speed -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn drawing_speed() {
        let mut script = "[Script Info]\nPlayResX: 1280\nPlayResY: 720\n\n[V4+ Styles]\n\
            Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
            Style: ActiveVerse,Arial,70,&H00FFFFFF,&H0000FF00,&H00000000,&HA0000000,1,0,0,0,100,100,0,0,1,3,2,5,50,50,0,1\n\n[Events]\n\
            Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n".to_string();
        for n in 0..100 {
            let (a, b) = (n as f64 * 0.04, (n + 1) as f64 * 0.04);
            script += &format!("Dialogue: 1,{},{},ActiveVerse,,0,0,0,,{{\\hl {:.3}}}Hello there world of singing\\Nand a second line of words\n", format_ass_time(a), format_ass_time(b), n as f64 * 0.5);
        }
        let plan = ScreenPlan::new(&script);
        let backdrop = Frame::new((10, 20, 30));
        let mut cache = ScreenCache::default();
        let t = std::time::Instant::now();
        let first = plan.render(0, &backdrop, &mut cache).unwrap();
        println!("first screen (plain picture built): {:?}", t.elapsed());
        let t = std::time::Instant::now();
        let mut frames = Vec::new();
        for i in 1..plan.count() {
            frames.push(plan.render(i, &backdrop, &mut cache).unwrap());
        }
        println!(
            "per further screen render: {:?}",
            t.elapsed() / frames.len() as u32
        );
        let t = std::time::Instant::now();
        for f in &frames {
            std::hint::black_box(to_yuv420(f));
        }
        println!(
            "per screen to_yuv420: {:?}",
            t.elapsed() / frames.len() as u32
        );
        let mut cache = ScreenCache::default();
        let t = std::time::Instant::now();
        for i in 0..plan.count() {
            std::hint::black_box(plan.render_yuv(i, &backdrop, &mut cache).unwrap());
        }
        println!(
            "per screen render_yuv (whole path, incl. the first): {:?}",
            t.elapsed() / plan.count() as u32
        );
        std::hint::black_box(first);
    }

    #[test]
    fn slides_appear_up_to_three_seconds_early_but_not_before_the_previous_verse_is_sung() {
        let verse = |text: &str, start: f64, end: serde_json::Value| serde_json::json!({"text": text, "start_time": start, "end_time": end});
        let words = |a: f64, b: f64| {
            serde_json::json!({"text": "ab cd", "start_time": a, "end_time": b + 0.8, "lines": [
                {"text": "ab cd", "start_time": a, "end_time": b, "words": [
                    {"text": "ab", "start_time": a, "end_time": b - 0.5}, {"text": "cd", "start_time": b - 0.5, "end_time": b}]}]})
        };
        // Big silence: the full 3 s. Smaller silence: right after the last word (ends 32.0) + margin. No silence: at its start.
        let verses = verses_of(vec![
            words(10.0, 12.0),
            words(30.0, 32.0),
            words(33.0, 35.0),
            words(35.1, 36.0),
        ]);
        let rounded: Vec<f64> = slide_starts(&verses)
            .iter()
            .map(|t| (t * 100.0).round() / 100.0)
            .collect();
        assert_eq!(rounded, vec![7.0, 27.0, 32.15, 35.1]);
        // Verse ending unknown: no lead, since we can't tell when the voice is done
        let verses = verses_of(vec![
            verse("a", 10.0, serde_json::Value::Null),
            verse("b", 20.0, serde_json::Value::Null),
        ]);
        assert_eq!(slide_starts(&verses), vec![7.0, 20.0]);
        // Near the song's start the slide cannot appear before 0
        assert_eq!(
            slide_starts(&verses_of(vec![verse("a", 1.0, serde_json::json!(5.0))])),
            vec![0.0]
        );
    }

    #[test]
    fn event_text() {
        assert_eq!(event_lines("a\\Nb{\\i1}c\\hd"), vec!["a", "bc\u{a0}d"]);
    }

    #[test]
    fn scrolling_song_renders_intro_stationary_and_gliding_frames() {
        if font(true).is_err() {
            return;
        }
        let song = Song::from_value(serde_json::json!({
            "title": "שיר גלילה",
            "artist": "Test Artist",
            "lyrics_display": "scroll",
            "verses": [
                {
                    "text": "One two\nעוד לא תמו",
                    "start_time": 4.0, "end_time": 8.0,
                    "lines": [
                        {"text": "One two", "start_time": 4.0, "end_time": 5.2, "words": [
                            {"text": "One", "start_time": 4.0, "end_time": 4.5},
                            {"text": "two", "start_time": 4.6, "end_time": 5.2}
                        ]},
                        {"text": "עוד לא תמו", "start_time": 6.0, "end_time": 7.6, "words": [
                            {"text": "עוד", "start_time": 6.0, "end_time": 6.4},
                            {"text": "לא", "start_time": 6.5, "end_time": 7.0},
                            {"text": "תמו", "start_time": 7.1, "end_time": 7.6}
                        ]}
                    ]
                }
            ]
        }));
        let theme = Theme::default();
        let bd = backdrop(&theme, None);
        let scrolling = build_scrolling_song(&song, &theme, bd, 9.0, KARAOKE_FRAME_RATE)
            .unwrap()
            .expect("scrolling song");
        assert_eq!(scrolling.lines.len(), 2);

        let mut cache = ScrollRenderCache::default();
        let expected_len = OUTPUT_W * OUTPUT_H * 3 / 2;
        // Intro (t ~ 0.2s < window_appears 1.0s)
        let f_intro = scrolling.render_frame_yuv(5, &mut cache);
        // Stationary before singing (t ~ 2.0s)
        let f_ready = scrolling.render_frame_yuv(50, &mut cache);
        // Mid first word (t ~ 4.25s)
        let f_singing = scrolling.render_frame_yuv(106, &mut cache);
        // Mid glide between line 0 and line 1 (t ~ 5.5s)
        let f_glide = scrolling.render_frame_yuv(137, &mut cache);
        // Stationary on line 1 Hebrew mid-word (t ~ 6.75s)
        let f_hebrew = scrolling.render_frame_yuv(168, &mut cache);

        for f in [&f_intro, &f_ready, &f_singing, &f_glide, &f_hebrew] {
            assert_eq!(f.len(), expected_len);
        }
        assert_ne!(f_intro, f_ready, "lyrics window should appear after intro");
        assert_ne!(f_ready, f_singing, "word highlight should update pixels");
        assert_ne!(f_singing, f_glide, "vertical glide should move lines");
        assert_ne!(f_glide, f_hebrew, "Hebrew line should land and highlight");
    }
}
