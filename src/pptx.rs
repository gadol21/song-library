//! 16:9 PowerPoint decks for a song or a setlist (the Python app's pptx_generator.py).
//!
//! The package is the one python-pptx produced: its template parts are embedded verbatim (assets/pptx) and the
//! slides are written as the same XML. A song with audio gets it embedded; if its verses are timed the slides
//! also advance by themselves, each shown for exactly its verse, and the audio starts playing on its own.
//! Every slide has decorative music notes in its side margins (`notes.rs`, the same ones the video shows).

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::audio;
use crate::background;
use crate::config::paths;
use crate::notes::{self, Seg};
use crate::py::{self, Dict};
use crate::song::{Song, Verse};
use crate::storage::detect_language;
use crate::text_fit::{fit_font_size, line_height_em, text_width_em};
use crate::theme::{resolve_theme, Theme};

// Text box geometry (inches). python-pptx text boxes have 0.1in side and 0.05in top/bottom insets.
const INSET_X: f64 = 0.1;
const INSET_Y: f64 = 0.05;
const TITLE_BOX: (f64, f64, f64, f64) = (1.5, 2.3, 10.333, 3.5); // left, top, width, height
const HEADER_BOX: (f64, f64, f64, f64) = (1.0, 0.5, 11.333, 0.8);
const VERSE_BOX: (f64, f64, f64, f64) = (1.0, 1.6, 11.333, 5.2);
const VERSE_LINE_SPACING: f64 = 1.25;
// Font size limits (pt)
const MAX_TITLE_PT: f64 = 96.0;
const MAX_HEADER_PT: f64 = 40.0;
const MAX_VERSE_PT: f64 = 110.0;
const MIN_VERSE_PT: f64 = 20.0;
/// Vertical room the song title may use on its slide (the rest is for the show name and artist)
const TITLE_HEIGHT_IN: f64 = 2.0;

/// PowerPoint plays only these formats; anything else is converted to MP3 first.
const AUDIO_CONTENT_TYPES: [(&str, &str); 3] = [
    (".mp3", "audio/mpeg"),
    (".m4a", "audio/mp4"),
    (".wav", "audio/wav"),
];
/// Seconds the title slide is shown when the first verse starts at (almost) 0, so the audio starts on the verse slide
const LEAD_IN_SECONDS: f64 = 3.0;
const MIN_TITLE_SECONDS: f64 = 2.0;
const LAST_VERSE_FALLBACK_SECONDS: f64 = 6.0;

const SLIDE_WIDTH: i64 = 12191695; // Inches(13.333)
const SLIDE_HEIGHT: i64 = 6858000; // Inches(7.5)

const NS: &str = r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;
const XML_DECL: &str = "<?xml version='1.0' encoding='UTF-8' standalone='yes'?>\n";
const REL_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const RT_LAYOUT: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout";
const RT_VIDEO: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/video";
const RT_AUDIO: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/audio";
const RT_MEDIA: &str = "http://schemas.microsoft.com/office/2007/relationships/media";
const RT_IMAGE: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/image";
const RT_SLIDE: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide";

/// The parts python-pptx's template contributed unchanged, in the order it wrote them.
macro_rules! asset {
    ($p:literal) => {
        (
            $p,
            include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/pptx/", $p)) as &[u8],
        )
    };
}
const HEAD_PARTS: &[(&str, &[u8])] = &[asset!("docProps/core.xml"), asset!("docProps/app.xml")];
const PRESENTATION_XML: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/pptx/ppt/presentation.xml"
));
const TEMPLATE_PARTS: &[(&str, &[u8])] = &[
    asset!("ppt/presProps.xml"),
    asset!("ppt/viewProps.xml"),
    asset!("ppt/theme/theme1.xml"),
    asset!("ppt/tableStyles.xml"),
    asset!("ppt/slideMasters/slideMaster1.xml"),
    asset!("ppt/slideMasters/_rels/slideMaster1.xml.rels"),
    asset!("ppt/slideLayouts/slideLayout11.xml"),
    asset!("ppt/slideLayouts/_rels/slideLayout11.xml.rels"),
    asset!("ppt/slideLayouts/slideLayout1.xml"),
    asset!("ppt/slideLayouts/_rels/slideLayout1.xml.rels"),
    asset!("ppt/slideLayouts/slideLayout2.xml"),
    asset!("ppt/slideLayouts/_rels/slideLayout2.xml.rels"),
    asset!("ppt/slideLayouts/slideLayout3.xml"),
    asset!("ppt/slideLayouts/_rels/slideLayout3.xml.rels"),
    asset!("ppt/slideLayouts/slideLayout4.xml"),
    asset!("ppt/slideLayouts/_rels/slideLayout4.xml.rels"),
    asset!("ppt/slideLayouts/slideLayout5.xml"),
    asset!("ppt/slideLayouts/_rels/slideLayout5.xml.rels"),
    asset!("ppt/slideLayouts/slideLayout6.xml"),
    asset!("ppt/slideLayouts/_rels/slideLayout6.xml.rels"),
    asset!("ppt/slideLayouts/slideLayout7.xml"),
    asset!("ppt/slideLayouts/_rels/slideLayout7.xml.rels"),
    asset!("ppt/slideLayouts/slideLayout8.xml"),
    asset!("ppt/slideLayouts/_rels/slideLayout8.xml.rels"),
    asset!("ppt/slideLayouts/slideLayout9.xml"),
    asset!("ppt/slideLayouts/_rels/slideLayout9.xml.rels"),
    asset!("ppt/slideLayouts/slideLayout10.xml"),
    asset!("ppt/slideLayouts/_rels/slideLayout10.xml.rels"),
    asset!("ppt/printerSettings/printerSettings1.bin"),
];
const PKG_RELS: (&str, &[u8]) = asset!("_rels/.rels");
const THUMBNAIL: (&str, &[u8]) = asset!("docProps/thumbnail.jpeg");
/// A tiny transparent picture: the face of the audio object (PowerPoint hides it while the show runs)
const ICON_PNG: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/pptx/ppt/media/image1.png"
));

const CT_SLIDE: &str = "application/vnd.openxmlformats-officedocument.presentationml.slide+xml";
const STATIC_OVERRIDES: &[(&str, &str)] = &[
    (
        "/docProps/app.xml",
        "application/vnd.openxmlformats-officedocument.extended-properties+xml",
    ),
    (
        "/docProps/core.xml",
        "application/vnd.openxmlformats-package.core-properties+xml",
    ),
    (
        "/ppt/presProps.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.presProps+xml",
    ),
    (
        "/ppt/presentation.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml",
    ),
    (
        "/ppt/slideLayouts/slideLayout1.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml",
    ),
    (
        "/ppt/slideLayouts/slideLayout10.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml",
    ),
    (
        "/ppt/slideLayouts/slideLayout11.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml",
    ),
    (
        "/ppt/slideLayouts/slideLayout2.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml",
    ),
    (
        "/ppt/slideLayouts/slideLayout3.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml",
    ),
    (
        "/ppt/slideLayouts/slideLayout4.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml",
    ),
    (
        "/ppt/slideLayouts/slideLayout5.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml",
    ),
    (
        "/ppt/slideLayouts/slideLayout6.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml",
    ),
    (
        "/ppt/slideLayouts/slideLayout7.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml",
    ),
    (
        "/ppt/slideLayouts/slideLayout8.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml",
    ),
    (
        "/ppt/slideLayouts/slideLayout9.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml",
    ),
    (
        "/ppt/slideMasters/slideMaster1.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml",
    ),
    (
        "/ppt/tableStyles.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.tableStyles+xml",
    ),
    (
        "/ppt/theme/theme1.xml",
        "application/vnd.openxmlformats-officedocument.theme+xml",
    ),
    (
        "/ppt/viewProps.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.viewProps+xml",
    ),
];

/// python-pptx's Inches(): EMU, truncated.
fn inches(v: f64) -> i64 {
    (v * 914400.0) as i64
}

/// Font size attribute: hundredths of a point of Pt(points) (python-pptx: int(points * 12700) // 127).
fn font_sz(points: f64) -> Result<i64, String> {
    let sz = ((points * 12700.0) as i64).div_euclid(127);
    if !(100..=400000).contains(&sz) {
        return Err(format!("font size {} out of range", sz));
    }
    Ok(sz)
}

/// XML text content the way python-pptx/lxml wrote it: control characters as _xHHHH_, then &, <, > escaped.
fn xml_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\u{00}'..='\u{08}' | '\u{0b}'..='\u{1f}' => {
                out.push_str(&format!("_x{:04X}_", c as u32))
            }
            c => out.push(c),
        }
    }
    out
}

fn xml_attr(s: &str) -> String {
    xml_text(s).replace('"', "&quot;")
}

/// Largest point size at which every block fits inside a text box of the given size (inches).
fn fit_pt(
    blocks: &[Vec<String>],
    box_w_in: f64,
    box_h_in: f64,
    line_spacing: f64,
    max_pt: f64,
) -> f64 {
    fit_font_size(
        blocks,
        (box_w_in - 2.0 * INSET_X) * 72.0,
        (box_h_in - 2.0 * INSET_Y) * 72.0,
        line_height_em() * line_spacing,
        max_pt,
    )
}

fn header_text(song: &Song, verse: &Verse, index: usize, total: usize) -> String {
    let song_title = song.title();
    let verse_text = verse.text();
    let progress = if detect_language(&format!("{}{}", verse_text, song_title)) == "he" {
        // A right-to-left mark after each number keeps PowerPoint from reordering the numbers and spaces
        format!("בית {}\u{200f} מתוך {}\u{200f}", index, total)
    } else {
        format!("Verse {} of {}", index, total)
    };
    format!("{}  •  {}", song_title, progress)
}

fn song_title(song: &Song) -> &str {
    song.title.as_deref().unwrap_or("שיר ללא שם")
}

pub struct Sizes {
    pub title: f64,
    pub header: f64,
    pub verse: f64,
}

/// Point sizes used for every slide of a song: the largest that fit its longest title/header/verse.
pub fn song_font_sizes(song: &Song) -> Sizes {
    let verses = &song.verses;
    let headers: Vec<Vec<String>> = verses
        .iter()
        .enumerate()
        .map(|(i, v)| vec![header_text(song, v, i + 1, verses.len())])
        .collect();
    let blocks: Vec<Vec<String>> = verses.iter().map(Verse::text_lines).collect();
    Sizes {
        title: fit_pt(
            &[vec![song_title(song).to_string()]],
            TITLE_BOX.2,
            TITLE_HEIGHT_IN,
            1.0,
            MAX_TITLE_PT,
        ),
        header: fit_pt(&headers, HEADER_BOX.2, HEADER_BOX.3, 1.0, MAX_HEADER_PT),
        verse: MIN_VERSE_PT.max(fit_pt(
            &blocks,
            VERSE_BOX.2,
            VERSE_BOX.3,
            VERSE_LINE_SPACING,
            MAX_VERSE_PT,
        )),
    }
}

fn hex(color: &str) -> String {
    color.trim_start_matches('#').to_uppercase()
}

/// One slide's XML, built shape by shape as python-pptx did.
struct SlideXml {
    shapes: String,
    next_id: u32,
    transition: Option<String>,
    audio: Option<(u32, usize)>, // (shape id of the audio object, number of slides it plays across)
    video: Option<(u32, f64)>, // (shape id of the video object, its length in seconds): plays by itself when the slide appears
    song_timeline: Option<SongTimeline>, // single-slide bookmark-driven audio + verse/line animations
    background: Option<String>,          // relationship id of the picture that fills the slide
    rels: Vec<(String, String)>,         // (type, target); rId1 is the layout
}

impl SlideXml {
    fn new() -> SlideXml {
        SlideXml {
            shapes: String::new(),
            next_id: 2,
            transition: None,
            audio: None,
            video: None,
            song_timeline: None,
            background: None,
            rels: vec![(RT_LAYOUT.into(), "../slideLayouts/slideLayout7.xml".into())],
        }
    }

    /// Fill the slide with a picture from /ppt/media (a real slide background, so it is not a shape to click on).
    fn set_background(&mut self, media_name: &str) {
        let rid = self.rel(RT_IMAGE, &format!("../media/{}", media_name));
        self.background = Some(rid);
    }

    fn rect(&mut self, x: i64, y: i64, cx: i64, cy: i64, color: &str) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        self.shapes.push_str(&format!(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="Rectangle {n}"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:solidFill><a:srgbClr val="{c}"/></a:solidFill><a:ln><a:noFill/></a:ln></p:spPr><p:style><a:lnRef idx="1"><a:schemeClr val="accent1"/></a:lnRef><a:fillRef idx="3"><a:schemeClr val="accent1"/></a:fillRef><a:effectRef idx="2"><a:schemeClr val="accent1"/></a:effectRef><a:fontRef idx="minor"><a:schemeClr val="lt1"/></a:fontRef></p:style><p:txBody><a:bodyPr rtlCol="0" anchor="ctr"/><a:lstStyle/><a:p><a:pPr algn="ctr"/></a:p></p:txBody></p:sp>"#,
            id = id,
            n = id - 1,
            c = hex(color)
        ));
        id
    }

    /// The decorative music notes around the edge, each a freeform shape (one path per part, so overlaps keep one color).
    fn music_notes(&mut self, theme: &Theme) {
        let color = hex(&notes::note_color(theme));
        let (sx, sy) = (SLIDE_WIDTH as f64 / 1280.0, SLIDE_HEIGHT as f64 / 720.0);
        for note in notes::frame_notes() {
            let (l, t, r, b) = notes::bounds(&note);
            let (x, y) = ((l * sx).floor() as i64, (t * sy).floor() as i64);
            let (cx, cy) = ((r * sx).ceil() as i64 - x, (b * sy).ceil() as i64 - y);
            let pt = |px: f64, py: f64| {
                format!(
                    r#"<a:pt x="{}" y="{}"/>"#,
                    (px * sx).round() as i64 - x,
                    (py * sy).round() as i64 - y
                )
            };
            let mut paths = String::new();
            for part in &note {
                paths.push_str(&format!(r#"<a:path w="{}" h="{}">"#, cx, cy));
                for seg in part {
                    match *seg {
                        Seg::Move(px, py) => {
                            paths.push_str(&format!("<a:moveTo>{}</a:moveTo>", pt(px, py)))
                        }
                        Seg::Line(px, py) => {
                            paths.push_str(&format!("<a:lnTo>{}</a:lnTo>", pt(px, py)))
                        }
                        Seg::Cubic(x1, y1, x2, y2, px, py) => paths.push_str(&format!(
                            "<a:cubicBezTo>{}{}{}</a:cubicBezTo>",
                            pt(x1, y1),
                            pt(x2, y2),
                            pt(px, py)
                        )),
                    }
                }
                paths.push_str("<a:close/></a:path>");
            }
            let id = self.next_id;
            self.next_id += 1;
            self.shapes.push_str(&format!(
                r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="Music Note {n}"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:custGeom><a:avLst/><a:gdLst/><a:ahLst/><a:cxnLst/><a:rect l="l" t="t" r="r" b="b"/><a:pathLst>{paths}</a:pathLst></a:custGeom><a:solidFill><a:srgbClr val="{c}"/></a:solidFill><a:ln><a:noFill/></a:ln></p:spPr></p:sp>"#,
                id = id,
                n = id - 1,
                x = x,
                y = y,
                cx = cx,
                cy = cy,
                paths = paths,
                c = color
            ));
        }
    }

    fn textbox(&mut self, b: (f64, f64, f64, f64), paragraphs: &[String]) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        self.shapes.push_str(&format!(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="TextBox {n}"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:noFill/></p:spPr><p:txBody><a:bodyPr wrap="square" anchor="ctr"><a:spAutoFit/></a:bodyPr><a:lstStyle/>{p}</p:txBody></p:sp>"#,
            id = id,
            n = id - 1,
            x = inches(b.0),
            y = inches(b.1),
            cx = inches(b.2),
            cy = inches(b.3),
            p = paragraphs.concat()
        ));
        id
    }

    /// Single-line lyrics box with zero insets, no wrapping, and no autofit so base and highlight align pixel-for-pixel.
    fn line_textbox(&mut self, b: (f64, f64, f64, f64), para: &str) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        self.shapes.push_str(&format!(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="TextBox {n}"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:noFill/></p:spPr><p:txBody><a:bodyPr wrap="none" lIns="0" tIns="0" rIns="0" bIns="0" anchor="ctr"><a:noAutofit/></a:bodyPr><a:lstStyle/>{p}</p:txBody></p:sp>"#,
            id = id,
            n = id - 1,
            x = inches(b.0),
            y = inches(b.1),
            cx = inches(b.2),
            cy = inches(b.3),
            p = para
        ));
        id
    }

    /// Highlight overlay box for a sharp `box(out)` vertical sweep: double the width of `base` (text pinned in the
    /// right half via `lIns` for LTR, or left half via `rIns` for Hebrew RTL) so `box(out)` expands a single hard
    /// vertical edge across the line with zero gradient, and tall enough that vertical clipping clears the letters
    /// inside the leading padding strip before the first letter's ink begins.
    fn box_highlight_textbox(&mut self, base: (f64, f64, f64, f64), rtl: bool, para: &str) -> u32 {
        let (x, y, w, h) = base;
        let hi_w = 2.0 * w;
        let hi_h = (h * 32.0).min(54.0);
        let hi_y = y + (h - hi_h) / 2.0;
        let (hi_x, l_ins, r_ins) = if rtl {
            (x, 0, inches(w))
        } else {
            (x - w, inches(w), 0)
        };
        let id = self.next_id;
        self.next_id += 1;
        self.shapes.push_str(&format!(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="TextBox {n}"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:noFill/></p:spPr><p:txBody><a:bodyPr wrap="none" lIns="{l_ins}" tIns="0" rIns="{r_ins}" bIns="0" anchor="ctr"><a:noAutofit/></a:bodyPr><a:lstStyle/>{p}</p:txBody></p:sp>"#,
            id = id,
            n = id - 1,
            x = inches(hi_x),
            y = inches(hi_y),
            cx = inches(hi_w),
            cy = inches(hi_h),
            p = para
        ));
        id
    }

    fn rel(&mut self, kind: &str, target: &str) -> String {
        self.rels.push((kind.into(), target.into()));
        format!("rId{}", self.rels.len())
    }

    fn xml(&self) -> String {
        format!(
            r#"{decl}<p:sld {ns}><p:cSld>{bg}<p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/>{shapes}</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr>{tr}{tm}</p:sld>"#,
            decl = XML_DECL,
            ns = NS,
            bg = self.background.as_ref().map_or(String::new(), |rid| format!(
                r#"<p:bg><p:bgPr><a:blipFill dpi="0" rotWithShape="1"><a:blip r:embed="{}"/><a:srcRect/><a:stretch><a:fillRect/></a:stretch></a:blipFill><a:effectLst/></p:bgPr></p:bg>"#,
                rid
            )),
            shapes = self.shapes,
            tr = self.transition.as_deref().unwrap_or(""),
            tm = match (&self.video, &self.song_timeline) {
                (Some((shape, seconds)), _) => video_timing(*shape, *seconds),
                (None, Some(tl)) => song_timing_xml(tl),
                (None, None) => slide_timing(self.audio).unwrap_or_default(),
            }
        )
    }

    fn rels_xml(&self) -> String {
        let rels: String = self
            .rels
            .iter()
            .enumerate()
            .map(|(i, (t, target))| {
                format!(
                    r#"<Relationship Id="rId{}" Type="{}" Target="{}"/>"#,
                    i + 1,
                    t,
                    target
                )
            })
            .collect();
        format!(
            r#"{}<Relationships xmlns="{}">{}</Relationships>"#,
            XML_DECL, REL_NS, rels
        )
    }
}

struct Para<'a> {
    text: &'a str,
    size_pt: f64,
    bold: bool,
    color: &'a str,
    /// Highlight behind the letters themselves (the song's text background), none = transparent
    highlight: Option<&'a str>,
    space_before_pt: Option<f64>,
    line_spacing: Option<f64>,
}

/// A paragraph's properties: always centered; right-to-left reading order if it has Hebrew.
fn paragraph_props(p: &Para) -> Result<String, String> {
    let align = if detect_language(p.text) == "he" {
        r#"algn="ctr" rtl="1""#
    } else {
        r#"algn="ctr""#
    };
    let mut ppr = String::new();
    if let Some(ls) = p.line_spacing {
        ppr.push_str(&format!(
            r#"<a:lnSpc><a:spcPct val="{}"/></a:lnSpc>"#,
            py::round_int(ls * 100000.0)
        ));
    }
    if let Some(sb) = p.space_before_pt {
        ppr.push_str(&format!(
            r#"<a:spcBef><a:spcPts val="{}"/></a:spcBef>"#,
            font_sz(sb)?
        ));
    }
    ppr.push_str(&format!(
        r#"<a:defRPr sz="{}"{}><a:solidFill><a:srgbClr val="{}"/></a:solidFill><a:latin typeface="Arial"/></a:defRPr>"#,
        font_sz(p.size_pt)?,
        if p.bold { r#" b="1""# } else { "" },
        hex(p.color)
    ));
    Ok(format!("<a:pPr {}>{}</a:pPr>", align, ppr))
}

/// A run's own properties, needed only to carry the highlight (PowerPoint draws it behind the letters of the run alone,
/// not behind the whole box); the rest comes from the paragraph's defaults as before.
fn run_props(p: &Para) -> Result<String, String> {
    let Some(h) = p.highlight else {
        return Ok(String::new());
    };
    Ok(format!(
        r#"<a:rPr sz="{}"{}><a:solidFill><a:srgbClr val="{}"/></a:solidFill><a:highlight><a:srgbClr val="{}"/></a:highlight><a:latin typeface="Arial"/></a:rPr>"#,
        font_sz(p.size_pt)?,
        if p.bold { r#" b="1""# } else { "" },
        hex(p.color),
        hex(h)
    ))
}

fn paragraph(p: &Para) -> Result<String, String> {
    // Runs split at line breaks; empty runs are left out
    let mut runs = String::new();
    for (i, piece) in p.text.split(['\n', '\u{0b}']).enumerate() {
        if i > 0 {
            runs.push_str("<a:br/>");
        }
        if !piece.is_empty() {
            runs.push_str(&format!(
                "<a:r>{}<a:t>{}</a:t></a:r>",
                run_props(p)?,
                xml_text(piece)
            ));
        }
    }
    Ok(format!("<a:p>{}{}</a:p>", paragraph_props(p)?, runs))
}

/// Add the title slide's foreground shapes (accent bar + title/artist/show box) and return their shape ids.
fn add_title_content(
    s: &mut SlideXml,
    song: &Song,
    theme: &Theme,
    sizes: &Sizes,
    perf_title: &str,
) -> Result<Vec<u32>, String> {
    let bar = s.rect(
        inches(1.5),
        inches(1.8),
        inches(10.333),
        inches(0.08),
        &theme.title_color,
    );
    let mut paras = Vec::new();
    if !perf_title.is_empty() {
        paras.push(paragraph(&Para {
            text: perf_title,
            size_pt: 20.0,
            bold: false,
            color: &theme.text_color,
            highlight: theme.text_bg_color.as_deref(),
            space_before_pt: None,
            line_spacing: None,
        })?);
    }
    paras.push(paragraph(&Para {
        text: song_title(song),
        size_pt: sizes.title,
        bold: true,
        color: &theme.title_color,
        highlight: theme.text_bg_color.as_deref(),
        space_before_pt: Some(14.0),
        line_spacing: None,
    })?);
    let artist = song.artist();
    if !artist.is_empty() {
        paras.push(paragraph(&Para {
            text: artist,
            size_pt: 32.0,
            bold: false,
            color: &theme.text_color,
            highlight: theme.text_bg_color.as_deref(),
            space_before_pt: Some(10.0),
            line_spacing: None,
        })?);
    }
    let text = s.textbox(TITLE_BOX, &paras);
    Ok(vec![bar, text])
}

/// A stylish title slide introducing the song.
fn title_slide(
    song: &Song,
    theme: &Theme,
    sizes: &Sizes,
    perf_title: &str,
    bg: Option<&str>,
) -> Result<SlideXml, String> {
    let mut s = SlideXml::new();
    match bg {
        Some(name) => s.set_background(name),
        None => {
            s.rect(0, 0, SLIDE_WIDTH, SLIDE_HEIGHT, &theme.bg_color);
        }
    }
    s.music_notes(theme);
    add_title_content(&mut s, song, theme, sizes, perf_title)?;
    Ok(s)
}

/// The paragraphs of a verse's lyrics box, one per line, in the given color.
fn verse_paragraphs(
    verse: &Verse,
    sizes: &Sizes,
    color: &str,
    highlight: Option<&str>,
) -> Result<Vec<String>, String> {
    let mut paras = Vec::new();
    for line in verse.text_lines() {
        paras.push(paragraph(&Para {
            text: &line,
            size_pt: sizes.verse,
            bold: true,
            color,
            highlight,
            space_before_pt: None,
            line_spacing: Some(VERSE_LINE_SPACING),
        })?);
    }
    if paras.is_empty() {
        // python-pptx's new text box starts with one empty paragraph
        paras.push("<a:p/>".into());
    }
    Ok(paras)
}

/// A verse slide with the song header and progress indicator.
fn verse_slide(
    song: &Song,
    verse: &Verse,
    index: usize,
    total: usize,
    theme: &Theme,
    sizes: &Sizes,
    bg: Option<&str>,
) -> Result<SlideXml, String> {
    let mut s = SlideXml::new();
    match bg {
        Some(name) => s.set_background(name),
        None => {
            s.rect(0, 0, SLIDE_WIDTH, SLIDE_HEIGHT, &theme.bg_color);
        }
    }
    s.music_notes(theme);
    let header = header_text(song, verse, index, total);
    let p = paragraph(&Para {
        text: &header,
        size_pt: sizes.header,
        bold: true,
        color: &theme.title_color,
        highlight: theme.text_bg_color.as_deref(),
        space_before_pt: None,
        line_spacing: None,
    })?;
    s.textbox(HEADER_BOX, &[p]);
    s.rect(
        inches(1.0),
        inches(1.3),
        inches(11.333),
        inches(0.02),
        &theme.title_color,
    );
    let paras = verse_paragraphs(
        verse,
        sizes,
        &theme.text_color,
        theme.text_bg_color.as_deref(),
    )?;
    s.textbox(VERSE_BOX, &paras);
    Ok(s)
}

pub struct SlidePlan {
    pub title: f64,
    pub verses: Vec<f64>,
    pub audio_on_title: bool,
    /// Song time (seconds into the audio) at which each verse's slide appears
    pub verse_appears: Vec<f64>,
}

/// Seconds each of the song's slides is shown so the deck follows the audio, or None if the verses have no timings.
///
/// A verse slide lasts from its appearing (up to 3 s before its first word, never before the previous verse is sung out,
/// see `video::slide_starts`) to the next slide's appearing, so the slides never drift from the audio; the last one lasts
/// until the end of the audio, else its end_time. The audio starts on the title slide, which then lasts until the first
/// verse appears (at least `MIN_TITLE_SECONDS`); if the first verse starts (almost) at 0 the title slide is a short
/// lead-in and the audio starts on the first verse slide.
pub fn slide_durations(song: &Song, audio_length: f64) -> Option<SlidePlan> {
    let verses = &song.verses;
    if verses.is_empty() {
        return None;
    }
    let mut starts = Vec::new();
    for v in verses {
        starts.push(v.start_time?);
    }
    if starts.windows(2).any(|w| w[1] < w[0]) {
        return None;
    }
    let last_start = *starts.last().unwrap();
    let last_end = verses.last().unwrap().end_time;
    let end = match last_end {
        _ if audio_length > last_start => audio_length,
        Some(e) if e > last_start => e,
        _ => last_start + LAST_VERSE_FALLBACK_SECONDS,
    };
    // Slides change a little before their verse is sung (see `slide_starts`); the last verse still ends at `end`
    let mut shown = crate::video::slide_starts(verses);
    if starts[0] >= MIN_TITLE_SECONDS {
        shown[0] = shown[0].max(MIN_TITLE_SECONDS);
    }
    let mut durations: Vec<f64> = shown
        .iter()
        .zip(shown.iter().skip(1).chain(std::iter::once(&end)))
        .map(|(a, b)| (b - a).max(0.0))
        .collect();
    if starts[0] >= MIN_TITLE_SECONDS {
        return Some(SlidePlan {
            title: shown[0],
            verses: durations,
            audio_on_title: true,
            verse_appears: shown,
        });
    }
    // The first verse slide carries the audio, which starts at 0 of the song, so it also covers the time before its start
    durations[0] += shown[0];
    // ...so that slide appears at second 0 of the audio
    let mut appears = shown;
    appears[0] = 0.0;
    Some(SlidePlan {
        title: LEAD_IN_SECONDS,
        verses: durations,
        audio_on_title: false,
        verse_appears: appears,
    })
}

fn auto_advance(seconds: f64) -> String {
    format!(
        r#"<p:transition advTm="{}"/>"#,
        1.max(py::round_int(seconds * 1000.0))
    )
}

/// Earliest audio timestamp (ms) that uses an audio bookmark trigger (`p14:bmkLst`). Events before this run directly
/// in `mainSeq` with `delay` so playback starting at 0.0 never misses a `time="0"` bookmark.
const MIN_BOOKMARK_MS: i64 = 50;
/// Shortest wipe duration (ms); shorter highlights use an instant Appear instead of a degenerate wipe.
const MIN_WIPE_MS: i64 = 20;
/// Horizontal padding on each side of a tight single-line box (in em units) so overhang glyphs never clip.
const LINE_PAD_EM: f64 = 0.12;

/// One timed word (or whole line when only line timing exists) located inside its line's text.
#[derive(Debug, Clone, PartialEq)]
struct TimedSpan {
    byte_start: usize,
    byte_end: usize,
    start: f64,
    end: f64,
}

/// One line of a verse together with its timed spans (same validation rules as `video::karaoke_steps`).
#[derive(Debug, Clone, PartialEq)]
struct TimedLine {
    text: String,
    spans: Vec<TimedSpan>,
}

/// Extract per-line timed word spans for a verse, or None if the verse has no usable timing matching its current text.
fn verse_timed_lines(verse: &Verse) -> Option<Vec<TimedLine>> {
    let timed = verse.lines.as_ref()?;
    let shown = verse.text_lines();
    if timed.len() != shown.len() || timed.is_empty() {
        return None;
    }
    let same = |a: &str, b: &str| a.split_whitespace().eq(b.split_whitespace());
    let mut out = Vec::with_capacity(shown.len());
    let mut prev_start = f64::NEG_INFINITY;
    for (line, text) in timed.iter().zip(shown) {
        if !same(line.text.as_deref()?, &text) {
            return None;
        }
        let words = line.words.as_ref().filter(|w| !w.is_empty());
        let words_match = words.is_some_and(|w| {
            w.iter()
                .filter_map(|x| x.text.as_deref())
                .flat_map(str::chars)
                .filter(|c| !c.is_whitespace())
                .eq(text.chars().filter(|c| !c.is_whitespace()))
        });
        let mut spans = Vec::new();
        if let (Some(words), true) = (words, words_match) {
            let mut chars = text.char_indices().filter(|&(_, c)| !c.is_whitespace());
            for w in words {
                let n = w
                    .text
                    .as_deref()?
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .count();
                if n == 0 {
                    continue;
                }
                let (byte_start, first_ch) = chars.next()?;
                let mut byte_end = byte_start + first_ch.len_utf8();
                for _ in 1..n {
                    let (idx, ch) = chars.next()?;
                    byte_end = idx + ch.len_utf8();
                }
                let start = w.start_time?;
                if start < prev_start {
                    return None;
                }
                prev_start = start;
                let end = w.end_time.unwrap_or(start).max(start);
                spans.push(TimedSpan {
                    byte_start,
                    byte_end,
                    start,
                    end,
                });
            }
        } else {
            let start = line.start_time?;
            if start < prev_start {
                return None;
            }
            prev_start = start;
            let end = line.end_time.unwrap_or(start).max(start);
            spans.push(TimedSpan {
                byte_start: 0,
                byte_end: text.len(),
                start,
                end,
            });
        }
        out.push(TimedLine { text, spans });
    }
    Some(out)
}

/// Minimum side padding fraction of a line's text width so `box(out)`'s vertical opening clears the full letter height
/// before the horizontal sweep edge reaches the first letter's ink.
const LINE_PAD_FRAC: f64 = 0.04;

/// Tight bounding boxes `(left, top, width, height)` in inches for each line of a verse, centered vertically inside
/// `VERSE_BOX` and horizontally around each line's measured width.
fn line_boxes(lines: &[String], size_pt: f64) -> Vec<(f64, f64, f64, f64)> {
    if lines.is_empty() {
        return Vec::new();
    }
    let line_h_in = size_pt * line_height_em() / 72.0;
    let step_in = line_h_in * VERSE_LINE_SPACING;
    let box_h_in = line_h_in * 1.15;
    let total_h = step_in * (lines.len() - 1) as f64 + box_h_in;
    let top_y = VERSE_BOX.1 + (VERSE_BOX.3 - total_h) / 2.0;
    let min_pad_in = size_pt * LINE_PAD_EM / 72.0;
    lines
        .iter()
        .enumerate()
        .map(|(i, line)| {
            let text_w_in = text_width_em(line) * size_pt / 72.0;
            let pad_in = (text_w_in * LINE_PAD_FRAC).max(min_pad_in);
            let box_w_in = (text_w_in + 2.0 * pad_in).max(0.1);
            let box_x_in = VERSE_BOX.0 + (VERSE_BOX.2 - box_w_in) / 2.0;
            let box_y_in = top_y + i as f64 * step_in;
            (box_x_in, box_y_in, box_w_in, box_h_in)
        })
        .collect()
}

/// Planned Wipe animation for one highlight line.
#[derive(Debug, Clone, PartialEq)]
struct LineWipe {
    start_ms: i64,
    dur_ms: i64,
    rtl: bool,
    tm_filter: Option<String>,
}

/// Format a normalized `tmFilter` coordinate in `[0, 1]` cleanly (up to 4 decimals, no trailing zeros).
fn fmt_filter_num(v: f64) -> String {
    let s = format!("{:.4}", v.clamp(0.0, 1.0));
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" {
        "0".to_string()
    } else {
        s.to_string()
    }
}

/// Build a piecewise-linear `tmFilter` string (`"t0,p0; t1,p1; ..."`) from `(t_start, t_end, p_start, p_end)` segments
/// in `[0, 1]`. Guarantees strictly increasing `t`, non-decreasing `p`, starting at `0,0` and ending at `1,1`.
/// Returns `None` when the curve is purely linear (`0,0; 1,1`).
fn build_tm_filter(segments: &[(f64, f64, f64, f64)]) -> Option<String> {
    const EPS: f64 = 1e-4;
    const STEP: f64 = 0.001;

    let mut pts: Vec<(f64, f64)> = vec![(0.0, 0.0)];
    let push_pt = |pts: &mut Vec<(f64, f64)>, t: f64, p: f64| {
        let t = t.clamp(0.0, 1.0);
        let last = *pts.last().unwrap();
        let p = p.clamp(last.1, 1.0);
        if t <= last.0 + EPS {
            pts.last_mut().unwrap().1 = p;
        } else {
            pts.push((t, p));
        }
    };

    for (k, &(ts, te, p0, p1)) in segments.iter().enumerate() {
        let ts = ts.clamp(0.0, 1.0);
        let te = te.clamp(ts, 1.0);
        if k > 0 {
            let prev = *pts.last().unwrap();
            if ts > prev.0 + 2.0 * STEP {
                // Hold at the previous word's end during silent gaps, then step over the invisible space
                push_pt(&mut pts, ts - STEP, prev.1);
                push_pt(&mut pts, ts, p0);
            } else {
                push_pt(&mut pts, ts, p0);
            }
        } else if p0 > EPS {
            // Jump across the leading transparent padding strip immediately so the vertical edge begins right on word 0
            let lead_t = if ts > EPS { ts } else { STEP.min(te) };
            push_pt(&mut pts, lead_t, p0);
        }
        if te > pts.last().unwrap().0 + EPS {
            // Leave room for a final snap to (1.0, 1.0) if the last word finishes before the trailing padding edge
            let end_t = if te >= 1.0 - EPS && p1 < 1.0 - EPS {
                (1.0 - STEP).max(pts.last().unwrap().0 + STEP)
            } else {
                te
            };
            push_pt(&mut pts, end_t, p1);
        } else {
            let next_t = (pts.last().unwrap().0 + STEP).min(1.0);
            push_pt(&mut pts, next_t, p1);
        }
    }

    if pts.last().unwrap().0 < 1.0 - EPS {
        pts.push((1.0, 1.0));
    } else {
        let last = pts.last_mut().unwrap();
        last.0 = 1.0;
        last.1 = 1.0;
    }

    // Drop collinear interior points so a single uniform sweep stays clean (or None if purely linear)
    let mut simplified: Vec<(f64, f64)> = Vec::with_capacity(pts.len());
    for pt in pts {
        while simplified.len() >= 2 {
            let a = simplified[simplified.len() - 2];
            let b = simplified[simplified.len() - 1];
            let c = pt;
            let expected = a.1 + (c.1 - a.1) * ((b.0 - a.0) / (c.0 - a.0));
            if (b.1 - expected).abs() < 5e-4 {
                simplified.pop();
            } else {
                break;
            }
        }
        simplified.push(pt);
    }

    if simplified.len() <= 2 {
        return None;
    }
    Some(
        simplified
            .iter()
            .map(|&(t, p)| format!("{},{}", fmt_filter_num(t), fmt_filter_num(p)))
            .collect::<Vec<_>>()
            .join("; "),
    )
}

/// Compute the smooth Wipe animation for one timed line inside a tight box of width `box_w_in` inches.
/// Returns None if the line has no spans or starts at/after `max_time` (the next verse appearing).
fn line_wipe_plan(
    line: &TimedLine,
    box_w_in: f64,
    size_pt: f64,
    min_time: f64,
    max_time: Option<f64>,
) -> Option<LineWipe> {
    if line.spans.is_empty() {
        return None;
    }
    let first_start = line.spans[0].start.max(min_time);
    if max_time.is_some_and(|hi| first_start >= hi) {
        return None;
    }
    let clamp_t = |t: f64| {
        let t = t.max(min_time);
        max_time.map_or(t, |hi| t.min(hi))
    };
    let clamped: Vec<(usize, usize, f64, f64)> = line
        .spans
        .iter()
        .map(|s| {
            let st = clamp_t(s.start);
            let en = clamp_t(s.end).max(st);
            (s.byte_start, s.byte_end, st, en)
        })
        .collect();
    let t0 = clamped[0].2;
    let t1 = clamped.iter().map(|c| c.3).fold(t0, f64::max);
    let dur = (t1 - t0).max(0.0);
    let start_ms = py::round_int((t0 * 1000.0).max(0.0));
    let dur_ms = py::round_int(dur * 1000.0);
    let rtl = detect_language(&line.text) == "he";
    if dur_ms < MIN_WIPE_MS {
        return Some(LineWipe {
            start_ms,
            dur_ms: 0,
            rtl,
            tm_filter: None,
        });
    }

    let total_em = text_width_em(&line.text);
    let text_w_in = total_em * size_pt / 72.0;
    let text_frac = if box_w_in > 0.0 {
        (text_w_in / box_w_in).clamp(0.0, 1.0)
    } else {
        1.0
    };
    let pad_frac = (1.0 - text_frac) / 2.0;
    let total_bytes = line.text.len().max(1) as f64;
    let m = clamped.len();
    let mut segments = Vec::with_capacity(m);
    for &(bs, be, st, en) in &clamped {
        let (f0, f1) = if total_em > 0.0 {
            (
                text_width_em(&line.text[..bs]) / total_em,
                text_width_em(&line.text[..be]) / total_em,
            )
        } else {
            (bs as f64 / total_bytes, be as f64 / total_bytes)
        };
        let p0 = (pad_frac + f0 * text_frac).clamp(0.0, 1.0);
        let p1 = (pad_frac + f1 * text_frac).clamp(p0, 1.0);
        let ts = ((st - t0) / dur).clamp(0.0, 1.0);
        let te = ((en - t0) / dur).clamp(ts, 1.0);
        segments.push((ts, te, p0, p1));
    }
    let tm_filter = build_tm_filter(&segments);
    Some(LineWipe {
        start_ms,
        dur_ms,
        rtl,
        tm_filter,
    })
}

/// One animation action triggered at a specific song timestamp on a bookmark-driven song slide.
#[derive(Debug, Clone, PartialEq)]
enum SlideEffect {
    Show {
        spid: u32,
        grp_id: u32,
    },
    Hide {
        spid: u32,
        grp_id: u32,
    },
    /// Razor-sharp vertical sweep via `box(out)` on a double-width tall overlay box (`presetID="6" presetClass="entr"`)
    Sweep {
        spid: u32,
        grp_id: u32,
        dur_ms: i64,
        tm_filter: Option<String>,
    },
}

/// Simultaneous effects fired at one timestamp on the song's audio timeline.
#[derive(Debug, Clone, PartialEq)]
struct TimedCue {
    time_ms: i64,
    effects: Vec<SlideEffect>,
}

/// Timing of a single-slide song driven by audio bookmarks (`p14:bmkLst` / `p14:bmkTgt`).
struct SongTimeline {
    audio_spid: u32,
    audio_dur_ms: i64,
    cues: Vec<TimedCue>,
    builds: Vec<(u32, u32)>,
}

/// Build one slide holding the entire timed song: the audio plays continuously from 0, audio bookmarks swap verses
/// cleanly without slide-transition drift, and each timed lyric line fills smoothly word-by-word via a single Wipe
/// shape with a piecewise-linear `tmFilter`.
fn bookmark_song_slide(
    song: &Song,
    theme: &Theme,
    sizes: &Sizes,
    perf_title: &str,
    bg: Option<&str>,
    plan: &SlidePlan,
    audio_name: &str,
) -> Result<SlideXml, String> {
    let mut s = SlideXml::new();
    match bg {
        Some(name) => s.set_background(name),
        None => {
            s.rect(0, 0, SLIDE_WIDTH, SLIDE_HEIGHT, &theme.bg_color);
        }
    }
    s.music_notes(theme);

    let mut grp_counts: HashMap<u32, u32> = HashMap::new();
    let mut builds: Vec<(u32, u32)> = Vec::new();
    // (time_ms, priority [0=Hide, 1=Show, 2=Wipe], effect)
    let mut raw_cues: Vec<(i64, u8, SlideEffect)> = Vec::new();

    let alloc_grp =
        |grp_counts: &mut HashMap<u32, u32>, builds: &mut Vec<(u32, u32)>, spid: u32| -> u32 {
            let g = *grp_counts.entry(spid).or_insert(0);
            *grp_counts.get_mut(&spid).unwrap() += 1;
            builds.push((spid, g));
            g
        };

    let verses = &song.verses;
    let v0_ms = py::round_int((plan.verse_appears[0] * 1000.0).max(0.0));

    // When the audio begins during the intro, show the title shapes from t = 0 and hide them when Verse 1 appears.
    if plan.audio_on_title {
        for spid in add_title_content(&mut s, song, theme, sizes, perf_title)? {
            let grp_id = alloc_grp(&mut grp_counts, &mut builds, spid);
            raw_cues.push((v0_ms, 0, SlideEffect::Hide { spid, grp_id }));
        }
    }

    // Thin divider under the verse header: shared by all verses.
    let divider_spid = s.rect(
        inches(1.0),
        inches(1.3),
        inches(11.333),
        inches(0.02),
        &theme.title_color,
    );
    if plan.audio_on_title {
        let grp_id = alloc_grp(&mut grp_counts, &mut builds, divider_spid);
        raw_cues.push((
            v0_ms,
            1,
            SlideEffect::Show {
                spid: divider_spid,
                grp_id,
            },
        ));
    }

    let highlight_color = crate::theme::highlight_color(song, &theme.text_color);
    for (i, verse) in verses.iter().enumerate() {
        let appears_s = plan.verse_appears[i];
        let appears_ms = py::round_int((appears_s * 1000.0).max(0.0));
        let next_appears_s = plan.verse_appears.get(i + 1).copied();
        let next_appears_ms = next_appears_s.map(|t| py::round_int((t * 1000.0).max(0.0)));
        if next_appears_ms.is_some_and(|exit| exit <= appears_ms) {
            continue;
        }
        let initially_visible = i == 0 && !plan.audio_on_title;
        let mut verse_spids = Vec::new();

        // Header ("Song • Verse i of N")
        let header = header_text(song, verse, i + 1, verses.len());
        let header_p = paragraph(&Para {
            text: &header,
            size_pt: sizes.header,
            bold: true,
            color: &theme.title_color,
            highlight: theme.text_bg_color.as_deref(),
            space_before_pt: None,
            line_spacing: None,
        })?;
        let hdr_spid = s.textbox(HEADER_BOX, &[header_p]);
        verse_spids.push(hdr_spid);
        if !initially_visible {
            let grp_id = alloc_grp(&mut grp_counts, &mut builds, hdr_spid);
            raw_cues.push((
                appears_ms,
                1,
                SlideEffect::Show {
                    spid: hdr_spid,
                    grp_id,
                },
            ));
        }

        // Per-line base textboxes + optional highlight Wipe overlay
        let lines = verse.text_lines();
        let timed_lines = verse_timed_lines(verse);
        let geoms = line_boxes(&lines, sizes.verse);
        for (l, (line_text, &geom)) in lines.iter().zip(&geoms).enumerate() {
            let base_p = paragraph(&Para {
                text: line_text,
                size_pt: sizes.verse,
                bold: true,
                color: &theme.text_color,
                highlight: theme.text_bg_color.as_deref(),
                space_before_pt: None,
                line_spacing: None,
            })?;
            let base_spid = s.line_textbox(geom, &base_p);
            verse_spids.push(base_spid);
            if !initially_visible {
                let grp_id = alloc_grp(&mut grp_counts, &mut builds, base_spid);
                raw_cues.push((
                    appears_ms,
                    1,
                    SlideEffect::Show {
                        spid: base_spid,
                        grp_id,
                    },
                ));
            }

            if let Some(wipe) = timed_lines.as_ref().and_then(|tl| {
                line_wipe_plan(&tl[l], geom.2, sizes.verse, appears_s, next_appears_s)
            }) {
                let hi_p = paragraph(&Para {
                    text: line_text,
                    size_pt: sizes.verse,
                    bold: true,
                    color: &highlight_color,
                    highlight: None,
                    space_before_pt: None,
                    line_spacing: None,
                })?;
                let (hi_spid, eff) = if wipe.dur_ms >= MIN_WIPE_MS {
                    let hi_spid = s.box_highlight_textbox(geom, wipe.rtl, &hi_p);
                    let grp_id = alloc_grp(&mut grp_counts, &mut builds, hi_spid);
                    (
                        hi_spid,
                        SlideEffect::Sweep {
                            spid: hi_spid,
                            grp_id,
                            dur_ms: wipe.dur_ms,
                            tm_filter: wipe.tm_filter,
                        },
                    )
                } else {
                    let hi_spid = s.line_textbox(geom, &hi_p);
                    let grp_id = alloc_grp(&mut grp_counts, &mut builds, hi_spid);
                    (
                        hi_spid,
                        SlideEffect::Show {
                            spid: hi_spid,
                            grp_id,
                        },
                    )
                };
                verse_spids.push(hi_spid);
                raw_cues.push((wipe.start_ms, 2, eff));
            }
        }

        if let Some(exit_ms) = next_appears_ms {
            for spid in verse_spids {
                let grp_id = alloc_grp(&mut grp_counts, &mut builds, spid);
                raw_cues.push((exit_ms, 0, SlideEffect::Hide { spid, grp_id }));
            }
        }
    }

    // Merge simultaneous cues into one timestamped bucket (Hide -> Show -> Wipe)
    raw_cues.sort_by_key(|(t, prio, _)| (*t, *prio));
    let mut cues: Vec<TimedCue> = Vec::new();
    for (time_ms, _, eff) in raw_cues {
        if let Some(last) = cues.last_mut().filter(|c| c.time_ms == time_ms) {
            last.effects.push(eff);
        } else {
            cues.push(TimedCue {
                time_ms,
                effects: vec![eff],
            });
        }
    }

    let bookmarks: Vec<(String, i64)> = cues
        .iter()
        .filter(|c| c.time_ms >= MIN_BOOKMARK_MS)
        .enumerate()
        .map(|(k, c)| (format!("B{}", k + 1), c.time_ms))
        .collect();
    let audio_spid = embed_audio_with_bookmarks(&mut s, audio_name, &bookmarks);

    let song_dur_s =
        if plan.audio_on_title { plan.title } else { 0.0 } + plan.verses.iter().sum::<f64>();
    let audio_dur_ms = py::round_int(song_dur_s * 1000.0).max(1);
    s.song_timeline = Some(SongTimeline {
        audio_spid,
        audio_dur_ms,
        cues,
        builds,
    });
    s.transition = Some(auto_advance(song_dur_s));
    Ok(s)
}

/// Format one `SlideEffect` node inside a timing container.
fn effect_xml(
    eff: &SlideEffect,
    node_type: &str,
    delay: i64,
    next: &mut impl FnMut() -> u32,
) -> String {
    match eff {
        SlideEffect::Show { spid, grp_id } => format!(
            r#"<p:par><p:cTn id="{a}" presetID="1" presetClass="entr" presetSubtype="0" fill="hold" grpId="{grp_id}" nodeType="{node_type}"><p:stCondLst><p:cond delay="{delay}"/></p:stCondLst><p:childTnLst><p:set><p:cBhvr><p:cTn id="{b}" dur="1" fill="hold"><p:stCondLst><p:cond delay="0"/></p:stCondLst></p:cTn><p:tgtEl><p:spTgt spid="{spid}"/></p:tgtEl><p:attrNameLst><p:attrName>style.visibility</p:attrName></p:attrNameLst></p:cBhvr><p:to><p:strVal val="visible"/></p:to></p:set></p:childTnLst></p:cTn></p:par>"#,
            a = next(),
            b = next(),
        ),
        SlideEffect::Hide { spid, grp_id } => format!(
            r#"<p:par><p:cTn id="{a}" presetID="1" presetClass="exit" presetSubtype="0" fill="hold" grpId="{grp_id}" nodeType="{node_type}"><p:stCondLst><p:cond delay="{delay}"/></p:stCondLst><p:childTnLst><p:set><p:cBhvr><p:cTn id="{b}" dur="1" fill="hold"><p:stCondLst><p:cond delay="0"/></p:stCondLst></p:cTn><p:tgtEl><p:spTgt spid="{spid}"/></p:tgtEl><p:attrNameLst><p:attrName>style.visibility</p:attrName></p:attrNameLst></p:cBhvr><p:to><p:strVal val="hidden"/></p:to></p:set></p:childTnLst></p:cTn></p:par>"#,
            a = next(),
            b = next(),
        ),
        SlideEffect::Sweep {
            spid,
            grp_id,
            dur_ms,
            tm_filter,
        } => {
            // `box(out)` has a hard 1-pixel edge (unlike `wipe`, which adds a soft ~12.5% gradient that bleeds into the
            // next word). Direction (LTR vs RTL) is encoded in `box_highlight_textbox`'s half-frame offset and inset.
            let tm_attr = tm_filter
                .as_deref()
                .map_or(String::new(), |f| format!(r#" tmFilter="{}""#, f));
            format!(
                r#"<p:par><p:cTn id="{a}" presetID="6" presetClass="entr" presetSubtype="32" fill="hold" grpId="{grp_id}" nodeType="{node_type}"><p:stCondLst><p:cond delay="{delay}"/></p:stCondLst><p:childTnLst><p:set><p:cBhvr><p:cTn id="{b}" dur="1" fill="hold"><p:stCondLst><p:cond delay="0"/></p:stCondLst></p:cTn><p:tgtEl><p:spTgt spid="{spid}"/></p:tgtEl><p:attrNameLst><p:attrName>style.visibility</p:attrName></p:attrNameLst></p:cBhvr><p:to><p:strVal val="visible"/></p:to></p:set><p:animEffect transition="in" filter="box(out)"><p:cBhvr><p:cTn id="{c}" dur="{dur_ms}"{tm_attr}/><p:tgtEl><p:spTgt spid="{spid}"/></p:tgtEl></p:cBhvr></p:animEffect></p:childTnLst></p:cTn></p:par>"#,
                a = next(),
                b = next(),
                c = next(),
            )
        }
    }
}

/// Timing tree of a single-slide bookmark-driven song. Uses `<mc:AlternateContent>` with `<mc:Choice Requires="p14">`
/// whenever audio bookmarks are present so PowerPoint 2010+ locks every verse switch and line wipe to the audio clock.
fn song_timing_xml(tl: &SongTimeline) -> String {
    let mut id = 4u32; // ids 1-4 are the fixed tmRoot/mainSeq containers
    let mut next = || {
        id += 1;
        id
    };

    let play_cmd = |a: u32, b: u32| {
        format!(
            r#"<p:par><p:cTn id="{a}" presetID="1" presetClass="mediacall" presetSubtype="0" fill="hold" nodeType="withEffect"><p:stCondLst><p:cond delay="0"/></p:stCondLst><p:childTnLst><p:cmd type="call" cmd="playFrom(0.0)"><p:cBhvr><p:cTn id="{b}" dur="{dur}" fill="hold"/><p:tgtEl><p:spTgt spid="{spid}"/></p:tgtEl></p:cBhvr></p:cmd></p:childTnLst></p:cTn></p:par>"#,
            dur = tl.audio_dur_ms,
            spid = tl.audio_spid,
        )
    };
    let audio_node = |node_id: u32| {
        format!(
            r#"<p:audio><p:cMediaNode vol="100000" showWhenStopped="0"><p:cTn id="{node_id}" fill="hold" display="0"><p:stCondLst><p:cond delay="indefinite"/></p:stCondLst><p:endCondLst><p:cond evt="onStopAudio" delay="0"><p:tgtEl><p:sldTgt/></p:tgtEl></p:cond></p:endCondLst></p:cTn><p:tgtEl><p:spTgt spid="{spid}"/></p:tgtEl></p:cMediaNode></p:audio>"#,
            spid = tl.audio_spid,
        )
    };

    let mut main_effects = play_cmd(next(), next());
    for cue in tl.cues.iter().filter(|c| c.time_ms < MIN_BOOKMARK_MS) {
        for eff in &cue.effects {
            main_effects.push_str(&effect_xml(eff, "withEffect", cue.time_ms, &mut next));
        }
    }

    let mut extra_nodes = audio_node(next());
    let mut bmk_index = 0usize;
    for cue in tl.cues.iter().filter(|c| c.time_ms >= MIN_BOOKMARK_MS) {
        bmk_index += 1;
        let bmk_name = format!("B{}", bmk_index);
        let seq_id = next();
        let outer_id = next();
        let inner_id = next();
        let mut seq_effects = String::new();
        for (idx, eff) in cue.effects.iter().enumerate() {
            let nt = if idx == 0 {
                "clickEffect"
            } else {
                "withEffect"
            };
            seq_effects.push_str(&effect_xml(eff, nt, 0, &mut next));
        }
        extra_nodes.push_str(&format!(
            r#"<p:seq concurrent="1" nextAc="seek"><p:cTn id="{seq_id}" restart="whenNotActive" fill="hold" evtFilter="cancelBubble" nodeType="interactiveSeq"><p:stCondLst><p:cond evt="onMediaBookmark" delay="0"><p:tgtEl><p14:bmkTgt spid="{spid}" bmkName="{bmk_name}"/></p:tgtEl></p:cond></p:stCondLst><p:endSync evt="end" delay="0"><p:rtn val="all"/></p:endSync><p:childTnLst><p:par><p:cTn id="{outer_id}" fill="hold"><p:stCondLst><p:cond delay="0"/></p:stCondLst><p:childTnLst><p:par><p:cTn id="{inner_id}" fill="hold"><p:stCondLst><p:cond delay="0"/></p:stCondLst><p:childTnLst>{seq_effects}</p:childTnLst></p:cTn></p:par></p:childTnLst></p:cTn></p:par></p:childTnLst></p:cTn><p:nextCondLst><p:cond evt="onMediaBookmark" delay="0"><p:tgtEl><p14:bmkTgt spid="{spid}" bmkName="{bmk_name}"/></p:tgtEl></p:cond></p:nextCondLst></p:seq>"#,
            spid = tl.audio_spid,
        ));
    }

    let builds = if tl.builds.is_empty() {
        String::new()
    } else {
        let each: String = tl
            .builds
            .iter()
            .map(|(spid, grp_id)| format!(r#"<p:bldP spid="{}" grpId="{}"/>"#, spid, grp_id))
            .collect();
        format!("<p:bldLst>{}</p:bldLst>", each)
    };

    let choice = timing_xml(&main_effects, &extra_nodes, &builds);
    if bmk_index == 0 {
        return choice;
    }
    let fallback = timing_xml(&play_cmd(5, 6), &audio_node(7), "");
    format!(
        r#"<mc:AlternateContent xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"><mc:Choice xmlns:p14="http://schemas.microsoft.com/office/powerpoint/2010/main" Requires="p14">{choice}</mc:Choice><mc:Fallback>{fallback}</mc:Fallback></mc:AlternateContent>"#
    )
}

/// Timing tree of a classic multi-slide audio slide: starts playing from 0 and spans `across_slides` slides.
fn slide_timing(audio: Option<(u32, usize)>) -> Option<String> {
    let (shape, n) = audio?;
    let effects = format!(
        r#"<p:par><p:cTn id="5" presetID="1" presetClass="mediacall" presetSubtype="0" fill="hold" nodeType="afterEffect"><p:stCondLst><p:cond delay="0"/></p:stCondLst><p:childTnLst><p:cmd type="call" cmd="playFrom(0.0)"><p:cBhvr><p:cTn id="6" dur="1" fill="hold"/><p:tgtEl><p:spTgt spid="{shape}"/></p:tgtEl></p:cBhvr></p:cmd></p:childTnLst></p:cTn></p:par>"#,
    );
    let media = format!(
        r#"<p:audio><p:cMediaNode vol="100000" numSld="{n}" showWhenStopped="0"><p:cTn id="7" fill="hold" display="0"><p:stCondLst><p:cond delay="indefinite"/></p:stCondLst><p:endCondLst><p:cond evt="onStopAudio" delay="0"><p:tgtEl><p:sldTgt/></p:tgtEl></p:cond></p:endCondLst></p:cTn><p:tgtEl><p:spTgt spid="{shape}"/></p:tgtEl></p:cMediaNode></p:audio>"#,
    );
    Some(timing_xml(&effects, &media, ""))
}

/// The timing tree around a slide's effects: they start by themselves when the slide appears.
fn timing_xml(effects: &str, media: &str, builds: &str) -> String {
    format!(
        r#"<p:timing><p:tnLst><p:par><p:cTn id="1" dur="indefinite" restart="never" nodeType="tmRoot"><p:childTnLst><p:seq concurrent="1" nextAc="seek"><p:cTn id="2" dur="indefinite" nodeType="mainSeq"><p:childTnLst><p:par><p:cTn id="3" fill="hold"><p:stCondLst><p:cond delay="indefinite"/><p:cond evt="onBegin" delay="0"><p:tn val="2"/></p:cond></p:stCondLst><p:childTnLst><p:par><p:cTn id="4" fill="hold"><p:stCondLst><p:cond delay="0"/></p:stCondLst><p:childTnLst>{effects}</p:childTnLst></p:cTn></p:par></p:childTnLst></p:cTn></p:par></p:childTnLst></p:cTn><p:prevCondLst><p:cond evt="onPrev" delay="0"><p:tgtEl><p:sldTgt/></p:tgtEl></p:cond></p:prevCondLst><p:nextCondLst><p:cond evt="onNext" delay="0"><p:tgtEl><p:sldTgt/></p:tgtEl></p:cond></p:nextCondLst></p:seq>{media}</p:childTnLst></p:cTn></p:par></p:tnLst>{builds}</p:timing>"#
    )
}

/// Timing of a slide holding a video that plays from its start as soon as the slide appears.
fn video_timing(shape: u32, seconds: f64) -> String {
    let effects = format!(
        r#"<p:par><p:cTn id="5" presetID="1" presetClass="mediacall" presetSubtype="0" fill="hold" nodeType="afterEffect"><p:stCondLst><p:cond delay="0"/></p:stCondLst><p:childTnLst><p:cmd type="call" cmd="playFrom(0.0)"><p:cBhvr><p:cTn id="6" dur="{ms}" fill="hold"/><p:tgtEl><p:spTgt spid="{shape}"/></p:tgtEl></p:cBhvr></p:cmd></p:childTnLst></p:cTn></p:par>"#,
        ms = py::round_int(seconds * 1000.0).max(1),
        shape = shape
    );
    let media = format!(
        r#"<p:video><p:cMediaNode vol="100000" showWhenStopped="0"><p:cTn id="7" fill="hold" display="0"><p:stCondLst><p:cond delay="indefinite"/></p:stCondLst><p:endCondLst><p:cond evt="onStopAudio" delay="0"><p:tgtEl><p:sldTgt/></p:tgtEl></p:cond></p:endCondLst></p:cTn><p:tgtEl><p:spTgt spid="{shape}"/></p:tgtEl></p:cMediaNode></p:video>"#,
        shape = shape
    );
    timing_xml(&effects, &media, "")
}

/// The media file parts of the package: partname -> bytes and content type
struct Media {
    name: String,
    content_type: Option<&'static str>,
    data: Vec<u8>,
}

/// Embed an audio shape in `slide` with optional `p14:bmkLst` media bookmarks; returns its shape id.
fn embed_audio_with_bookmarks(
    slide: &mut SlideXml,
    audio_name: &str,
    bookmarks: &[(String, i64)],
) -> u32 {
    let audio_rid = slide.rel(RT_AUDIO, &format!("../media/{}", audio_name));
    let media_rid = slide.rel(RT_MEDIA, &format!("../media/{}", audio_name));
    let image_rid = slide.rel(RT_IMAGE, "../media/image1.png");
    let id = slide.next_id;
    slide.next_id += 1;
    let p14_media = if bookmarks.is_empty() {
        format!(
            r#"<p14:media xmlns:p14="http://schemas.microsoft.com/office/powerpoint/2010/main" r:embed="{media_rid}"/>"#
        )
    } else {
        let items: String = bookmarks
            .iter()
            .map(|(name, ms)| format!(r#"<p14:bmk name="{}" time="{}"/>"#, xml_attr(name), ms))
            .collect();
        format!(
            r#"<p14:media xmlns:p14="http://schemas.microsoft.com/office/powerpoint/2010/main" r:embed="{media_rid}"><p14:bmkLst>{items}</p14:bmkLst></p14:media>"#
        )
    };
    slide.shapes.push_str(&format!(
        r#"<p:pic><p:nvPicPr><p:cNvPr id="{id}" name="Song audio" descr="image.png"><a:hlinkClick r:id="" action="ppaction://media"/></p:cNvPr><p:cNvPicPr><a:picLocks noChangeAspect="1"/></p:cNvPicPr><p:nvPr><a:audioFile r:link="{audio_rid}"/><p:extLst><p:ext uri="{{DAA4B4D4-6D71-4841-9C94-3DE7FCFB9230}}">{p14_media}</p:ext></p:extLst></p:nvPr></p:nvPicPr><p:blipFill><a:blip r:embed="{image_rid}"/><a:stretch><a:fillRect/></a:stretch></p:blipFill><p:spPr><a:xfrm><a:off x="91440" y="91440"/><a:ext cx="274320" cy="274320"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr></p:pic>"#,
    ));
    id
}

/// Embed the audio in the slide, set to start automatically and keep playing across the next slides.
fn embed_audio(slide: &mut SlideXml, audio_name: &str, across_slides: usize) {
    let id = embed_audio_with_bookmarks(slide, audio_name, &[]);
    slide.audio = Some((id, across_slides));
}

/// Put the video on the slide, as large as fits, set to play by itself when the slide appears.
fn embed_video(
    slide: &mut SlideXml,
    video_name: &str,
    poster_name: &str,
    (width, height): (u32, u32),
    seconds: f64,
) {
    let video_rid = slide.rel(RT_VIDEO, &format!("../media/{}", video_name));
    let media_rid = slide.rel(RT_MEDIA, &format!("../media/{}", video_name));
    let image_rid = slide.rel(RT_IMAGE, &format!("../media/{}", poster_name));
    // Fit the slide, centred (an HD video fills it)
    let scale =
        (SLIDE_WIDTH as f64 / width.max(1) as f64).min(SLIDE_HEIGHT as f64 / height.max(1) as f64);
    let (cx, cy) = (
        (width as f64 * scale) as i64,
        (height as f64 * scale) as i64,
    );
    let (x, y) = ((SLIDE_WIDTH - cx) / 2, (SLIDE_HEIGHT - cy) / 2);
    let id = slide.next_id;
    slide.next_id += 1;
    slide.shapes.push_str(&format!(
        r#"<p:pic><p:nvPicPr><p:cNvPr id="{id}" name="Karaoke video" descr="poster.png"><a:hlinkClick r:id="" action="ppaction://media"/></p:cNvPr><p:cNvPicPr><a:picLocks noChangeAspect="1"/></p:cNvPicPr><p:nvPr><a:videoFile r:link="{v}"/><p:extLst><p:ext uri="{{DAA4B4D4-6D71-4841-9C94-3DE7FCFB9230}}"><p14:media xmlns:p14="http://schemas.microsoft.com/office/powerpoint/2010/main" r:embed="{m}"/></p:ext></p:extLst></p:nvPr></p:nvPicPr><p:blipFill><a:blip r:embed="{i}"/><a:stretch><a:fillRect/></a:stretch></p:blipFill><p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr></p:pic>"#,
        id = id,
        v = video_rid,
        m = media_rid,
        i = image_rid,
        x = x,
        y = y,
        cx = cx,
        cy = cy
    ));
    slide.video = Some((id, seconds));
}

/// An imported karaoke video as it is: its title slide, then a slide with the video, which starts by itself and moves on to
/// the next song when it ends. Returns the slides.
fn video_song_slides(
    song: &Song,
    video: &Path,
    theme: &Theme,
    title: &str,
    wait_for_click: bool,
    media: &mut Vec<Media>,
) -> Result<Vec<SlideXml>, String> {
    let info = crate::h264::probe(video).map_err(|e| format!("{}: {}", song_title(song), e))?;
    let data = std::fs::read(video).map_err(|e| e.to_string())?;
    let poster = crate::h264::poster_png(video, (info.duration * 0.1).min(10.0))?;
    let next = |prefix: &str, ext: &str, media: &[Media]| -> String {
        (1..)
            .map(|n| format!("{}{}{}", prefix, n, ext))
            .find(|c| !media.iter().any(|m| &m.name == c))
            .unwrap_or_default()
    };
    let video_name = next("video", ".mp4", media);
    media.push(Media {
        name: video_name.clone(),
        content_type: Some("video/mp4"),
        data,
    });
    let poster_name = next("poster", ".png", media);
    media.push(Media {
        name: poster_name.clone(),
        content_type: Some("image/png"),
        data: poster,
    });

    let sizes = song_font_sizes(song);
    let mut intro = title_slide(song, theme, &sizes, title, None)?;
    // Waits for a click, or moves on by itself after a few seconds
    if !wait_for_click {
        intro.transition = Some(auto_advance(LEAD_IN_SECONDS));
    }
    let mut show = SlideXml::new();
    show.rect(0, 0, SLIDE_WIDTH, SLIDE_HEIGHT, "#000000");
    embed_video(
        &mut show,
        &video_name,
        &poster_name,
        (info.width, info.height),
        info.duration,
    );
    // The next song follows by itself a moment after the video ends
    show.transition = Some(auto_advance(info.duration + 1.0));
    Ok(vec![intro, show])
}

fn content_type_for(ext: &str) -> Option<&'static str> {
    AUDIO_CONTENT_TYPES
        .iter()
        .find(|(e, _)| *e == ext)
        .map(|(_, ct)| *ct)
}

/// The audio as PowerPoint can play it: the file itself, or an MP3 copy. None if it can't be converted.
fn powerpoint_audio(audio_path: &Path) -> Option<(String, Vec<u8>)> {
    let ext = audio_path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    if content_type_for(&ext).is_some() {
        return std::fs::read(audio_path).ok().map(|d| (ext, d));
    }
    match audio::convert_to_mp3(audio_path, 192) {
        Ok(data) => Some((".mp3".into(), data)),
        Err(e) => {
            crate::log::warn(&format!(
                "Audio for the deck could not be converted to MP3: {}",
                e
            ));
            None
        }
    }
}

fn audio_duration(song: &Song, audio_path: &Path) -> f64 {
    let probed = audio::probe_duration(audio_path);
    if probed != 0.0 {
        return probed;
    }
    song.duration.filter(|d| *d != 0.0).unwrap_or(0.0)
}

/// The media part holding a song's background picture (added to the package the first time it is needed), or None for a
/// song with a plain background.
fn song_background(
    song: &Song,
    theme: &Theme,
    known: &mut Vec<(String, String)>,
    media: &mut Vec<Media>,
) -> Result<Option<String>, String> {
    let Some(key) = background::cache_key(song, theme) else {
        return Ok(None);
    };
    if let Some((_, name)) = known.iter().find(|(k, _)| *k == key) {
        return Ok(Some(name.clone()));
    }
    let Some(image) = background::render(song, theme) else {
        return Ok(None);
    };
    let name = format!("background{}.png", known.len() + 1);
    media.push(Media {
        name: name.clone(),
        content_type: Some("image/png"),
        data: background::to_png(&image.rgb)?,
    });
    known.push((key, name.clone()));
    Ok(Some(name))
}

/// Generate a 16:9 widescreen deck for a setlist or song; returns its path.
/// With `wait_for_click`, each song with audio stays on its title slide until the presenter clicks; the audio and the
/// timed slides then start from that click.
/// With `word_animation`, the verses of a timed song with audio color their words in as they are sung (only verses with
/// word timing, like the video).
pub fn generate_presentation(
    songs: &[Song],
    title: &str,
    filename_prefix: &str,
    theme: Option<&Dict>,
    wait_for_click: bool,
    word_animation: bool,
) -> Result<PathBuf, String> {
    let base_theme = resolve_theme(theme);
    let dir = &paths().presentations;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;

    let mut slides: Vec<SlideXml> = Vec::new();
    let mut media: Vec<Media> = Vec::new();
    let mut icon_used = false;
    let mut backgrounds: Vec<(String, String)> = Vec::new(); // (picture key, media part name), one entry per distinct picture

    for song in songs {
        let theme = base_theme.for_song(song);
        if let Some(video) = song.imported_video_path() {
            slides.extend(video_song_slides(
                song,
                &video,
                &theme,
                title,
                wait_for_click,
                &mut media,
            )?);
            continue;
        }
        let verses = &song.verses;
        let sizes = song_font_sizes(song);
        let bg = song_background(song, &theme, &mut backgrounds, &mut media)?;
        let bg = bg.as_deref();

        // Check audio + timing before building slides: with `word_animation` on, a timed song with audio runs on one
        // bookmark-driven slide (after an optional title slide) so word fills wipe smoothly with zero audio drift.
        let audio = song
            .audio_file()
            .and_then(|p| powerpoint_audio(&p).map(|(ext, data)| (p, ext, data)));
        if let Some((audio_path, ext, data)) = audio {
            let plan = slide_durations(song, audio_duration(song, &audio_path));
            // Like python-pptx's next_partname: the first free /ppt/media/audioN<ext>
            let mut n = 1;
            let name = loop {
                let candidate = format!("audio{}{}", n, ext);
                if !media.iter().any(|m| m.name == candidate) {
                    break candidate;
                }
                n += 1;
            };
            if let (true, Some(plan)) = (word_animation, &plan) {
                if wait_for_click || !plan.audio_on_title {
                    let mut intro = title_slide(song, &theme, &sizes, title, bg)?;
                    if !wait_for_click {
                        intro.transition = Some(auto_advance(LEAD_IN_SECONDS));
                    }
                    slides.push(intro);
                }
                slides.push(bookmark_song_slide(
                    song, &theme, &sizes, title, bg, plan, &name,
                )?);
                media.push(Media {
                    name,
                    content_type: content_type_for(&ext),
                    data,
                });
                icon_used = true;
                continue;
            }

            let first = slides.len();
            slides.push(title_slide(song, &theme, &sizes, title, bg)?);
            for (i, verse) in verses.iter().enumerate() {
                slides.push(verse_slide(
                    song,
                    verse,
                    i + 1,
                    verses.len(),
                    &theme,
                    &sizes,
                    bg,
                )?);
            }
            let mut count = slides.len() - first;
            // Seconds each slide of the song is shown (None: until the presenter clicks)
            let mut durations: Option<Vec<Option<f64>>> = plan.as_ref().map(|p| {
                std::iter::once(p.title)
                    .chain(p.verses.iter().copied())
                    .map(Some)
                    .collect()
            });
            let mut audio_slide = if plan.as_ref().is_some_and(|p| !p.audio_on_title) && count > 1 {
                1
            } else {
                0
            };
            if wait_for_click {
                // The first title slide waits for a click; the audio starts on the slide after it
                if plan.as_ref().is_some_and(|p| p.audio_on_title) {
                    // An identical copy of the title carries the audio and the intro time, so nothing changes on screen
                    slides.insert(first + 1, title_slide(song, &theme, &sizes, title, bg)?);
                    count += 1;
                    if let Some(d) = durations.as_mut() {
                        d.insert(0, None);
                    }
                    audio_slide = 1;
                } else if plan.is_some() {
                    if let Some(d) = durations.as_mut() {
                        d[0] = None;
                    }
                } else if count > 1 {
                    audio_slide = 1;
                }
            }
            if let Some(durations) = &durations {
                for (slide, secs) in slides[first..].iter_mut().zip(durations) {
                    if let Some(secs) = secs {
                        slide.transition = Some(auto_advance(*secs));
                    }
                }
            }
            embed_audio(&mut slides[first + audio_slide], &name, count - audio_slide);
            media.push(Media {
                name,
                content_type: content_type_for(&ext),
                data,
            });
            icon_used = true;
            continue;
        }

        slides.push(title_slide(song, &theme, &sizes, title, bg)?);
        for (i, verse) in verses.iter().enumerate() {
            slides.push(verse_slide(
                song,
                verse,
                i + 1,
                verses.len(),
                &theme,
                &sizes,
                bg,
            )?);
        }
    }

    let timestamp = py::time_now() as i64;
    let out_path = dir.join(format!(
        "{}_{}.pptx",
        py::clean_prefix(filename_prefix),
        timestamp
    ));
    write_package(&out_path, &slides, &media, icon_used)?;
    Ok(out_path)
}

fn content_types_xml(slide_count: usize, media: &[Media], icon_used: bool) -> String {
    let mut defaults: Vec<(&str, &str)> = vec![
        (
            "bin",
            "application/vnd.openxmlformats-officedocument.presentationml.printerSettings",
        ),
        ("jpeg", "image/jpeg"),
        (
            "rels",
            "application/vnd.openxmlformats-package.relationships+xml",
        ),
        ("xml", "application/xml"),
    ];
    if icon_used {
        defaults.push(("png", "image/png"));
    }
    defaults.sort();
    let mut overrides: Vec<(String, String)> = STATIC_OVERRIDES
        .iter()
        .map(|(p, c)| (p.to_string(), c.to_string()))
        .collect();
    for i in 1..=slide_count {
        overrides.push((format!("/ppt/slides/slide{}.xml", i), CT_SLIDE.into()));
    }
    for m in media {
        overrides.push((
            format!("/ppt/media/{}", m.name),
            m.content_type.unwrap_or("application/octet-stream").into(),
        ));
    }
    overrides.sort();
    let mut xml = format!(
        r#"{}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">"#,
        XML_DECL
    );
    for (ext, ct) in defaults {
        xml.push_str(&format!(
            r#"<Default Extension="{}" ContentType="{}"/>"#,
            ext, ct
        ));
    }
    for (part, ct) in overrides {
        xml.push_str(&format!(
            r#"<Override PartName="{}" ContentType="{}"/>"#,
            xml_attr(&part),
            ct
        ));
    }
    xml.push_str("</Types>");
    xml
}

fn write_package(
    out_path: &Path,
    slides: &[SlideXml],
    media: &[Media],
    icon_used: bool,
) -> Result<(), String> {
    let file = std::fs::File::create(out_path).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipWriter::new(std::io::BufWriter::new(file));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    // Videos and sound are compressed already: storing them saves minutes on a big deck and costs nothing in size
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let mut put = |name: &str, data: &[u8]| -> Result<(), String> {
        let compressed =
            !(name.ends_with(".mp4") || name.ends_with(".mp3") || name.ends_with(".m4a"));
        zip.start_file(name, if compressed { options } else { stored })
            .map_err(|e| e.to_string())?;
        zip.write_all(data).map_err(|e| e.to_string())
    };

    // Same order python-pptx wrote the parts in
    put(
        "[Content_Types].xml",
        content_types_xml(slides.len(), media, icon_used).as_bytes(),
    )?;
    put(PKG_RELS.0, PKG_RELS.1)?;
    for (name, data) in HEAD_PARTS {
        put(name, data)?;
    }
    let ids: String = (0..slides.len())
        .map(|i| format!(r#"<p:sldId id="{}" r:id="rId{}"/>"#, 256 + i, 7 + i))
        .collect();
    put(
        "ppt/presentation.xml",
        PRESENTATION_XML.replace("{SLIDE_IDS}", &ids).as_bytes(),
    )?;
    let mut rels = String::from(concat!(
        r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="slideMasters/slideMaster1.xml"/>"#,
        r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/printerSettings" Target="printerSettings/printerSettings1.bin"/>"#,
        r#"<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/presProps" Target="presProps.xml"/>"#,
        r#"<Relationship Id="rId4" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/viewProps" Target="viewProps.xml"/>"#,
        r#"<Relationship Id="rId5" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme" Target="theme/theme1.xml"/>"#,
        r#"<Relationship Id="rId6" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/tableStyles" Target="tableStyles.xml"/>"#
    ));
    for i in 0..slides.len() {
        rels.push_str(&format!(
            r#"<Relationship Id="rId{}" Type="{}" Target="slides/slide{}.xml"/>"#,
            7 + i,
            RT_SLIDE,
            i + 1
        ));
    }
    put(
        "ppt/_rels/presentation.xml.rels",
        format!(
            r#"{}<Relationships xmlns="{}">{}</Relationships>"#,
            XML_DECL, REL_NS, rels
        )
        .as_bytes(),
    )?;
    for (name, data) in TEMPLATE_PARTS {
        put(name, data)?;
    }
    let mut written: Vec<String> = Vec::new();
    for (i, slide) in slides.iter().enumerate() {
        put(
            &format!("ppt/slides/slide{}.xml", i + 1),
            slide.xml().as_bytes(),
        )?;
        put(
            &format!("ppt/slides/_rels/slide{}.xml.rels", i + 1),
            slide.rels_xml().as_bytes(),
        )?;
        // Media parts follow the first slide that refers to them
        for (_, target) in slide.rels.iter().skip(1) {
            let name = target.trim_start_matches("../media/").to_string();
            if written.contains(&name) {
                continue;
            }
            if name == "image1.png" {
                put("ppt/media/image1.png", ICON_PNG)?;
            } else if let Some(m) = media.iter().find(|m| m.name == name) {
                put(&format!("ppt/media/{}", m.name), &m.data)?;
            }
            written.push(name);
        }
    }
    put(THUMBNAIL.0, THUMBNAIL.1)?;
    zip.finish().map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn sample_verse() -> Value {
        serde_json::json!({
            "text": "Listen, baby\nNo way",
            "start_time": 10.0, "end_time": 15.0,
            "lines": [
                {"text": "Listen, baby", "start_time": 10.0, "end_time": 12.0, "words": [
                    {"text": "Listen,", "start_time": 10.0, "end_time": 11.0}, {"text": "baby", "start_time": 11.5, "end_time": 12.0}]},
                {"text": "No way", "start_time": 13.0, "end_time": 14.0, "words": [
                    {"text": "No", "start_time": 13.0, "end_time": 13.4}, {"text": "way", "start_time": 13.6, "end_time": 14.0}]}]
        })
    }

    fn hebrew_verse() -> Value {
        serde_json::json!({
            "text": "עוד לא תמו כל פלאייך",
            "start_time": 16.0, "end_time": 20.0,
            "lines": [
                {"text": "עוד לא תמו כל פלאייך", "start_time": 16.0, "end_time": 19.0, "words": [
                    {"text": "עוד", "start_time": 16.0, "end_time": 16.4},
                    {"text": "לא", "start_time": 16.6, "end_time": 17.0},
                    {"text": "תמו", "start_time": 17.2, "end_time": 17.8},
                    {"text": "כל", "start_time": 18.0, "end_time": 18.3},
                    {"text": "פלאייך", "start_time": 18.4, "end_time": 19.0}]}]
        })
    }

    fn parse_tm_filter(s: &str) -> Vec<(f64, f64)> {
        s.split(';')
            .map(|pair| {
                let (t, p) = pair.trim().split_once(',').expect("t,p pair");
                (t.parse::<f64>().unwrap(), p.parse::<f64>().unwrap())
            })
            .collect()
    }

    #[test]
    fn the_text_background_is_a_highlight_on_the_runs_only() {
        let mut para = Para {
            text: "Hello",
            size_pt: 40.0,
            bold: true,
            color: "#FFFFFF",
            highlight: None,
            space_before_pt: None,
            line_spacing: None,
        };
        assert!(!paragraph(&para).unwrap().contains("highlight"));
        para.highlight = Some("#1E3A8A");
        let xml = paragraph(&para).unwrap();
        assert!(xml.contains(r#"<a:r><a:rPr sz="4000" b="1"><a:solidFill><a:srgbClr val="FFFFFF"/></a:solidFill><a:highlight><a:srgbClr val="1E3A8A"/></a:highlight>"#));
    }

    #[test]
    fn verse_timed_lines_locates_words_and_rejects_edited_verses() {
        let tl = verse_timed_lines(&Verse::from_value(sample_verse())).unwrap();
        assert_eq!(tl.len(), 2);
        assert_eq!(
            &tl[0].text[tl[0].spans[0].byte_start..tl[0].spans[0].byte_end],
            "Listen,"
        );
        assert_eq!(
            &tl[0].text[tl[0].spans[1].byte_start..tl[0].spans[1].byte_end],
            "baby"
        );
        assert_eq!(
            &tl[1].text[tl[1].spans[0].byte_start..tl[1].spans[0].byte_end],
            "No"
        );
        assert_eq!(
            &tl[1].text[tl[1].spans[1].byte_start..tl[1].spans[1].byte_end],
            "way"
        );

        // Hebrew UTF-8 byte offsets map cleanly to each word
        let he = verse_timed_lines(&Verse::from_value(hebrew_verse())).unwrap();
        let words: Vec<&str> = he[0]
            .spans
            .iter()
            .map(|s| &he[0].text[s.byte_start..s.byte_end])
            .collect();
        assert_eq!(words, vec!["עוד", "לא", "תמו", "כל", "פלאייך"]);

        // Line-only timing (without words) yields one span for the whole line
        let line_only = serde_json::json!({
            "text": "Hello world", "start_time": 1.0,
            "lines": [{"text": "Hello world", "start_time": 1.0, "end_time": 2.5}]
        });
        let lo = verse_timed_lines(&Verse::from_value(line_only)).unwrap();
        assert_eq!(lo[0].spans.len(), 1);
        assert_eq!(
            &lo[0].text[lo[0].spans[0].byte_start..lo[0].spans[0].byte_end],
            "Hello world"
        );

        // Edited text or missing lines gets no animation
        let mut edited = sample_verse();
        edited["text"] = serde_json::json!("Listen, baby!\nNo way");
        assert!(verse_timed_lines(&Verse::from_value(edited)).is_none());
        assert!(verse_timed_lines(&Verse::from_value(
            serde_json::json!({"text": "a b", "start_time": 1.0})
        ))
        .is_none());
    }

    #[test]
    fn tm_filter_holds_across_gaps_and_sweeps_smoothly_across_words() {
        // Uniform single span simplifies to None (linear wipe)
        assert_eq!(build_tm_filter(&[(0.0, 1.0, 0.0, 1.0)]), None);

        // Two words with a gap in the middle: 0..0.3 -> 0..0.45, hold during 0.3..0.7, 0.7..1.0 -> 0.50..1.0
        let f = build_tm_filter(&[(0.0, 0.3, 0.0, 0.45), (0.7, 1.0, 0.50, 1.0)]).unwrap();
        let pts = parse_tm_filter(&f);
        assert_eq!(pts.first(), Some(&(0.0, 0.0)));
        assert_eq!(pts.last(), Some(&(1.0, 1.0)));
        // Strictly increasing t, non-decreasing p
        assert!(pts.windows(2).all(|w| w[1].0 > w[0].0 && w[1].1 >= w[0].1));
        // Holds at 0.45 across the silent gap
        assert!(pts
            .iter()
            .any(|&(t, p)| (t - 0.3).abs() < 1e-3 && (p - 0.45).abs() < 1e-3));
        assert!(pts
            .iter()
            .any(|&(t, p)| (t - 0.699).abs() < 1e-3 && (p - 0.45).abs() < 1e-3));

        // Instant words still produce strictly increasing t without divide-by-zero
        let inst = build_tm_filter(&[(0.0, 0.0, 0.0, 0.45), (0.5, 0.5, 0.50, 1.0)]).unwrap();
        let ipts = parse_tm_filter(&inst);
        assert_eq!(ipts.first(), Some(&(0.0, 0.0)));
        assert_eq!(ipts.last(), Some(&(1.0, 1.0)));
        assert!(ipts.windows(2).all(|w| w[1].0 > w[0].0 && w[1].1 >= w[0].1));
    }

    #[test]
    fn line_wipe_plan_sets_direction_and_clamps_to_verse_bounds() {
        let en = verse_timed_lines(&Verse::from_value(sample_verse())).unwrap();
        let boxes = line_boxes(&["Listen, baby".into(), "No way".into()], 60.0);
        let w0 = line_wipe_plan(&en[0], boxes[0].2, 60.0, 8.0, Some(15.5)).unwrap();
        assert_eq!((w0.start_ms, w0.dur_ms, w0.rtl), (10000, 2000, false));
        let pts = parse_tm_filter(w0.tm_filter.as_deref().unwrap());
        assert_eq!(pts.first(), Some(&(0.0, 0.0)));
        assert_eq!(pts.last(), Some(&(1.0, 1.0)));
        assert!(pts.windows(2).all(|w| w[1].0 > w[0].0 && w[1].1 >= w[0].1));

        // Hebrew line gets rtl = true (wipe(right))
        let he = verse_timed_lines(&Verse::from_value(hebrew_verse())).unwrap();
        let hboxes = line_boxes(&["עוד לא תמו כל פלאייך".into()], 60.0);
        let hw = line_wipe_plan(&he[0], hboxes[0].2, 60.0, 15.0, None).unwrap();
        assert_eq!((hw.start_ms, hw.dur_ms, hw.rtl), (16000, 3000, true));
        assert!(hw.tm_filter.is_some());

        // Line starting at or after the next verse appears is skipped
        assert!(line_wipe_plan(&en[0], boxes[0].2, 60.0, 8.0, Some(10.0)).is_none());

        // Instant line produces dur_ms = 0 (rendered as Appear)
        let instant = serde_json::json!({
            "text": "שלום", "start_time": 1.0,
            "lines": [{"text": "שלום", "start_time": 1.0, "end_time": 1.0, "words": [
                {"text": "שלום", "start_time": 1.0, "end_time": 1.0}]}]
        });
        let itl = verse_timed_lines(&Verse::from_value(instant)).unwrap();
        let iw = line_wipe_plan(&itl[0], 3.0, 60.0, 0.0, None).unwrap();
        assert_eq!((iw.start_ms, iw.dur_ms, iw.tm_filter), (1000, 0, None));
    }

    #[test]
    fn bookmark_song_slide_uses_bookmarks_and_per_line_wipes() {
        let song = Song::from_value(serde_json::json!({
            "title": "Test Song",
            "artist": "Singer",
            "verses": [sample_verse(), hebrew_verse()]
        }));
        let theme = resolve_theme(None);
        let sizes = song_font_sizes(&song);
        let plan = slide_durations(&song, 22.0).unwrap();
        assert!(plan.audio_on_title);

        let slide =
            bookmark_song_slide(&song, &theme, &sizes, "Show", None, &plan, "audio1.mp3").unwrap();
        let xml = slide.xml();

        // Bookmarks declared inside p14:media and referenced via p14:bmkTgt in AlternateContent
        assert!(xml.contains("<p14:bmkLst>"));
        assert!(xml.contains(r#"<mc:AlternateContent xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">"#));
        assert!(xml.contains(r#"evt="onMediaBookmark""#));
        assert!(xml.contains("<p14:bmkTgt "));
        assert!(xml.contains("<mc:Fallback>"));

        // Smooth hard-edge sweeps via box(out) + tmFilter; LTR uses lIns>0 & rIns=0, Hebrew RTL uses lIns=0 & rIns>0
        assert!(xml.contains(r#"filter="box(out)""#));
        assert!(!xml.contains(r#"filter="wipe("#));
        assert!(xml.contains(r#"tmFilter="0,0;"#));
        assert!(!xml.contains("charRg"));
        assert!(
            xml.contains(r#"tIns="0" rIns="0" bIns="0" anchor="ctr"><a:noAutofit/></a:bodyPr>"#)
        );
        assert!(xml.contains(r#"lIns="0" tIns="0" rIns=""#));

        // Low shape count: 3 lines total => only 3 base + 3 highlight boxes (nowhere near 100+ boxes!)
        let sweep_count = xml.matches(r#"presetID="6" presetClass="entr""#).count();
        assert_eq!(sweep_count, 3);

        // Every <p:cTn id="..."> inside <mc:Choice> is unique
        let choice = xml
            .split("<mc:Choice ")
            .nth(1)
            .unwrap()
            .split("</mc:Choice>")
            .next()
            .unwrap();
        let ids: Vec<u32> = choice
            .split(r#"<p:cTn id=""#)
            .skip(1)
            .map(|r| r.split('"').next().unwrap().parse().unwrap())
            .collect();
        let mut sorted = ids.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), ids.len());

        // Verse 0 starting at t = 0 (audio_on_title = false): no title hide, early (<50ms) cue goes in mainSeq
        let early_song = Song::from_value(serde_json::json!({
            "title": "Immediate",
            "verses": [{
                "text": "Go now",
                "start_time": 0.0, "end_time": 3.0,
                "lines": [{"text": "Go now", "start_time": 0.0, "end_time": 2.0, "words": [
                    {"text": "Go", "start_time": 0.0, "end_time": 0.5},
                    {"text": "now", "start_time": 1.0, "end_time": 2.0}]}]
            }]
        }));
        let eplan = slide_durations(&early_song, 4.0).unwrap();
        assert!(!eplan.audio_on_title);
        let eslide = bookmark_song_slide(
            &early_song,
            &theme,
            &song_font_sizes(&early_song),
            "",
            None,
            &eplan,
            "audio1.mp3",
        )
        .unwrap();
        let exml = eslide.xml();
        assert!(exml.contains(r#"filter="box(out)""#));
        assert!(!exml.contains("<p14:bmkLst>")); // single cue at t = 0 runs directly in mainSeq
    }

    #[test]
    fn classic_slide_timing_is_audio_only() {
        let audio = slide_timing(Some((5, 4))).unwrap();
        assert!(audio.contains(r#"cmd="playFrom(0.0)""#) && audio.contains(r#"numSld="4""#));
        assert!(
            audio.contains(r#"<p:cTn id="7" fill="hold" display="0">"#)
                && !audio.contains("entr")
                && !audio.contains("bldLst")
        );
        assert!(slide_timing(None).is_none());
    }

    #[test]
    fn bookmark_song_package_writes_valid_pptx() {
        // 8-second silent 8kHz 16-bit mono WAV so PowerPoint can open and play it end-to-end
        let samples = 8000usize * 8;
        let data_bytes = (samples * 2) as u32;
        let mut wav = Vec::with_capacity(44 + data_bytes as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&8000u32.to_le_bytes());
        wav.extend_from_slice(&16000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());
        wav.resize(44 + data_bytes as usize, 0);

        let song = Song::from_value(serde_json::json!({
            "title": "שיר בדיקה",
            "artist": "Test Artist",
            "verses": [
                {
                    "text": "One two three\nFour five",
                    "start_time": 2.2, "end_time": 4.8,
                    "lines": [
                        {"text": "One two three", "start_time": 2.2, "end_time": 3.4, "words": [
                            {"text": "One", "start_time": 2.2, "end_time": 2.5},
                            {"text": "two", "start_time": 2.7, "end_time": 3.0},
                            {"text": "three", "start_time": 3.1, "end_time": 3.4}
                        ]},
                        {"text": "Four five", "start_time": 3.7, "end_time": 4.6, "words": [
                            {"text": "Four", "start_time": 3.7, "end_time": 4.1},
                            {"text": "five", "start_time": 4.3, "end_time": 4.6}
                        ]}
                    ]
                },
                {
                    "text": "עוד לא תמו כל פלאייך",
                    "start_time": 5.0, "end_time": 7.6,
                    "lines": [
                        {"text": "עוד לא תמו כל פלאייך", "start_time": 5.0, "end_time": 7.4, "words": [
                            {"text": "עוד", "start_time": 5.0, "end_time": 5.3},
                            {"text": "לא", "start_time": 5.5, "end_time": 5.8},
                            {"text": "תמו", "start_time": 6.0, "end_time": 6.4},
                            {"text": "כל", "start_time": 6.6, "end_time": 6.8},
                            {"text": "פלאייך", "start_time": 6.9, "end_time": 7.4}
                        ]}
                    ]
                }
            ]
        }));
        let theme = resolve_theme(None);
        let sizes = song_font_sizes(&song);
        let plan = slide_durations(&song, 8.0).unwrap();
        let song_slide = bookmark_song_slide(
            &song,
            &theme,
            &sizes,
            "Sing-Along",
            None,
            &plan,
            "audio1.wav",
        )
        .unwrap();
        let media = vec![Media {
            name: "audio1.wav".into(),
            content_type: Some("audio/wav"),
            data: wav,
        }];
        let out = std::env::temp_dir().join("singalong_bmk_test.pptx");
        write_package(&out, &[song_slide], &media, true).unwrap();

        let file = std::fs::File::open(&out).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        let mut s1 = String::new();
        std::io::Read::read_to_string(
            &mut archive.by_name("ppt/slides/slide1.xml").unwrap(),
            &mut s1,
        )
        .unwrap();
        assert!(s1.contains("<p14:bmkLst>") && s1.contains("<p14:bmkTgt "));
        assert!(archive.by_name("ppt/media/audio1.wav").is_ok());
        let _ = std::fs::remove_file(&out);
    }
}
