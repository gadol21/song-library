//! 16:9 PowerPoint decks for a song or a setlist (the Python app's pptx_generator.py).
//!
//! The package is the one python-pptx produced: its template parts are embedded verbatim (assets/pptx) and the
//! slides are written as the same XML. A song with audio gets it embedded; if its verses are timed the slides
//! also advance by themselves, each shown for exactly its verse, and the audio starts playing on its own.
//! Every slide has decorative music notes in its side margins (`notes.rs`, the same ones the video shows).

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::audio;
use crate::background;
use crate::config::paths;
use crate::notes::{self, Seg};
use crate::py::{self, Dict};
use crate::scroll::{self, ScrollLine};
use crate::slides::{self, CustomSlide, RectPx, ResolvedItem};
use crate::song::{Hida, Song, Verse};
use crate::storage::{self, detect_language};
use crate::text_fit::{bold_arial_candidates, fit_font_size, line_height_em};
use crate::theme::{hex_to_rgb, resolve_theme, Theme};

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
    audio: Option<(u32, usize, bool)>, // (shape id of the audio object, number of slides it plays across, loop)
    video: Option<(u32, bool)>, // (shape id of the video object, loop): plays by itself when the slide appears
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

    /// Rounded translucent band shape (fill alpha + thin border alpha in 1/1000ths of a percent, e.g. 10000 = 10%).
    fn focus_band_rect(
        &mut self,
        (x, y, cx, cy): (i64, i64, i64, i64),
        color: &str,
        fill_alpha: u32,
        border_alpha: u32,
    ) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        self.shapes.push_str(&format!(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="Focus Band {n}"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="roundRect"><a:avLst><a:gd name="adj" fmla="val 12000"/></a:avLst></a:prstGeom><a:solidFill><a:srgbClr val="{c}"><a:alpha val="{fill_alpha}"/></a:srgbClr></a:solidFill><a:ln w="12700"><a:solidFill><a:srgbClr val="{c}"><a:alpha val="{border_alpha}"/></a:srgbClr></a:solidFill></a:ln></p:spPr></p:sp>"#,
            id = id,
            n = id - 1,
            c = hex(color),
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

    /// Embedded PNG picture placed at exact EMU coordinates `(x, y, cx, cy)`.
    fn pic(&mut self, media_name: &str, x: i64, y: i64, cx: i64, cy: i64) -> u32 {
        let rid = self.rel(RT_IMAGE, &format!("../media/{}", media_name));
        let id = self.next_id;
        self.next_id += 1;
        self.shapes.push_str(&format!(
            r#"<p:pic><p:nvPicPr><p:cNvPr id="{id}" name="Picture {n}"/><p:cNvPicPr><a:picLocks noChangeAspect="1"/></p:cNvPicPr><p:nvPr/></p:nvPicPr><p:blipFill><a:blip r:embed="{rid}"/><a:stretch><a:fillRect/></a:stretch></p:blipFill><p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr></p:pic>"#,
            id = id,
            n = id - 1,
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
                (Some((shape, loop_media)), _) => video_timing(*shape, *loop_media),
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

/// Add the title slide's foreground shapes (accent bar + title/artist box) and return their shape ids.
fn add_title_content(
    s: &mut SlideXml,
    song: &Song,
    theme: &Theme,
    sizes: &Sizes,
) -> Result<Vec<u32>, String> {
    let bar = s.rect(
        inches(1.5),
        inches(1.8),
        inches(10.333),
        inches(0.08),
        &theme.title_color,
    );
    let mut paras = vec![paragraph(&Para {
        text: song_title(song),
        size_pt: sizes.title,
        bold: true,
        color: &theme.title_color,
        highlight: theme.text_bg_color.as_deref(),
        space_before_pt: None,
        line_spacing: None,
    })?];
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
    add_title_content(&mut s, song, theme, sizes)?;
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
/// Canvas resolution used to rasterize pixel-aligned base verses and per-word highlight overlays (144 px/in = 2 px/pt).
const RASTER_W: f64 = 1920.0;
const RASTER_H: f64 = 1080.0;
const PX_PER_IN: f64 = RASTER_H / 7.5; // 144.0

/// Bold Arial font loaded once for shaping and rasterizing pixel-aligned verse + per-word highlight PNGs.
struct BoldFont {
    data: &'static [u8],
    upem: f64,
    ascender: f64,
    descender: f64,
}

fn bold_font() -> Option<&'static BoldFont> {
    static FONT: OnceLock<Option<BoldFont>> = OnceLock::new();
    FONT.get_or_init(|| {
        for path in bold_arial_candidates() {
            if let Ok(bytes) = std::fs::read(&path) {
                let data: &'static [u8] = Box::leak(bytes.into_boxed_slice());
                if let Ok(face) = ttf_parser::Face::parse(data, 0) {
                    return Some(BoldFont {
                        data,
                        upem: face.units_per_em() as f64,
                        ascender: face.ascender() as f64,
                        descender: (-face.descender() as f64).max(0.0),
                    });
                }
            }
        }
        None
    })
    .as_ref()
}

struct GlyphSink<'a> {
    pb: &'a mut tiny_skia::PathBuilder,
    x: f32,
    y: f32,
    scale: f32,
}

impl ttf_parser::OutlineBuilder for GlyphSink<'_> {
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

/// One cropped RGBA PNG positioned on the 1920x1080 slide canvas.
struct RasterImage {
    left: i64,
    top: i64,
    w: usize,
    h: usize,
    png: Vec<u8>,
}

impl RasterImage {
    fn emu_rect(&self) -> (i64, i64, i64, i64) {
        let sx = SLIDE_WIDTH as f64 / RASTER_W;
        let sy = SLIDE_HEIGHT as f64 / RASTER_H;
        let x = (self.left as f64 * sx).round() as i64;
        let y = (self.top as f64 * sy).round() as i64;
        let r = ((self.left + self.w as i64) as f64 * sx).round() as i64;
        let b = ((self.top + self.h as i64) as f64 * sy).round() as i64;
        (x, y, (r - x).max(1), (b - y).max(1))
    }
}

/// Encode straight-alpha RGBA pixels as a fast PNG.
fn encode_rgba_png(rgba: &[u8], w: usize, h: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, w as u32, h as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        encoder.set_filter(png::Filter::Sub);
        let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
        writer.write_image_data(rgba).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

/// Rasterize a single-color vector path into a tightly cropped transparent RGBA PNG.
fn rasterize_path(
    path: &tiny_skia::Path,
    rgb: (u8, u8, u8),
) -> Result<Option<RasterImage>, String> {
    let b = path.bounds();
    let left = (b.left() as f64).floor() as i64 - 1;
    let top = (b.top() as f64).floor() as i64 - 1;
    let right = (b.right() as f64).ceil() as i64 + 1;
    let bottom = (b.bottom() as f64).ceil() as i64 + 1;
    let (w, h) = (
        (right - left).max(1) as usize,
        (bottom - top).max(1) as usize,
    );
    let Some(mut mask) = tiny_skia::Mask::new(w as u32, h as u32) else {
        return Ok(None);
    };
    let transform = tiny_skia::Transform::from_translate(-left as f32, -top as f32);
    mask.fill_path(path, tiny_skia::FillRule::Winding, true, transform);
    let mut rgba = vec![0u8; w * h * 4];
    for (px, &a) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(mask.data()) {
        if a != 0 {
            px[0] = rgb.0;
            px[1] = rgb.1;
            px[2] = rgb.2;
            px[3] = a;
        }
    }
    Ok(Some(RasterImage {
        left,
        top,
        w,
        h,
        png: encode_rgba_png(&rgba, w, h)?,
    }))
}

/// Rasterize the base verse/line text (and optional rounded background pills) into one transparent RGBA PNG.
fn rasterize_base_verse(
    text_path: &tiny_skia::Path,
    text_rgb: (u8, u8, u8),
    bg_path: Option<(&tiny_skia::Path, (u8, u8, u8))>,
) -> Result<Option<RasterImage>, String> {
    rasterize_base_verse_alpha(text_path, text_rgb, bg_path, 1.0)
}

/// Rasterize text (and optional background pills) into a transparent RGBA PNG scaled by `alpha_scale` in `(0..=1]`.
fn rasterize_base_verse_alpha(
    text_path: &tiny_skia::Path,
    text_rgb: (u8, u8, u8),
    bg_path: Option<(&tiny_skia::Path, (u8, u8, u8))>,
    alpha_scale: f32,
) -> Result<Option<RasterImage>, String> {
    let scale_a = |a: f32| (a * alpha_scale * 255.0).round().clamp(0.0, 255.0) as u8;
    let Some((bg, bg_rgb)) = bg_path else {
        if (alpha_scale - 1.0).abs() < 1e-4 {
            return rasterize_path(text_path, text_rgb);
        }
        let b = text_path.bounds();
        let left = (b.left() as f64).floor() as i64 - 1;
        let top = (b.top() as f64).floor() as i64 - 1;
        let right = (b.right() as f64).ceil() as i64 + 1;
        let bottom = (b.bottom() as f64).ceil() as i64 + 1;
        let (w, h) = (
            (right - left).max(1) as usize,
            (bottom - top).max(1) as usize,
        );
        let Some(mut mask) = tiny_skia::Mask::new(w as u32, h as u32) else {
            return Ok(None);
        };
        let transform = tiny_skia::Transform::from_translate(-left as f32, -top as f32);
        mask.fill_path(text_path, tiny_skia::FillRule::Winding, true, transform);
        let mut rgba = vec![0u8; w * h * 4];
        for (px, &a) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(mask.data()) {
            if a != 0 {
                px[0] = text_rgb.0;
                px[1] = text_rgb.1;
                px[2] = text_rgb.2;
                px[3] = scale_a(a as f32 / 255.0);
            }
        }
        return Ok(Some(RasterImage {
            left,
            top,
            w,
            h,
            png: encode_rgba_png(&rgba, w, h)?,
        }));
    };
    let tb = text_path.bounds();
    let bb = bg.bounds();
    let left = (tb.left().min(bb.left()) as f64).floor() as i64 - 1;
    let top = (tb.top().min(bb.top()) as f64).floor() as i64 - 1;
    let right = (tb.right().max(bb.right()) as f64).ceil() as i64 + 1;
    let bottom = (tb.bottom().max(bb.bottom()) as f64).ceil() as i64 + 1;
    let (w, h) = (
        (right - left).max(1) as usize,
        (bottom - top).max(1) as usize,
    );
    let transform = tiny_skia::Transform::from_translate(-left as f32, -top as f32);

    let Some(mut bg_mask) = tiny_skia::Mask::new(w as u32, h as u32) else {
        return Ok(None);
    };
    bg_mask.fill_path(bg, tiny_skia::FillRule::Winding, true, transform);
    let Some(mut tx_mask) = tiny_skia::Mask::new(w as u32, h as u32) else {
        return Ok(None);
    };
    tx_mask.fill_path(text_path, tiny_skia::FillRule::Winding, true, transform);

    let mut rgba = vec![0u8; w * h * 4];
    for (px, (&ba, &ta)) in rgba
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(bg_mask.data().iter().zip(tx_mask.data()))
    {
        if ba == 0 && ta == 0 {
            continue;
        }
        // Straight-alpha source-over: text over background pill
        let a_t = ta as f32 / 255.0;
        let a_b = ba as f32 / 255.0;
        let a_out = a_t + a_b * (1.0 - a_t);
        if a_out > 0.0 {
            let blend = |ct: u8, cb: u8| {
                ((ct as f32 * a_t + cb as f32 * a_b * (1.0 - a_t)) / a_out).round() as u8
            };
            px[0] = blend(text_rgb.0, bg_rgb.0);
            px[1] = blend(text_rgb.1, bg_rgb.1);
            px[2] = blend(text_rgb.2, bg_rgb.2);
            px[3] = scale_a(a_out);
        }
    }
    Ok(Some(RasterImage {
        left,
        top,
        w,
        h,
        png: encode_rgba_png(&rgba, w, h)?,
    }))
}

struct ShapedGlyph {
    glyph: u16,
    x: f64,
    dx: f64,
    dy: f64,
    cluster: usize,
}

fn shape_run(
    face: &rustybuzz::Face<'_>,
    slice: &str,
    byte_offset: usize,
    rtl: bool,
    pen: &mut f64,
    out_glyphs: &mut Vec<ShapedGlyph>,
) {
    if slice.is_empty() {
        return;
    }
    let mut buffer = rustybuzz::UnicodeBuffer::new();
    buffer.push_str(slice);
    buffer.set_direction(if rtl {
        rustybuzz::Direction::RightToLeft
    } else {
        rustybuzz::Direction::LeftToRight
    });
    let out = rustybuzz::shape(face, &[], buffer);
    for (info, pos) in out.glyph_infos().iter().zip(out.glyph_positions()) {
        out_glyphs.push(ShapedGlyph {
            glyph: info.glyph_id as u16,
            x: *pen,
            dx: pos.x_offset as f64,
            dy: pos.y_offset as f64,
            cluster: byte_offset + info.cluster as usize,
        });
        *pen += pos.x_advance as f64;
    }
}

/// Split an RTL line into alternating RTL and embedded ASCII-alphanumeric LTR runs so numbers/English words
/// (e.g. "שיר 2025 חדש") stay readable left-to-right while the line flows right-to-left.
fn split_rtl_runs(text: &str) -> Vec<(usize, usize, bool)> {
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
                } else if matches!(c, '\'' | '.' | ':' | '-')
                    && j + 1 < chars.len()
                    && chars[j + 1].1.is_ascii_alphanumeric()
                {
                    j += 1;
                } else {
                    break;
                }
            }
            let ltr_end = chars
                .get(last_alnum + 1)
                .map_or(text.len(), |&(idx, _)| idx);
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

fn shape_pptx_line(font: &BoldFont, text: &str, rtl: bool) -> (Vec<ShapedGlyph>, f64) {
    let face = rustybuzz::Face::from_slice(font.data, 0).expect("font parsed before");
    let mut glyphs = Vec::new();
    let mut pen = 0.0;
    if !rtl || !text.chars().any(|c| c.is_ascii_alphanumeric()) {
        shape_run(&face, text, 0, rtl, &mut pen, &mut glyphs);
        return (glyphs, pen);
    }
    for (start, end, run_rtl) in split_rtl_runs(text).into_iter().rev() {
        shape_run(
            &face,
            &text[start..end],
            start,
            run_rtl,
            &mut pen,
            &mut glyphs,
        );
    }
    (glyphs, pen)
}

/// One rasterized highlight word together with its clamped start/end timestamps (seconds) and sweep direction.
struct RasterWord {
    image: RasterImage,
    start_s: f64,
    end_s: f64,
    rtl: bool,
}

/// One rasterized line's highlight words (grouped so all words on a line share one audio bookmark).
struct RasterLine {
    words: Vec<RasterWord>,
}

/// Rasterized base image for a whole verse plus its pixel-aligned per-word highlight overlays.
struct RasterVerse {
    base: RasterImage,
    lines: Vec<RasterLine>,
}

/// Rasterize an animated verse into 1 base transparent PNG plus 1 tightly-cropped highlight PNG per timed word,
/// guaranteed to sit at 0.0 px alignment error with zero next-word bleed.
fn rasterize_animated_verse(
    timed_lines: &[TimedLine],
    size_pt: f64,
    text_color: &str,
    highlight_color: &str,
    text_bg_color: Option<&str>,
    min_time: f64,
    max_time: Option<f64>,
) -> Result<Option<RasterVerse>, String> {
    let Some(font) = bold_font() else {
        return Ok(None);
    };
    let face = ttf_parser::Face::parse(font.data, 0).map_err(|e| e.to_string())?;
    let font_px = size_pt * (PX_PER_IN / 72.0); // 2.0 px per pt on 1920x1080
    let scale = font_px / font.upem;
    let asc = font.ascender * scale;
    let desc = font.descender * scale;
    let line_h = size_pt * line_height_em() * (PX_PER_IN / 72.0);
    let step = line_h * VERSE_LINE_SPACING;
    let box_center_x = (VERSE_BOX.0 + VERSE_BOX.2 / 2.0) * PX_PER_IN;
    let box_top = VERSE_BOX.1 * PX_PER_IN;
    let box_h = VERSE_BOX.3 * PX_PER_IN;
    let total_h = step * timed_lines.len().saturating_sub(1) as f64 + (asc + desc);
    let first_baseline = box_top + (box_h - total_h) / 2.0 + asc;

    let mut base_pb = tiny_skia::PathBuilder::new();
    let mut bg_pb = text_bg_color.map(|_| tiny_skia::PathBuilder::new());
    let hi_rgb = hex_to_rgb(highlight_color);
    let mut out_lines = Vec::with_capacity(timed_lines.len());

    let clamp_t = |t: f64| {
        let t = t.max(min_time);
        max_time.map_or(t, |hi| t.min(hi))
    };

    for (i, tl) in timed_lines.iter().enumerate() {
        let rtl = detect_language(&tl.text) == "he";
        let (glyphs, width_units) = shape_pptx_line(font, &tl.text, rtl);
        let width_px = width_units * scale;
        let x0 = box_center_x - width_px / 2.0;
        let baseline = first_baseline + i as f64 * step;

        if let Some(pb) = bg_pb.as_mut() {
            if !tl.text.trim().is_empty() && width_px > 0.0 {
                let pad_x = line_h * 0.25;
                let pad_y = line_h * 0.04;
                let l = (x0 - pad_x) as f32;
                let t = (baseline - asc - pad_y) as f32;
                let r = (x0 + width_px + pad_x) as f32;
                let b = (baseline + desc + pad_y) as f32;
                if let Some(rect) = tiny_skia::Rect::from_ltrb(l, t, r, b) {
                    pb.push_rect(rect);
                }
            }
        }

        for g in &glyphs {
            let mut sink = GlyphSink {
                pb: &mut base_pb,
                x: (x0 + (g.x + g.dx) * scale) as f32,
                y: (baseline - g.dy * scale) as f32,
                scale: scale as f32,
            };
            face.outline_glyph(ttf_parser::GlyphId(g.glyph), &mut sink);
        }

        let mut words = Vec::with_capacity(tl.spans.len());
        for span in &tl.spans {
            let start_s = span.start.max(min_time);
            if max_time.is_some_and(|hi| start_s >= hi) {
                continue;
            }
            let end_s = clamp_t(span.end).max(start_s);
            let mut w_pb = tiny_skia::PathBuilder::new();
            for g in &glyphs {
                if g.cluster >= span.byte_start && g.cluster < span.byte_end {
                    let mut sink = GlyphSink {
                        pb: &mut w_pb,
                        x: (x0 + (g.x + g.dx) * scale) as f32,
                        y: (baseline - g.dy * scale) as f32,
                        scale: scale as f32,
                    };
                    face.outline_glyph(ttf_parser::GlyphId(g.glyph), &mut sink);
                }
            }
            if let Some(w_path) = w_pb.finish() {
                if let Some(image) = rasterize_path(&w_path, hi_rgb)? {
                    let word_text = &tl.text[span.byte_start..span.byte_end];
                    let word_rtl = if rtl {
                        detect_language(word_text) == "he"
                            || !word_text.chars().any(|c| c.is_ascii_alphanumeric())
                    } else {
                        false
                    };
                    words.push(RasterWord {
                        image,
                        start_s,
                        end_s,
                        rtl: word_rtl,
                    });
                }
            }
        }
        if !words.is_empty() {
            out_lines.push(RasterLine { words });
        }
    }

    let Some(base_path) = base_pb.finish() else {
        return Ok(None);
    };
    let bg_finished = bg_pb.and_then(|pb| pb.finish());
    let bg_arg = bg_finished.as_ref().zip(text_bg_color.map(hex_to_rgb));
    let Some(base) = rasterize_base_verse(&base_path, hex_to_rgb(text_color), bg_arg)? else {
        return Ok(None);
    };
    Ok(Some(RasterVerse {
        base,
        lines: out_lines,
    }))
}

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

/// One animation action triggered at a cue timestamp (plus an optional `delay_ms` offset within a line bookmark).
#[derive(Debug, Clone, PartialEq)]
enum SlideEffect {
    Show {
        spid: u32,
        grp_id: u32,
        delay_ms: i64,
    },
    Hide {
        spid: u32,
        grp_id: u32,
        delay_ms: i64,
    },
    /// Smooth Fade entrance (`presetID="10" presetClass="entr"`).
    FadeIn {
        spid: u32,
        grp_id: u32,
        delay_ms: i64,
        dur_ms: i64,
    },
    /// Smooth Fade exit (`presetID="10" presetClass="exit"`).
    FadeOut {
        spid: u32,
        grp_id: u32,
        delay_ms: i64,
        dur_ms: i64,
    },
    /// Smooth vertical motion path (`origin="layout"`, `M 0 y_from L 0 y_to `) in slide-height fractions.
    MoveY {
        spid: u32,
        grp_id: u32,
        delay_ms: i64,
        dur_ms: i64,
        y_from: f64,
        y_to: f64,
    },
    /// Tight per-word Wipe (`presetID="22" presetClass="entr"`) so only the active word fills and the next stays hidden.
    Wipe {
        spid: u32,
        grp_id: u32,
        delay_ms: i64,
        dur_ms: i64,
        rtl: bool,
    },
}

impl SlideEffect {
    fn delay_ms(&self) -> i64 {
        match *self {
            SlideEffect::Show { delay_ms, .. }
            | SlideEffect::Hide { delay_ms, .. }
            | SlideEffect::FadeIn { delay_ms, .. }
            | SlideEffect::FadeOut { delay_ms, .. }
            | SlideEffect::MoveY { delay_ms, .. }
            | SlideEffect::Wipe { delay_ms, .. } => delay_ms,
        }
    }
}

/// Simultaneous (or line-grouped) effects fired by one timestamp on the song's audio timeline.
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

/// Build one slide holding the entire timed song: the audio plays continuously from 0, audio bookmarks lock verse
/// swaps and line starts to the audio clock, and each timed word is its own tightly-cropped transparent PNG wiped
/// smoothly from start to end so the next word never colors early.
#[allow(clippy::too_many_arguments)]
fn bookmark_song_slide(
    song: &Song,
    theme: &Theme,
    sizes: &Sizes,
    bg: Option<&str>,
    plan: &SlidePlan,
    audio_name: &str,
    media: &mut Vec<Media>,
    img_seq: &mut usize,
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
    // (bookmark_time_ms, priority [0=Hide, 1=Show, 2=Word], effect)
    let mut raw_cues: Vec<(i64, u8, SlideEffect)> = Vec::new();

    let alloc_grp =
        |grp_counts: &mut HashMap<u32, u32>, builds: &mut Vec<(u32, u32)>, spid: u32| -> u32 {
            let g = *grp_counts.entry(spid).or_insert(0);
            *grp_counts.get_mut(&spid).unwrap() += 1;
            builds.push((spid, g));
            g
        };

    let mut push_png = |slide: &mut SlideXml, img: RasterImage| -> u32 {
        *img_seq += 1;
        let name = format!("karaoke{}.png", *img_seq);
        let (x, y, cx, cy) = img.emu_rect();
        let spid = slide.pic(&name, x, y, cx, cy);
        media.push(Media {
            name,
            content_type: Some("image/png"),
            data: img.png,
        });
        spid
    };

    let verses = &song.verses;
    let v0_ms = py::round_int((plan.verse_appears[0] * 1000.0).max(0.0));

    // When the audio begins during the intro, show the title shapes from t = 0 and hide them when Verse 1 appears.
    if plan.audio_on_title {
        for spid in add_title_content(&mut s, song, theme, sizes)? {
            let grp_id = alloc_grp(&mut grp_counts, &mut builds, spid);
            raw_cues.push((
                v0_ms,
                0,
                SlideEffect::Hide {
                    spid,
                    grp_id,
                    delay_ms: 0,
                },
            ));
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
                delay_ms: 0,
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
                    delay_ms: 0,
                },
            ));
        }

        // Animated verse: 1 base PNG + 1 tightly-cropped highlight PNG per timed word (1 audio bookmark per line)
        let raster = verse_timed_lines(verse)
            .map(|tl| {
                rasterize_animated_verse(
                    &tl,
                    sizes.verse,
                    &theme.text_color,
                    &highlight_color,
                    theme.text_bg_color.as_deref(),
                    appears_s,
                    next_appears_s,
                )
            })
            .transpose()?
            .flatten();

        if let Some(rv) = raster {
            let base_spid = push_png(&mut s, rv.base);
            verse_spids.push(base_spid);
            if !initially_visible {
                let grp_id = alloc_grp(&mut grp_counts, &mut builds, base_spid);
                raw_cues.push((
                    appears_ms,
                    1,
                    SlideEffect::Show {
                        spid: base_spid,
                        grp_id,
                        delay_ms: 0,
                    },
                ));
            }
            for line in rv.lines {
                let line_start_ms = py::round_int((line.words[0].start_s * 1000.0).max(0.0));
                for word in line.words {
                    let word_spid = push_png(&mut s, word.image);
                    verse_spids.push(word_spid);
                    let grp_id = alloc_grp(&mut grp_counts, &mut builds, word_spid);
                    let start_ms = py::round_int((word.start_s * 1000.0).max(0.0));
                    let end_ms = py::round_int((word.end_s * 1000.0).max(0.0)).max(start_ms);
                    let delay_ms = (start_ms - line_start_ms).max(0);
                    let dur_ms = end_ms - start_ms;
                    let eff = if dur_ms >= MIN_WIPE_MS {
                        SlideEffect::Wipe {
                            spid: word_spid,
                            grp_id,
                            delay_ms,
                            dur_ms,
                            rtl: word.rtl,
                        }
                    } else {
                        SlideEffect::Show {
                            spid: word_spid,
                            grp_id,
                            delay_ms,
                        }
                    };
                    raw_cues.push((line_start_ms, 2, eff));
                }
            }
        } else {
            // Untimed-word verse (or missing system font): plain native lyrics textbox
            let paras = verse_paragraphs(
                verse,
                sizes,
                &theme.text_color,
                theme.text_bg_color.as_deref(),
            )?;
            let box_spid = s.textbox(VERSE_BOX, &paras);
            verse_spids.push(box_spid);
            if !initially_visible {
                let grp_id = alloc_grp(&mut grp_counts, &mut builds, box_spid);
                raw_cues.push((
                    appears_ms,
                    1,
                    SlideEffect::Show {
                        spid: box_spid,
                        grp_id,
                        delay_ms: 0,
                    },
                ));
            }
        }

        if let Some(exit_ms) = next_appears_ms {
            for spid in verse_spids {
                let grp_id = alloc_grp(&mut grp_counts, &mut builds, spid);
                raw_cues.push((
                    exit_ms,
                    0,
                    SlideEffect::Hide {
                        spid,
                        grp_id,
                        delay_ms: 0,
                    },
                ));
            }
        }
    }

    // Merge simultaneous cues into one timestamped bucket (Hide -> Show -> Word wipes ordered by offset)
    raw_cues.sort_by_key(|(t, prio, eff)| (*t, *prio, eff.delay_ms()));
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

/// 1080p canvas geometry for Step-Up Scrolling Window PowerPoint slides (matches `video.rs` pixel-for-pixel).
/// Note: `SLIDE_HEIGHT (6,858,000 EMU) / 1080 = 6,350 EMU/px` (exact integer), so `165 px = 1,047,750 EMU` exactly!
const PPTX_SCROLL_FOCUS_Y: f64 = 470.0;
const PPTX_SCROLL_ROW_PITCH: f64 = 165.0;
const PPTX_SCROLL_ROW_DY: f64 = PPTX_SCROLL_ROW_PITCH / RASTER_H;
const PPTX_SCROLL_MAX_PT: f64 = 56.0;
const PPTX_SCROLL_UPCOMING_ALPHA: f32 = 0.78;
const PPTX_SCROLL_PAST_ALPHA: f32 = 0.38;

/// Rasterized PNG assets for one line of a scrolling PowerPoint slide.
struct RasterScrollLine {
    active_base: RasterImage,
    upcoming: Option<RasterImage>,
    past: Option<RasterImage>,
    words: Vec<RasterWord>,
}

/// Rasterize one scrolling line's active PNG (Lane 0), per-word highlight PNGs (Lane 0, 0.0 px aligned),
/// optional dimmed upcoming PNG (placed at its entry lane), and optional dimmed past/sung PNG (placed at Lane 0).
#[allow(clippy::too_many_arguments)]
fn rasterize_scroll_line(
    line: &ScrollLine,
    size_pt: f64,
    text_color: &str,
    highlight_color: &str,
    text_bg_color: Option<&str>,
    upcoming_lane: Option<i64>,
    need_past: bool,
    min_time: f64,
    max_time: Option<f64>,
) -> Result<Option<RasterScrollLine>, String> {
    let Some(font) = bold_font() else {
        return Ok(None);
    };
    let face = ttf_parser::Face::parse(font.data, 0).map_err(|e| e.to_string())?;
    let font_px = size_pt * (PX_PER_IN / 72.0); // 2.0 px per pt on 1920x1080
    let scale = font_px / font.upem;
    let asc = font.ascender * scale;
    let desc = font.descender * scale;
    let line_h = size_pt * line_height_em() * (PX_PER_IN / 72.0);
    let box_center_x = (VERSE_BOX.0 + VERSE_BOX.2 / 2.0) * PX_PER_IN;

    let rtl = detect_language(&line.text) == "he";
    let (glyphs, width_units) = shape_pptx_line(font, &line.text, rtl);
    let width_px = width_units * scale;
    let x0 = box_center_x - width_px / 2.0;

    let build_paths_at_cy = |cy: f64| -> (Option<tiny_skia::Path>, Option<tiny_skia::Path>) {
        let baseline = cy + (asc - desc) / 2.0;
        let mut text_pb = tiny_skia::PathBuilder::new();
        for g in &glyphs {
            let mut sink = GlyphSink {
                pb: &mut text_pb,
                x: (x0 + (g.x + g.dx) * scale) as f32,
                y: (baseline - g.dy * scale) as f32,
                scale: scale as f32,
            };
            face.outline_glyph(ttf_parser::GlyphId(g.glyph), &mut sink);
        }
        let bg_path = text_bg_color.and_then(|_| {
            if line.text.trim().is_empty() || width_px <= 0.0 {
                return None;
            }
            let pad_x = line_h * 0.25;
            let pad_y = line_h * 0.04;
            let rect = tiny_skia::Rect::from_ltrb(
                (x0 - pad_x) as f32,
                (baseline - asc - pad_y) as f32,
                (x0 + width_px + pad_x) as f32,
                (baseline + desc + pad_y) as f32,
            )?;
            let mut pb = tiny_skia::PathBuilder::new();
            pb.push_rect(rect);
            pb.finish()
        });
        (text_pb.finish(), bg_path)
    };

    let text_rgb = hex_to_rgb(text_color);
    let hi_rgb = hex_to_rgb(highlight_color);
    let bg_rgb = text_bg_color.map(hex_to_rgb);

    let (Some(active_path), active_bg) = build_paths_at_cy(PPTX_SCROLL_FOCUS_Y) else {
        return Ok(None);
    };
    let active_bg_arg = active_bg.as_ref().zip(bg_rgb);
    let Some(active_base) = rasterize_base_verse_alpha(&active_path, text_rgb, active_bg_arg, 1.0)?
    else {
        return Ok(None);
    };

    let past = if need_past {
        rasterize_base_verse_alpha(&active_path, hi_rgb, active_bg_arg, PPTX_SCROLL_PAST_ALPHA)?
    } else {
        None
    };

    let upcoming = if let Some(lane) = upcoming_lane {
        let up_cy = PPTX_SCROLL_FOCUS_Y + lane as f64 * PPTX_SCROLL_ROW_PITCH;
        let (up_path, up_bg) = build_paths_at_cy(up_cy);
        match up_path {
            Some(p) => rasterize_base_verse_alpha(
                &p,
                text_rgb,
                up_bg.as_ref().zip(bg_rgb),
                PPTX_SCROLL_UPCOMING_ALPHA,
            )?,
            None => None,
        }
    } else {
        None
    };

    let active_baseline = PPTX_SCROLL_FOCUS_Y + (asc - desc) / 2.0;
    let clamp_t = |t: f64| {
        let t = t.max(min_time);
        max_time.map_or(t, |hi| t.min(hi))
    };
    let mut words = Vec::with_capacity(line.spans.len());
    for span in &line.spans {
        let start_s = span.start.max(min_time);
        if max_time.is_some_and(|hi| start_s >= hi) {
            continue;
        }
        let end_s = clamp_t(span.end).max(start_s);
        let mut w_pb = tiny_skia::PathBuilder::new();
        for g in &glyphs {
            if g.cluster >= span.byte_start && g.cluster < span.byte_end {
                let mut sink = GlyphSink {
                    pb: &mut w_pb,
                    x: (x0 + (g.x + g.dx) * scale) as f32,
                    y: (active_baseline - g.dy * scale) as f32,
                    scale: scale as f32,
                };
                face.outline_glyph(ttf_parser::GlyphId(g.glyph), &mut sink);
            }
        }
        if let Some(w_path) = w_pb.finish() {
            if let Some(image) = rasterize_path(&w_path, hi_rgb)? {
                let word_text = &line.text[span.byte_start..span.byte_end];
                let word_rtl = if rtl {
                    detect_language(word_text) == "he"
                        || !word_text.chars().any(|c| c.is_ascii_alphanumeric())
                } else {
                    false
                };
                words.push(RasterWord {
                    image,
                    start_s,
                    end_s,
                    rtl: word_rtl,
                });
            }
        }
    }

    Ok(Some(RasterScrollLine {
        active_base,
        upcoming,
        past,
        words,
    }))
}

/// Build one bookmark-driven slide for a song in Step-Up Scrolling Window mode:
/// lines glide smoothly upward (`<p:animMotion origin="layout">` with ease-in-out) between singing lines,
/// while the active line stays completely stationary at Lane 0 for crisp 0.0 px per-word highlight wipes.
#[allow(clippy::too_many_arguments)]
fn bookmark_scroll_song_slide(
    song: &Song,
    theme: &Theme,
    sizes: &Sizes,
    bg: Option<&str>,
    plan: &SlidePlan,
    scroll_plan: &scroll::ScrollPlan,
    audio_name: &str,
    media: &mut Vec<Media>,
    img_seq: &mut usize,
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
    let mut raw_cues: Vec<(i64, u8, SlideEffect)> = Vec::new();

    let alloc_grp =
        |grp_counts: &mut HashMap<u32, u32>, builds: &mut Vec<(u32, u32)>, spid: u32| -> u32 {
            let g = *grp_counts.entry(spid).or_insert(0);
            *grp_counts.get_mut(&spid).unwrap() += 1;
            builds.push((spid, g));
            g
        };

    let mut push_png = |slide: &mut SlideXml, img: RasterImage| -> u32 {
        *img_seq += 1;
        let name = format!("karaoke{}.png", *img_seq);
        let (x, y, cx, cy) = img.emu_rect();
        let spid = slide.pic(&name, x, y, cx, cy);
        media.push(Media {
            name,
            content_type: Some("image/png"),
            data: img.png,
        });
        spid
    };

    let v0_s = plan.verse_appears[0];
    let v0_ms = py::round_int((v0_s * 1000.0).max(0.0));
    let initially_visible = !plan.audio_on_title;

    if plan.audio_on_title {
        for spid in add_title_content(&mut s, song, theme, sizes)? {
            let grp_id = alloc_grp(&mut grp_counts, &mut builds, spid);
            raw_cues.push((
                v0_ms,
                0,
                SlideEffect::Hide {
                    spid,
                    grp_id,
                    delay_ms: 0,
                },
            ));
        }
    }

    // Header divider + subtle translucent focus band behind Lane 0
    let divider_spid = s.rect(
        inches(1.0),
        inches(1.3),
        inches(11.333),
        inches(0.02),
        &theme.title_color,
    );
    let sx = SLIDE_WIDTH as f64 / RASTER_W;
    let sy = SLIDE_HEIGHT as f64 / RASTER_H;
    let band_spid = s.focus_band_rect(
        (
            (120.0 * sx).round() as i64,
            ((PPTX_SCROLL_FOCUS_Y - 72.0) * sy).round() as i64,
            (1680.0 * sx).round() as i64,
            (144.0 * sy).round() as i64,
        ),
        &theme.title_color,
        10_000,
        22_000,
    );
    if !initially_visible {
        for spid in [divider_spid, band_spid] {
            let grp_id = alloc_grp(&mut grp_counts, &mut builds, spid);
            raw_cues.push((
                v0_ms,
                1,
                SlideEffect::Show {
                    spid,
                    grp_id,
                    delay_ms: 0,
                },
            ));
        }
    }

    // Verse headers ("Song Title • Verse X of Y"), swapped whenever the active line enters a new verse
    let mut timed_verses: Vec<&Verse> = song.verses.iter().filter(|v| v.is_timed()).collect();
    timed_verses.sort_by(|a, b| {
        a.start()
            .partial_cmp(&b.start())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut header_spids: Vec<u32> = Vec::with_capacity(timed_verses.len());
    for (vi, verse) in timed_verses.iter().enumerate() {
        let header = header_text(song, verse, vi + 1, timed_verses.len());
        let header_p = paragraph(&Para {
            text: &header,
            size_pt: sizes.header,
            bold: true,
            color: &theme.title_color,
            highlight: theme.text_bg_color.as_deref(),
            space_before_pt: None,
            line_spacing: None,
        })?;
        let spid = s.textbox(HEADER_BOX, &[header_p]);
        header_spids.push(spid);
    }
    if let Some(&first_hdr) = header_spids.first() {
        if !initially_visible {
            let grp_id = alloc_grp(&mut grp_counts, &mut builds, first_hdr);
            raw_cues.push((
                v0_ms,
                1,
                SlideEffect::Show {
                    spid: first_hdr,
                    grp_id,
                    delay_ms: 0,
                },
            ));
        }
    }

    // Uniform single-line font size fitting every line cleanly inside VERSE_BOX width and 1-row pitch
    let line_blocks: Vec<Vec<String>> = scroll_plan
        .lines
        .iter()
        .map(|l| vec![l.text.clone()])
        .collect();
    let scroll_pt = MIN_VERSE_PT.max(fit_pt(
        &line_blocks,
        VERSE_BOX.2,
        (PPTX_SCROLL_ROW_PITCH * 0.72) / PX_PER_IN,
        1.0,
        PPTX_SCROLL_MAX_PT,
    ));

    let n = scroll_plan.lines.len();
    let highlight_color = crate::theme::highlight_color(song, &theme.text_color);

    // Precompute step transition timestamps (ms), clamped so every step lands cleanly before next line's first word
    let step_ms: Vec<(i64, i64)> = scroll_plan
        .steps
        .iter()
        .map(|st| {
            let start_ms = py::round_int((st.slide_start * 1000.0).max(0.0)).max(v0_ms);
            let next_line_ms =
                py::round_int((scroll_plan.lines[st.from_index + 1].start * 1000.0).max(0.0));
            let raw_dur = py::round_int((st.slide_dur * 1000.0).max(0.0));
            let dur_ms = if next_line_ms > start_ms {
                raw_dur.min(next_line_ms - start_ms)
            } else {
                0
            };
            (start_ms, dur_ms)
        })
        .collect();

    // Rasterize all lines up front so we can emit shapes in clean Z-order (upcoming/past below active + word wipes)
    let mut raster_lines: Vec<Option<RasterScrollLine>> = Vec::with_capacity(n);
    for (k, line) in scroll_plan.lines.iter().enumerate() {
        let upcoming_lane = match k {
            0 => None,
            1 => Some(1),
            _ => Some(2),
        };
        let need_past = k + 1 < n;
        let min_t = if k == 0 {
            v0_s
        } else {
            scroll_plan.steps[k - 1].slide_end().max(v0_s)
        };
        let max_t = scroll_plan.steps.get(k).map(|st| st.slide_start);
        raster_lines.push(rasterize_scroll_line(
            line,
            scroll_pt,
            &theme.text_color,
            &highlight_color,
            theme.text_bg_color.as_deref(),
            upcoming_lane,
            need_past,
            min_t,
            max_t,
        )?);
    }

    // Place shapes in Z-order: (1) upcoming & past PNGs, (2) active base PNG + per-word highlight PNGs
    struct LineShapeIds {
        upcoming: Option<u32>,
        past: Option<u32>,
        active_base: u32,
        words: Vec<(u32, f64, f64, bool)>,
    }
    let mut up_spids: Vec<Option<u32>> = vec![None; n];
    let mut past_spids: Vec<Option<u32>> = vec![None; n];
    for (k, rl) in raster_lines.iter_mut().enumerate() {
        if let Some(rl) = rl {
            if let Some(img) = rl.upcoming.take() {
                up_spids[k] = Some(push_png(&mut s, img));
            }
            if let Some(img) = rl.past.take() {
                past_spids[k] = Some(push_png(&mut s, img));
            }
        }
    }
    let mut line_shapes: Vec<Option<LineShapeIds>> = Vec::with_capacity(n);
    for (k, rl) in raster_lines.into_iter().enumerate() {
        if let Some(rl) = rl {
            let active_base = push_png(&mut s, rl.active_base);
            let mut words = Vec::with_capacity(rl.words.len());
            for w in rl.words {
                let spid = push_png(&mut s, w.image);
                words.push((spid, w.start_s, w.end_s, w.rtl));
            }
            line_shapes.push(Some(LineShapeIds {
                upcoming: up_spids[k],
                past: past_spids[k],
                active_base,
                words,
            }));
        } else {
            line_shapes.push(None);
        }
    }

    // Schedule header swaps at verse boundaries
    for k in 1..n {
        let prev_v = scroll_plan.lines[k - 1].verse_index;
        let cur_v = scroll_plan.lines[k].verse_index;
        if cur_v != prev_v {
            let (step_t, _) = step_ms[k - 1];
            if let Some(&prev_hdr) = header_spids.get(prev_v) {
                let grp_id = alloc_grp(&mut grp_counts, &mut builds, prev_hdr);
                raw_cues.push((
                    step_t,
                    0,
                    SlideEffect::Hide {
                        spid: prev_hdr,
                        grp_id,
                        delay_ms: 0,
                    },
                ));
            }
            if let Some(&cur_hdr) = header_spids.get(cur_v) {
                let grp_id = alloc_grp(&mut grp_counts, &mut builds, cur_hdr);
                raw_cues.push((
                    step_t,
                    1,
                    SlideEffect::Show {
                        spid: cur_hdr,
                        grp_id,
                        delay_ms: 0,
                    },
                ));
            }
        }
    }

    // Schedule every line's full Step-Up lifecycle:
    //   Lane +2 enter -> Lane +1 glide -> Lane 0 handoff -> stationary word wipes -> Lane -1 past glide -> fade out
    for (k, shapes) in line_shapes.iter().enumerate() {
        let Some(sh) = shapes else {
            continue;
        };

        // 1. Entry & upcoming glides
        if k == 0 {
            if !initially_visible {
                let grp_id = alloc_grp(&mut grp_counts, &mut builds, sh.active_base);
                raw_cues.push((
                    v0_ms,
                    1,
                    SlideEffect::Show {
                        spid: sh.active_base,
                        grp_id,
                        delay_ms: 0,
                    },
                ));
            }
        } else if let Some(up_spid) = sh.upcoming {
            if k <= 2 {
                // Lines 1 & 2 are present right when the lyrics window opens (at Lane +1 and Lane +2)
                if !initially_visible {
                    let grp_id = alloc_grp(&mut grp_counts, &mut builds, up_spid);
                    raw_cues.push((
                        v0_ms,
                        1,
                        SlideEffect::Show {
                            spid: up_spid,
                            grp_id,
                            delay_ms: 0,
                        },
                    ));
                }
            } else {
                // Lines k >= 3 enter Lane +2 at step (k - 3), gliding up smoothly from Lane +3 while fading in
                let (enter_t, enter_dur) = step_ms[k - 3];
                if enter_dur >= MIN_WIPE_MS {
                    let g_fade = alloc_grp(&mut grp_counts, &mut builds, up_spid);
                    raw_cues.push((
                        enter_t,
                        1,
                        SlideEffect::FadeIn {
                            spid: up_spid,
                            grp_id: g_fade,
                            delay_ms: 0,
                            dur_ms: enter_dur,
                        },
                    ));
                    let g_move = alloc_grp(&mut grp_counts, &mut builds, up_spid);
                    raw_cues.push((
                        enter_t,
                        1,
                        SlideEffect::MoveY {
                            spid: up_spid,
                            grp_id: g_move,
                            delay_ms: 0,
                            dur_ms: enter_dur,
                            y_from: PPTX_SCROLL_ROW_DY,
                            y_to: 0.0,
                        },
                    ));
                } else {
                    let g_show = alloc_grp(&mut grp_counts, &mut builds, up_spid);
                    raw_cues.push((
                        enter_t,
                        1,
                        SlideEffect::Show {
                            spid: up_spid,
                            grp_id: g_show,
                            delay_ms: 0,
                        },
                    ));
                }
            }

            // Lane +2 -> Lane +1 (at step k - 2, for k >= 2)
            if k >= 2 {
                let (step_t, dur_ms) = step_ms[k - 2];
                let g_move = alloc_grp(&mut grp_counts, &mut builds, up_spid);
                raw_cues.push((
                    step_t,
                    1,
                    SlideEffect::MoveY {
                        spid: up_spid,
                        grp_id: g_move,
                        delay_ms: 0,
                        dur_ms: dur_ms.max(1),
                        y_from: 0.0,
                        y_to: -PPTX_SCROLL_ROW_DY,
                    },
                ));
            }

            // Lane +1 -> Lane 0 (at step k - 1), then seamless handoff to stationary active_base PNG
            let (arrive_t, arrive_dur) = step_ms[k - 1];
            let (y_from, y_to) = if k == 1 {
                (0.0, -PPTX_SCROLL_ROW_DY)
            } else {
                (-PPTX_SCROLL_ROW_DY, -2.0 * PPTX_SCROLL_ROW_DY)
            };
            if arrive_dur >= MIN_WIPE_MS {
                let g_move = alloc_grp(&mut grp_counts, &mut builds, up_spid);
                raw_cues.push((
                    arrive_t,
                    1,
                    SlideEffect::MoveY {
                        spid: up_spid,
                        grp_id: g_move,
                        delay_ms: 0,
                        dur_ms: arrive_dur,
                        y_from,
                        y_to,
                    },
                ));
            }
            let g_hide = alloc_grp(&mut grp_counts, &mut builds, up_spid);
            raw_cues.push((
                arrive_t,
                0,
                SlideEffect::Hide {
                    spid: up_spid,
                    grp_id: g_hide,
                    delay_ms: arrive_dur,
                },
            ));
            let g_show = alloc_grp(&mut grp_counts, &mut builds, sh.active_base);
            raw_cues.push((
                arrive_t,
                1,
                SlideEffect::Show {
                    spid: sh.active_base,
                    grp_id: g_show,
                    delay_ms: arrive_dur,
                },
            ));
        }

        // 2. Stationary per-word highlight wipes at Lane 0 (1 bookmark per line start)
        if !sh.words.is_empty() {
            let line_start_ms = py::round_int((sh.words[0].1 * 1000.0).max(0.0));
            for &(word_spid, start_s, end_s, rtl) in &sh.words {
                let grp_id = alloc_grp(&mut grp_counts, &mut builds, word_spid);
                let start_ms = py::round_int((start_s * 1000.0).max(0.0));
                let end_ms = py::round_int((end_s * 1000.0).max(0.0)).max(start_ms);
                let delay_ms = (start_ms - line_start_ms).max(0);
                let dur_ms = end_ms - start_ms;
                let eff = if dur_ms >= MIN_WIPE_MS {
                    SlideEffect::Wipe {
                        spid: word_spid,
                        grp_id,
                        delay_ms,
                        dur_ms,
                        rtl,
                    }
                } else {
                    SlideEffect::Show {
                        spid: word_spid,
                        grp_id,
                        delay_ms,
                    }
                };
                raw_cues.push((line_start_ms, 2, eff));
            }
        }

        // 3. Exit Lane 0 -> Lane -1 (at step k) and fade out Lane -1 -> Lane -2 (at step k + 1)
        if k + 1 < n {
            let (leave_t, leave_dur) = step_ms[k];
            let g_hide_base = alloc_grp(&mut grp_counts, &mut builds, sh.active_base);
            raw_cues.push((
                leave_t,
                0,
                SlideEffect::Hide {
                    spid: sh.active_base,
                    grp_id: g_hide_base,
                    delay_ms: 0,
                },
            ));
            for &(word_spid, _, _, _) in &sh.words {
                let g_hide_w = alloc_grp(&mut grp_counts, &mut builds, word_spid);
                raw_cues.push((
                    leave_t,
                    0,
                    SlideEffect::Hide {
                        spid: word_spid,
                        grp_id: g_hide_w,
                        delay_ms: 0,
                    },
                ));
            }
            if let Some(past_spid) = sh.past {
                let g_show_p = alloc_grp(&mut grp_counts, &mut builds, past_spid);
                raw_cues.push((
                    leave_t,
                    1,
                    SlideEffect::Show {
                        spid: past_spid,
                        grp_id: g_show_p,
                        delay_ms: 0,
                    },
                ));
                let g_move_p = alloc_grp(&mut grp_counts, &mut builds, past_spid);
                raw_cues.push((
                    leave_t,
                    1,
                    SlideEffect::MoveY {
                        spid: past_spid,
                        grp_id: g_move_p,
                        delay_ms: 0,
                        dur_ms: leave_dur.max(1),
                        y_from: 0.0,
                        y_to: -PPTX_SCROLL_ROW_DY,
                    },
                ));

                if k + 2 < n {
                    let (exit_t, exit_dur) = step_ms[k + 1];
                    if exit_dur >= MIN_WIPE_MS {
                        let g_move2 = alloc_grp(&mut grp_counts, &mut builds, past_spid);
                        raw_cues.push((
                            exit_t,
                            1,
                            SlideEffect::MoveY {
                                spid: past_spid,
                                grp_id: g_move2,
                                delay_ms: 0,
                                dur_ms: exit_dur,
                                y_from: -PPTX_SCROLL_ROW_DY,
                                y_to: -2.0 * PPTX_SCROLL_ROW_DY,
                            },
                        ));
                        let g_fade_out = alloc_grp(&mut grp_counts, &mut builds, past_spid);
                        raw_cues.push((
                            exit_t,
                            0,
                            SlideEffect::FadeOut {
                                spid: past_spid,
                                grp_id: g_fade_out,
                                delay_ms: 0,
                                dur_ms: exit_dur,
                            },
                        ));
                    } else {
                        let g_hide_p = alloc_grp(&mut grp_counts, &mut builds, past_spid);
                        raw_cues.push((
                            exit_t,
                            0,
                            SlideEffect::Hide {
                                spid: past_spid,
                                grp_id: g_hide_p,
                                delay_ms: 0,
                            },
                        ));
                    }
                }
            }
        }
    }

    // Merge simultaneous cues into timestamped audio-bookmark buckets (chronological delay order first so
    // delay=0 exits/glides always precede delay=arrive_dur handoffs, and idx=0 clickEffect always has delay=0).
    raw_cues.sort_by_key(|(t, prio, eff)| (*t, eff.delay_ms(), *prio));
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
    base_delay: i64,
    next: &mut impl FnMut() -> u32,
) -> String {
    let delay = base_delay + eff.delay_ms();
    match eff {
        SlideEffect::Show { spid, grp_id, .. } => format!(
            r#"<p:par><p:cTn id="{a}" presetID="1" presetClass="entr" presetSubtype="0" fill="hold" grpId="{grp_id}" nodeType="{node_type}"><p:stCondLst><p:cond delay="{delay}"/></p:stCondLst><p:childTnLst><p:set><p:cBhvr><p:cTn id="{b}" dur="1" fill="hold"><p:stCondLst><p:cond delay="0"/></p:stCondLst></p:cTn><p:tgtEl><p:spTgt spid="{spid}"/></p:tgtEl><p:attrNameLst><p:attrName>style.visibility</p:attrName></p:attrNameLst></p:cBhvr><p:to><p:strVal val="visible"/></p:to></p:set></p:childTnLst></p:cTn></p:par>"#,
            a = next(),
            b = next(),
        ),
        SlideEffect::Hide { spid, grp_id, .. } => format!(
            r#"<p:par><p:cTn id="{a}" presetID="1" presetClass="exit" presetSubtype="0" fill="hold" grpId="{grp_id}" nodeType="{node_type}"><p:stCondLst><p:cond delay="{delay}"/></p:stCondLst><p:childTnLst><p:set><p:cBhvr><p:cTn id="{b}" dur="1" fill="hold"><p:stCondLst><p:cond delay="0"/></p:stCondLst></p:cTn><p:tgtEl><p:spTgt spid="{spid}"/></p:tgtEl><p:attrNameLst><p:attrName>style.visibility</p:attrName></p:attrNameLst></p:cBhvr><p:to><p:strVal val="hidden"/></p:to></p:set></p:childTnLst></p:cTn></p:par>"#,
            a = next(),
            b = next(),
        ),
        SlideEffect::FadeIn {
            spid,
            grp_id,
            dur_ms,
            ..
        } => {
            let dur = (*dur_ms).max(1);
            format!(
                r#"<p:par><p:cTn id="{a}" presetID="10" presetClass="entr" presetSubtype="0" fill="hold" grpId="{grp_id}" nodeType="{node_type}"><p:stCondLst><p:cond delay="{delay}"/></p:stCondLst><p:childTnLst><p:set><p:cBhvr><p:cTn id="{b}" dur="1" fill="hold"><p:stCondLst><p:cond delay="0"/></p:stCondLst></p:cTn><p:tgtEl><p:spTgt spid="{spid}"/></p:tgtEl><p:attrNameLst><p:attrName>style.visibility</p:attrName></p:attrNameLst></p:cBhvr><p:to><p:strVal val="visible"/></p:to></p:set><p:animEffect transition="in" filter="fade"><p:cBhvr><p:cTn id="{c}" dur="{dur}"/><p:tgtEl><p:spTgt spid="{spid}"/></p:tgtEl></p:cBhvr></p:animEffect></p:childTnLst></p:cTn></p:par>"#,
                a = next(),
                b = next(),
                c = next(),
            )
        }
        SlideEffect::FadeOut {
            spid,
            grp_id,
            dur_ms,
            ..
        } => {
            let dur = (*dur_ms).max(1);
            format!(
                r#"<p:par><p:cTn id="{a}" presetID="10" presetClass="exit" presetSubtype="0" fill="hold" grpId="{grp_id}" nodeType="{node_type}"><p:stCondLst><p:cond delay="{delay}"/></p:stCondLst><p:childTnLst><p:animEffect transition="out" filter="fade"><p:cBhvr><p:cTn id="{b}" dur="{dur}"/><p:tgtEl><p:spTgt spid="{spid}"/></p:tgtEl></p:cBhvr></p:animEffect><p:set><p:cBhvr><p:cTn id="{c}" dur="1" fill="hold"><p:stCondLst><p:cond delay="{dur}"/></p:stCondLst></p:cTn><p:tgtEl><p:spTgt spid="{spid}"/></p:tgtEl><p:attrNameLst><p:attrName>style.visibility</p:attrName></p:attrNameLst></p:cBhvr><p:to><p:strVal val="hidden"/></p:to></p:set></p:childTnLst></p:cTn></p:par>"#,
                a = next(),
                b = next(),
                c = next(),
            )
        }
        SlideEffect::MoveY {
            spid,
            grp_id,
            dur_ms,
            y_from,
            y_to,
            ..
        } => {
            let dur = (*dur_ms).max(1);
            let ease = if dur >= MIN_WIPE_MS {
                r#" accel="50000" decel="50000""#
            } else {
                ""
            };
            let fmt_coord = |v: f64| {
                if v.abs() < 1e-9 {
                    "0".to_string()
                } else {
                    format!("{v:.5}")
                }
            };
            let yf = fmt_coord(*y_from);
            let yt = fmt_coord(*y_to);
            format!(
                r#"<p:par><p:cTn id="{a}" presetID="42" presetClass="path" presetSubtype="0"{ease} fill="hold" grpId="{grp_id}" nodeType="{node_type}"><p:stCondLst><p:cond delay="{delay}"/></p:stCondLst><p:childTnLst><p:animMotion origin="layout" path="M 0 {yf} L 0 {yt} E" pathEditMode="relative" ptsTypes=""><p:cBhvr><p:cTn id="{b}" dur="{dur}" fill="hold"/><p:tgtEl><p:spTgt spid="{spid}"/></p:tgtEl><p:attrNameLst><p:attrName>ppt_x</p:attrName><p:attrName>ppt_y</p:attrName></p:attrNameLst></p:cBhvr></p:animMotion></p:childTnLst></p:cTn></p:par>"#,
                a = next(),
                b = next(),
            )
        }
        SlideEffect::Wipe {
            spid,
            grp_id,
            dur_ms,
            rtl,
            ..
        } => {
            // In PowerPoint OOXML: wipe(left) sweeps left-to-right (LTR), wipe(right) sweeps right-to-left (Hebrew RTL)
            let (subtype, filter) = if *rtl {
                (2, "wipe(right)")
            } else {
                (8, "wipe(left)")
            };
            format!(
                r#"<p:par><p:cTn id="{a}" presetID="22" presetClass="entr" presetSubtype="{subtype}" fill="hold" grpId="{grp_id}" nodeType="{node_type}"><p:stCondLst><p:cond delay="{delay}"/></p:stCondLst><p:childTnLst><p:set><p:cBhvr><p:cTn id="{b}" dur="1" fill="hold"><p:stCondLst><p:cond delay="0"/></p:stCondLst></p:cTn><p:tgtEl><p:spTgt spid="{spid}"/></p:tgtEl><p:attrNameLst><p:attrName>style.visibility</p:attrName></p:attrNameLst></p:cBhvr><p:to><p:strVal val="visible"/></p:to></p:set><p:animEffect transition="in" filter="{filter}"><p:cBhvr><p:cTn id="{c}" dur="{dur_ms}"/><p:tgtEl><p:spTgt spid="{spid}"/></p:tgtEl></p:cBhvr></p:animEffect></p:childTnLst></p:cTn></p:par>"#,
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
fn slide_timing(audio: Option<(u32, usize, bool)>) -> Option<String> {
    let (shape, n, loop_media) = audio?;
    let repeat = if loop_media {
        r#" repeatCount="indefinite""#
    } else {
        ""
    };
    let effects = format!(
        r#"<p:par><p:cTn id="5" presetID="1" presetClass="mediacall" presetSubtype="0" fill="hold" nodeType="afterEffect"><p:stCondLst><p:cond delay="0"/></p:stCondLst><p:childTnLst><p:cmd type="call" cmd="playFrom(0.0)"><p:cBhvr><p:cTn id="6" dur="1" fill="hold"/><p:tgtEl><p:spTgt spid="{shape}"/></p:tgtEl></p:cBhvr></p:cmd></p:childTnLst></p:cTn></p:par>"#,
    );
    let media = format!(
        r#"<p:audio><p:cMediaNode vol="100000" numSld="{n}" showWhenStopped="0"><p:cTn id="7"{repeat} fill="hold" display="0"><p:stCondLst><p:cond delay="indefinite"/></p:stCondLst><p:endCondLst><p:cond evt="onStopAudio" delay="0"><p:tgtEl><p:sldTgt/></p:tgtEl></p:cond></p:endCondLst></p:cTn><p:tgtEl><p:spTgt spid="{shape}"/></p:tgtEl></p:cMediaNode></p:audio>"#,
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
/// Uses `dur="1"` on the `playFrom(0.0)` command so `mainSeq` completes immediately (the first Next/Space press
/// advances the slide instead of being swallowed), omits audio-only `showWhenStopped`/`onStopAudio` attributes from
/// `<p:video>`, and adds PowerPoint's native click-on-video `togglePause` interactive sequence.
fn video_timing(shape: u32, loop_media: bool) -> String {
    let repeat = if loop_media {
        r#" repeatCount="indefinite""#
    } else {
        ""
    };
    let effects = format!(
        r#"<p:par><p:cTn id="5" presetID="1" presetClass="mediacall" presetSubtype="0" fill="hold" nodeType="afterEffect"><p:stCondLst><p:cond delay="0"/></p:stCondLst><p:childTnLst><p:cmd type="call" cmd="playFrom(0.0)"><p:cBhvr><p:cTn id="6" dur="1" fill="hold"/><p:tgtEl><p:spTgt spid="{shape}"/></p:tgtEl></p:cBhvr></p:cmd></p:childTnLst></p:cTn></p:par>"#,
    );
    let media = format!(
        r#"<p:video><p:cMediaNode vol="100000"><p:cTn id="7"{repeat} fill="hold" display="0"><p:stCondLst><p:cond delay="indefinite"/></p:stCondLst></p:cTn><p:tgtEl><p:spTgt spid="{shape}"/></p:tgtEl></p:cMediaNode></p:video><p:seq concurrent="1" nextAc="seek"><p:cTn id="8" restart="whenNotActive" fill="hold" evtFilter="cancelBubble" nodeType="interactiveSeq"><p:stCondLst><p:cond evt="onClick" delay="0"><p:tgtEl><p:spTgt spid="{shape}"/></p:tgtEl></p:cond></p:stCondLst><p:endSync evt="end" delay="0"><p:rtn val="all"/></p:endSync><p:childTnLst><p:par><p:cTn id="9" fill="hold"><p:stCondLst><p:cond delay="0"/></p:stCondLst><p:childTnLst><p:par><p:cTn id="10" fill="hold"><p:stCondLst><p:cond delay="0"/></p:stCondLst><p:childTnLst><p:par><p:cTn id="11" presetID="2" presetClass="mediacall" presetSubtype="0" fill="hold" nodeType="clickEffect"><p:stCondLst><p:cond delay="0"/></p:stCondLst><p:childTnLst><p:cmd type="call" cmd="togglePause"><p:cBhvr><p:cTn id="12" dur="1" fill="hold"/><p:tgtEl><p:spTgt spid="{shape}"/></p:tgtEl></p:cBhvr></p:cmd></p:childTnLst></p:cTn></p:par></p:childTnLst></p:cTn></p:par></p:childTnLst></p:cTn></p:par></p:childTnLst></p:cTn><p:nextCondLst><p:cond evt="onClick" delay="0"><p:tgtEl><p:spTgt spid="{shape}"/></p:tgtEl></p:cond></p:nextCondLst></p:seq>"#,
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
    embed_audio_opts(slide, audio_name, across_slides, false);
}

fn embed_audio_opts(
    slide: &mut SlideXml,
    audio_name: &str,
    across_slides: usize,
    loop_media: bool,
) {
    let id = embed_audio_with_bookmarks(slide, audio_name, &[]);
    slide.audio = Some((id, across_slides, loop_media));
}

/// Put the video on the slide, as large as fits, set to play by itself when the slide appears.
fn embed_video(
    slide: &mut SlideXml,
    video_name: &str,
    poster_name: &str,
    (width, height): (u32, u32),
    loop_media: bool,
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
    slide.video = Some((id, loop_media));
}

/// An imported karaoke video as it is: its title slide, then a slide with the video, which starts by itself and moves on to
/// the next song when it ends. Returns the slides.
fn video_song_slides(
    song: &Song,
    video: &Path,
    theme: &Theme,
    wait_for_click: bool,
    media: &mut Vec<Media>,
) -> Result<Vec<SlideXml>, String> {
    let info = crate::h264::probe(video).map_err(|e| format!("{}: {}", song_title(song), e))?;
    let data = crate::mp4::normalize_for_powerpoint(video)?;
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
    let mut intro = title_slide(song, theme, &sizes, None)?;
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
        false,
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

/// The audio as PowerPoint can play it: MP3/M4A as is, or converted to 192 kbps MP3 (including uncompressed WAVs,
/// which otherwise add ~40-80 MB per song to exported decks and stall PowerPoint media loading). Falls back to the
/// original WAV bytes if MP3 encoding fails, or None if another format can't be converted.
fn powerpoint_audio(audio_path: &Path) -> Option<(String, Vec<u8>)> {
    let ext = audio_path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    if matches!(ext.as_str(), ".mp3" | ".m4a") {
        return std::fs::read(audio_path).ok().map(|d| (ext, d));
    }
    match audio::convert_to_mp3(audio_path, 192) {
        Ok(data) => Some((".mp3".into(), data)),
        Err(e) => {
            crate::log::warn(&format!(
                "Audio for the deck could not be converted to MP3: {}",
                e
            ));
            if ext == ".wav" {
                std::fs::read(audio_path).ok().map(|d| (ext, d))
            } else {
                None
            }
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
    let (ext, content_type, data) = if background::kind_of(song) == background::Kind::Ai {
        let Some((ext, mime, bytes)) = background::ai_media(&song.id) else {
            return Ok(None);
        };
        (ext, mime, bytes)
    } else {
        let Some(image) = background::render(song, theme) else {
            return Ok(None);
        };
        ("png", "image/png", background::to_png(&image.rgb)?)
    };
    let name = format!("background{}.{}", known.len() + 1, ext);
    media.push(Media {
        name: name.clone(),
        content_type: Some(content_type),
        data,
    });
    known.push((key, name.clone()));
    Ok(Some(name))
}

fn next_media_name(prefix: &str, ext: &str, media: &[Media]) -> String {
    (1..)
        .map(|n| format!("{}{}{}", prefix, n, ext))
        .find(|c| !media.iter().any(|m| &m.name == c))
        .unwrap_or_default()
}

/// Embed the shared light-blue vertical gradient card background once per deck.
fn ensure_card_background(
    card_bg: &mut Option<String>,
    media: &mut Vec<Media>,
) -> Result<String, String> {
    if let Some(name) = card_bg.as_ref() {
        return Ok(name.clone());
    }
    let rgb = slides::card_gradient_rgb();
    let png = background::to_png(&rgb)?;
    let name = next_media_name("card_bg", ".png", media);
    media.push(Media {
        name: name.clone(),
        content_type: Some("image/png"),
        data: png,
    });
    *card_bg = Some(name.clone());
    Ok(name)
}

/// Add an image file from disk to the PPTX media list (reusing it if already added), returning `(media_name, (w, h))`.
fn embed_disk_image(
    path: &Path,
    cache: &mut HashMap<PathBuf, (String, (usize, usize))>,
    media: &mut Vec<Media>,
) -> Option<(String, (usize, usize))> {
    if let Some(hit) = cache.get(path) {
        return Some(hit.clone());
    }
    let bytes = std::fs::read(path).ok()?;
    let dims = background::image_dimensions(&bytes).ok()?;
    let (ext, ct) = if bytes.starts_with(&[0xFF, 0xD8]) {
        (".jpg", "image/jpeg")
    } else {
        (".png", "image/png")
    };
    let name = next_media_name("card_img", ext, media);
    media.push(Media {
        name: name.clone(),
        content_type: Some(ct),
        data: bytes,
    });
    let entry = (name, dims);
    cache.insert(path.to_path_buf(), entry.clone());
    Some(entry)
}

fn rect_px_to_emu(r: RectPx) -> (i64, i64, i64, i64) {
    let sx = SLIDE_WIDTH as f64 / background::WIDTH as f64;
    let sy = SLIDE_HEIGHT as f64 / background::HEIGHT as f64;
    (
        (r.x * sx).round() as i64,
        (r.y * sy).round() as i64,
        (r.w * sx).round() as i64,
        (r.h * sy).round() as i64,
    )
}

fn rect_px_to_inches(r: RectPx) -> (f64, f64, f64, f64) {
    let w_in = SLIDE_WIDTH as f64 / 914400.0;
    let h_in = SLIDE_HEIGHT as f64 / 914400.0;
    (
        r.x / background::WIDTH as f64 * w_in,
        r.y / background::HEIGHT as f64 * h_in,
        r.w / background::WIDTH as f64 * w_in,
        r.h / background::HEIGHT as f64 * h_in,
    )
}

/// Build one paragraph with an optional bold colored prefix (e.g. "חידה: ") and body text.
fn card_paragraph(
    prefix: Option<(&str, &str)>,
    text: &str,
    size_pt: f64,
    body_color: &str,
    body_bold: bool,
    align: &str,
    is_rtl: bool,
) -> Result<String, String> {
    let sz = font_sz(size_pt)?;
    let rtl_attr = if is_rtl { r#" rtl="1""# } else { "" };
    let body_b = if body_bold { r#" b="1""# } else { "" };
    let mut runs = String::new();
    if let Some((label, color)) = prefix {
        runs.push_str(&format!(
            r#"<a:r><a:rPr lang="he-IL" sz="{sz}" b="1"><a:solidFill><a:srgbClr val="{c}"/></a:solidFill><a:latin typeface="Arial"/><a:cs typeface="Arial"/></a:rPr><a:t>{t}</a:t></a:r>"#,
            c = hex(color),
            t = xml_text(&format!("{} ", label)),
        ));
    }
    if !text.is_empty() {
        runs.push_str(&format!(
            r#"<a:r><a:rPr lang="he-IL" sz="{sz}"{body_b}><a:solidFill><a:srgbClr val="{c}"/></a:solidFill><a:latin typeface="Arial"/><a:cs typeface="Arial"/></a:rPr><a:t>{t}</a:t></a:r>"#,
            c = hex(body_color),
            t = xml_text(text),
        ));
    }
    Ok(format!(
        r#"<a:p><a:pPr algn="{align}"{rtl_attr}><a:lnSpc><a:spcPct val="125000"/></a:lnSpc></a:pPr>{runs}</a:p>"#
    ))
}

/// Build one hida slide (question or answer) in the clean light-blue gradient card style.
fn hida_card_slide(
    label: &str,
    label_color: &str,
    body: &str,
    img: Option<&(String, (usize, usize))>,
    card_bg_name: &str,
) -> Result<SlideXml, String> {
    let mut s = SlideXml::new();
    s.set_background(card_bg_name);
    let is_rtl = detect_language(body) == "he" || detect_language(label) == "he";
    let img_dims = img.map(|(_, d)| *d);
    let (text_rect, img_rect) = slides::card_layout(true, img_dims, is_rtl, false);

    if let (Some((img_name, _)), Some(ir)) = (img, img_rect) {
        let (x, y, cx, cy) = rect_px_to_emu(ir);
        // Subtle white photo border behind the image
        let pad = 38100; // ~3pt
        s.rect(x - pad, y - pad, cx + 2 * pad, cy + 2 * pad, "#FFFFFF");
        s.pic(img_name, x, y, cx, cy);
    }

    if let Some(tr) = text_rect {
        let box_in = rect_px_to_inches(tr);
        let raw_lines: Vec<String> = body.split('\n').map(|l| l.trim().to_string()).collect();
        let non_empty: Vec<String> = if raw_lines.iter().all(|l| l.is_empty()) {
            vec![label.to_string()]
        } else {
            let mut out = raw_lines;
            if let Some(first) = out.first_mut() {
                *first = format!("{} {}", label, first);
            }
            out
        };
        let mut size_pt = fit_pt(&[non_empty], box_in.2, box_in.3, 1.25, 40.0).clamp(20.0, 40.0);
        // Estimate wrapped line count for long single-paragraph Hebrew questions so they never clip vertically
        let chars_per_line = ((box_in.2 * 72.0) / (size_pt * 0.56)).max(10.0);
        let wrapped_lines: f64 = body
            .split('\n')
            .map(|l| {
                ((l.chars().count() as f64 + 8.0) / chars_per_line)
                    .ceil()
                    .max(1.0)
            })
            .sum();
        let avail_h = (box_in.3 - 0.1) * 72.0;
        let needed_h = wrapped_lines * size_pt * 1.35;
        if needed_h > avail_h && needed_h > 0.0 {
            size_pt = (size_pt * (avail_h / needed_h).sqrt()).clamp(18.0, size_pt);
        }

        let side_by_side = img_rect.is_some() && tr.w < 1400.0;
        let align = if side_by_side {
            if is_rtl {
                "r"
            } else {
                "l"
            }
        } else {
            "ctr"
        };
        let mut paras = Vec::new();
        for (idx, line) in body.split('\n').enumerate() {
            let line = line.trim();
            if idx == 0 {
                paras.push(card_paragraph(
                    Some((label, label_color)),
                    line,
                    size_pt,
                    "#1E293B",
                    false,
                    align,
                    is_rtl,
                )?);
            } else if !line.is_empty() {
                paras.push(card_paragraph(
                    None, line, size_pt, "#1E293B", false, align, is_rtl,
                )?);
            }
        }
        if paras.is_empty() {
            paras.push(card_paragraph(
                Some((label, label_color)),
                "",
                size_pt,
                "#1E293B",
                false,
                align,
                is_rtl,
            )?);
        }
        s.textbox(box_in, &paras);
    }
    Ok(s)
}

fn hida_slides(
    song: &Song,
    hida: &Hida,
    card_bg: &mut Option<String>,
    img_cache: &mut HashMap<PathBuf, (String, (usize, usize))>,
    media: &mut Vec<Media>,
) -> Result<Vec<SlideXml>, String> {
    let bg_name = ensure_card_background(card_bg, media)?;
    let q_img = hida
        .question_image
        .as_deref()
        .and_then(|f| storage::hida_image_path(&song.id, f))
        .and_then(|p| embed_disk_image(&p, img_cache, media));
    let a_img = hida
        .effective_answer_image()
        .and_then(|f| storage::hida_image_path(&song.id, f))
        .and_then(|p| embed_disk_image(&p, img_cache, media));
    let (q_label, q_body) = slides::hida_label_and_body(hida.question_text(), false);
    let (a_label, a_body) = slides::hida_label_and_body(hida.answer_text(), true);
    Ok(vec![
        hida_card_slide(q_label, "#1E3A8A", &q_body, q_img.as_ref(), &bg_name)?,
        hida_card_slide(a_label, "#065F46", &a_body, a_img.as_ref(), &bg_name)?,
    ])
}

/// Build one reusable custom slide (full-bleed image, captioned image, text card, optional audio, or video).
fn custom_slide_xml(
    slide: &CustomSlide,
    card_bg: &mut Option<String>,
    img_cache: &mut HashMap<PathBuf, (String, (usize, usize))>,
    media: &mut Vec<Media>,
    icon_used: &mut bool,
) -> Result<SlideXml, String> {
    let loop_media = slide.loops_media();
    if slide.kind == "video" {
        let Some(video_path) = slide.video_file() else {
            // Fallback blank card if video file missing
            let bg_name = ensure_card_background(card_bg, media)?;
            let mut s = SlideXml::new();
            s.set_background(&bg_name);
            return Ok(s);
        };
        let info =
            crate::h264::probe(&video_path).map_err(|e| format!("{}: {}", slide.title, e))?;
        let data = crate::mp4::normalize_for_powerpoint(&video_path)?;
        let poster = match slide.thumbnail_file().and_then(|p| std::fs::read(p).ok()) {
            Some(bytes) => bytes,
            None => crate::h264::poster_png(
                &video_path,
                crate::slides::video_thumbnail_timestamp(info.duration),
            )?,
        };
        let video_name = next_media_name("video", ".mp4", media);
        media.push(Media {
            name: video_name.clone(),
            content_type: Some("video/mp4"),
            data,
        });
        let poster_name = next_media_name("poster", ".png", media);
        media.push(Media {
            name: poster_name.clone(),
            content_type: Some("image/png"),
            data: poster,
        });
        let mut s = SlideXml::new();
        s.rect(0, 0, SLIDE_WIDTH, SLIDE_HEIGHT, "#000000");
        embed_video(
            &mut s,
            &video_name,
            &poster_name,
            (info.width, info.height),
            loop_media,
        );
        if !loop_media {
            s.transition = Some(auto_advance(info.duration + 0.5));
        }
        return Ok(s);
    }

    let text = slide.text.trim();
    let has_text = !text.is_empty();
    let img = slide
        .image_file()
        .and_then(|p| embed_disk_image(&p, img_cache, media));
    let mut s = SlideXml::new();

    if !has_text {
        // Full-screen image slide (like Slides 1, 2, 113, 114)
        s.rect(0, 0, SLIDE_WIDTH, SLIDE_HEIGHT, "#000000");
        if let Some((img_name, dims)) = img {
            let (_, img_rect) = slides::card_layout(false, Some(dims), true, false);
            if let Some(ir) = img_rect {
                let (x, y, cx, cy) = rect_px_to_emu(ir);
                s.pic(&img_name, x, y, cx, cy);
            }
        }
    } else {
        // Light-blue gradient card with bold heading/caption text + optional image (like Slides 119/129/132)
        let bg_name = ensure_card_background(card_bg, media)?;
        s.set_background(&bg_name);
        let is_rtl = detect_language(text) == "he";
        let short_caption = text.chars().count() <= 80 && !text.contains('\n');
        let (text_rect, img_rect) =
            slides::card_layout(true, img.as_ref().map(|(_, d)| *d), is_rtl, short_caption);
        if let (Some((img_name, _)), Some(ir)) = (img, img_rect) {
            let (x, y, cx, cy) = rect_px_to_emu(ir);
            let pad = 38100;
            s.rect(x - pad, y - pad, cx + 2 * pad, cy + 2 * pad, "#FFFFFF");
            s.pic(&img_name, x, y, cx, cy);
        }
        if let Some(tr) = text_rect {
            let box_in = rect_px_to_inches(tr);
            let lines: Vec<String> = text
                .split('\n')
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect();
            let max_pt = if short_caption { 54.0 } else { 42.0 };
            let size_pt = fit_pt(
                std::slice::from_ref(&lines),
                box_in.2,
                box_in.3,
                1.25,
                max_pt,
            )
            .clamp(22.0, max_pt);
            let mut paras = Vec::new();
            for line in lines {
                paras.push(card_paragraph(
                    None, &line, size_pt, "#1E3A5F", true, "ctr", is_rtl,
                )?);
            }
            s.textbox(box_in, &paras);
        }
    }

    // Optional background audio on image/text custom slide (e.g. Slide 1 before the show starts)
    if let Some(audio_path) = slide.audio_file() {
        if let Some((ext, data)) = powerpoint_audio(&audio_path) {
            let audio_name = next_media_name("audio", &ext, media);
            let dur = audio::probe_duration(&audio_path);
            embed_audio_opts(&mut s, &audio_name, 1, loop_media);
            if !loop_media && dur > 0.0 {
                s.transition = Some(auto_advance(dur + 0.5));
            }
            media.push(Media {
                name: audio_name,
                content_type: content_type_for(&ext),
                data,
            });
            *icon_used = true;
        }
    }

    Ok(s)
}

/// Generate a 16:9 widescreen deck for a setlist or song; returns its path.
/// With `wait_for_click`, each song with audio stays on its title slide until the presenter clicks; the audio and the
/// timed slides then start from that click.
/// With `word_animation`, the verses of a timed song with audio color their words in as they are sung (only verses with
/// word timing, like the video).
pub fn generate_presentation(
    songs: &[Song],
    filename_prefix: &str,
    theme: Option<&Dict>,
    wait_for_click: bool,
    word_animation: bool,
) -> Result<PathBuf, String> {
    let items: Vec<ResolvedItem> = songs
        .iter()
        .cloned()
        .map(|song| ResolvedItem::Song { song, hida: None })
        .collect();
    generate_presentation_items(
        &items,
        filename_prefix,
        theme,
        wait_for_click,
        word_animation,
    )
}

/// Generate a 16:9 widescreen deck for a full resolved performance (interleaved songs, hidot, and custom slides).
pub fn generate_presentation_items(
    items: &[ResolvedItem],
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
    let mut img_seq = 0usize;
    let mut backgrounds: Vec<(String, String)> = Vec::new(); // (picture key, media part name), one entry per distinct picture
    let mut card_bg: Option<String> = None;
    let mut img_cache: HashMap<PathBuf, (String, (usize, usize))> = HashMap::new();

    for item in items {
        let song = match item {
            ResolvedItem::CustomSlide(custom) => {
                slides.push(custom_slide_xml(
                    custom,
                    &mut card_bg,
                    &mut img_cache,
                    &mut media,
                    &mut icon_used,
                )?);
                continue;
            }
            ResolvedItem::Song { song, hida } => {
                if let Some(h) = hida {
                    slides.extend(hida_slides(
                        song,
                        h,
                        &mut card_bg,
                        &mut img_cache,
                        &mut media,
                    )?);
                }
                song
            }
        };
        let theme = base_theme.for_song(song);
        if let Some(video) = song.effective_video_file() {
            slides.extend(video_song_slides(
                song,
                &video,
                &theme,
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
            .effective_audio_file()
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
                    let mut intro = title_slide(song, &theme, &sizes, bg)?;
                    if !wait_for_click {
                        intro.transition = Some(auto_advance(LEAD_IN_SECONDS));
                    }
                    slides.push(intro);
                }
                let scroll_slide = if song.uses_scrolling_lyrics() && bold_font().is_some() {
                    scroll::build_scroll_plan(&song.verses)
                        .map(|sp| {
                            bookmark_scroll_song_slide(
                                song,
                                &theme,
                                &sizes,
                                bg,
                                plan,
                                &sp,
                                &name,
                                &mut media,
                                &mut img_seq,
                            )
                        })
                        .transpose()?
                } else {
                    None
                };
                match scroll_slide {
                    Some(slide) => slides.push(slide),
                    None => slides.push(bookmark_song_slide(
                        song,
                        &theme,
                        &sizes,
                        bg,
                        plan,
                        &name,
                        &mut media,
                        &mut img_seq,
                    )?),
                }
                media.push(Media {
                    name,
                    content_type: content_type_for(&ext),
                    data,
                });
                icon_used = true;
                continue;
            }

            let first = slides.len();
            slides.push(title_slide(song, &theme, &sizes, bg)?);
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
                    slides.insert(first + 1, title_slide(song, &theme, &sizes, bg)?);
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

        slides.push(title_slide(song, &theme, &sizes, bg)?);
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
    // Videos, sound and PNGs are compressed already: storing them saves time on big decks and costs nothing in size
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let mut put = |name: &str, data: &[u8]| -> Result<(), String> {
        let compressed = !(name.ends_with(".mp4")
            || name.ends_with(".mp3")
            || name.ends_with(".m4a")
            || name.ends_with(".png")
            || name.ends_with(".jpg")
            || name.ends_with(".jpeg"));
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
    fn rasterize_animated_verse_aligns_words_inside_base_and_respects_rtl() {
        if bold_font().is_none() {
            return;
        }
        // English LTR: word 0 ("Listen,") sits to the LEFT of word 1 ("baby")
        let en_tl = verse_timed_lines(&Verse::from_value(sample_verse())).unwrap();
        let rv = rasterize_animated_verse(
            &en_tl,
            60.0,
            "#FFFFFF",
            "#FFD84D",
            Some("#1E3A8A"),
            8.0,
            Some(15.5),
        )
        .unwrap()
        .unwrap();
        assert_eq!(rv.lines.len(), 2);
        assert_eq!(rv.lines[0].words.len(), 2);
        let w0 = &rv.lines[0].words[0];
        let w1 = &rv.lines[0].words[1];
        assert!(!w0.rtl && !w1.rtl);
        assert!(w0.image.left + (w0.image.w as i64) <= w1.image.left + 2);
        // Every word sits inside the base verse bounding box
        assert!(w0.image.left >= rv.base.left && w0.image.top >= rv.base.top);
        assert!(w1.image.left + w1.image.w as i64 <= rv.base.left + rv.base.w as i64);

        // Hebrew RTL: word 0 ("עוד") sits to the RIGHT of word 1 ("לא")
        let he_tl = verse_timed_lines(&Verse::from_value(hebrew_verse())).unwrap();
        let hrv = rasterize_animated_verse(&he_tl, 60.0, "#FFFFFF", "#FFD84D", None, 15.0, None)
            .unwrap()
            .unwrap();
        assert_eq!(hrv.lines.len(), 1);
        assert_eq!(hrv.lines[0].words.len(), 5);
        let hw0 = &hrv.lines[0].words[0];
        let hw1 = &hrv.lines[0].words[1];
        assert!(hw0.rtl && hw1.rtl);
        assert!(hw0.image.left >= hw1.image.left + hw1.image.w as i64 - 2);

        // Mixed Hebrew + digits keeps embedded digits LTR while preserving RTL word order
        let mixed = serde_json::json!({
            "text": "שיר 2025 חדש",
            "start_time": 1.0, "end_time": 4.0,
            "lines": [{"text": "שיר 2025 חדש", "start_time": 1.0, "end_time": 4.0, "words": [
                {"text": "שיר", "start_time": 1.0, "end_time": 1.8},
                {"text": "2025", "start_time": 2.0, "end_time": 2.8},
                {"text": "חדש", "start_time": 3.0, "end_time": 3.8}
            ]}]
        });
        let mtl = verse_timed_lines(&Verse::from_value(mixed)).unwrap();
        let mrv = rasterize_animated_verse(&mtl, 60.0, "#FFFFFF", "#FFD84D", None, 0.0, None)
            .unwrap()
            .unwrap();
        let mw = &mrv.lines[0].words;
        assert!(mw[0].rtl && !mw[1].rtl && mw[2].rtl);
        assert!(mw[0].image.left > mw[1].image.left && mw[1].image.left > mw[2].image.left);

        // Words starting at or after max_time are omitted
        let clipped =
            rasterize_animated_verse(&en_tl, 60.0, "#FFFFFF", "#FFD84D", None, 8.0, Some(10.0))
                .unwrap()
                .unwrap();
        assert!(clipped.lines.is_empty());
    }

    #[test]
    fn bookmark_song_slide_uses_line_bookmarks_and_per_word_wipes() {
        let song = Song::from_value(serde_json::json!({
            "title": "Test Song",
            "artist": "Singer",
            "verses": [sample_verse(), hebrew_verse()]
        }));
        let theme = resolve_theme(None);
        let sizes = song_font_sizes(&song);
        let plan = slide_durations(&song, 22.0).unwrap();
        assert!(plan.audio_on_title);

        let mut media = Vec::new();
        let mut img_seq = 0;
        let slide = bookmark_song_slide(
            &song,
            &theme,
            &sizes,
            None,
            &plan,
            "audio1.mp3",
            &mut media,
            &mut img_seq,
        )
        .unwrap();
        let xml = slide.xml();

        // Bookmarks declared inside p14:media and referenced via p14:bmkTgt in AlternateContent
        assert!(xml.contains("<p14:bmkLst>"));
        assert!(xml.contains(r#"<mc:AlternateContent xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">"#));
        assert!(xml.contains(r#"evt="onMediaBookmark""#));
        assert!(xml.contains("<p14:bmkTgt "));
        assert!(xml.contains("<mc:Fallback>"));

        if bold_font().is_some() {
            // 2 base verse PNGs + 9 per-word highlight PNGs (2 + 2 + 5)
            assert_eq!(media.len(), 2 + 9);
            // Per-word wipes: 4 English wipe(left) + 5 Hebrew wipe(right)
            assert_eq!(xml.matches(r#"filter="wipe(left)""#).count(), 4);
            assert_eq!(xml.matches(r#"filter="wipe(right)""#).count(), 5);
            // Word 2 of line 1 ("baby" at 11.5s vs line start 10.0s) carries delay="1500" under line 1's bookmark
            assert!(xml.contains(r#"<p:cond delay="1500"/>"#));
            // Only 1 bookmark per distinct verse/line start (V0=7s, L0_0=10s, L0_1=13s, V1=14.15s, L1_0=16s => 5 bookmarks, NOT 9+!)
            assert_eq!(xml.matches("<p14:bmk ").count(), 5);
        }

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

        // Verse 0 starting at t = 0 (audio_on_title = false): early (<50ms) line runs in mainSeq with per-word delays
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
        let mut emedia = Vec::new();
        let mut eseq = 0;
        let eslide = bookmark_song_slide(
            &early_song,
            &theme,
            &song_font_sizes(&early_song),
            None,
            &eplan,
            "audio1.mp3",
            &mut emedia,
            &mut eseq,
        )
        .unwrap();
        let exml = eslide.xml();
        if bold_font().is_some() {
            assert_eq!(exml.matches(r#"filter="wipe(left)""#).count(), 2);
            assert!(exml.contains(r#"<p:cond delay="1000"/>"#));
        }
        assert!(!exml.contains("<p14:bmkLst>")); // single line starting at t = 0 runs directly in mainSeq
    }

    #[test]
    fn classic_slide_timing_is_audio_only() {
        let audio = slide_timing(Some((5, 4, false))).unwrap();
        assert!(audio.contains(r#"cmd="playFrom(0.0)""#) && audio.contains(r#"numSld="4""#));
        assert!(
            audio.contains(r#"<p:cTn id="7" fill="hold" display="0">"#)
                && !audio.contains("entr")
                && !audio.contains("bldLst")
        );
        let looped = slide_timing(Some((5, 1, true))).unwrap();
        assert!(looped.contains(r#"repeatCount="indefinite""#));
        let v = video_timing(5, false);
        assert!(v.contains(r#"cmd="playFrom(0.0)""#));
        assert!(v.contains(r#"<p:cTn id="6" dur="1" fill="hold"/>"#));
        assert!(v.contains(r#"<p:video><p:cMediaNode vol="100000">"#));
        assert!(!v.contains("showWhenStopped"));
        assert!(!v.contains("onStopAudio"));
        assert!(v.contains(r#"nodeType="interactiveSeq""#) && v.contains(r#"cmd="togglePause""#));
        let v_ids: Vec<u32> = v
            .split(r#"<p:cTn id=""#)
            .skip(1)
            .map(|r| r.split('"').next().unwrap().parse().unwrap())
            .collect();
        let mut v_sorted = v_ids.clone();
        v_sorted.sort();
        v_sorted.dedup();
        assert_eq!(v_sorted.len(), v_ids.len());
        let v_loop = video_timing(5, true);
        assert!(v_loop.contains(r#"repeatCount="indefinite""#));
        assert!(slide_timing(None).is_none());
    }

    #[test]
    fn powerpoint_audio_converts_wav_to_mp3_and_keeps_mp3() {
        // 1-second 44.1 kHz 16-bit mono WAV
        let samples = 44_100usize;
        let data_bytes = (samples * 2) as u32;
        let mut wav = Vec::with_capacity(44 + data_bytes as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&44_100u32.to_le_bytes());
        wav.extend_from_slice(&88_200u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());
        wav.resize(44 + data_bytes as usize, 0);

        let wav_path = std::env::temp_dir().join("singalong_pptx_wav_test.wav");
        std::fs::write(&wav_path, &wav).unwrap();
        let (ext, mp3_bytes) = powerpoint_audio(&wav_path).unwrap();
        let _ = std::fs::remove_file(&wav_path);
        assert_eq!(ext, ".mp3");
        assert!(mp3_bytes.len() < wav.len() / 2);

        let mp3_path = std::env::temp_dir().join("singalong_pptx_mp3_test.mp3");
        std::fs::write(&mp3_path, &mp3_bytes).unwrap();
        let (ext2, same_bytes) = powerpoint_audio(&mp3_path).unwrap();
        let _ = std::fs::remove_file(&mp3_path);
        assert_eq!(ext2, ".mp3");
        assert_eq!(same_bytes, mp3_bytes);
    }

    #[test]
    fn hida_slides_produce_question_and_answer_without_auto_advance() {
        let song = Song::from_value(serde_json::json!({
            "id": "s1",
            "title": "שיר",
            "verses": [],
            "hidot": [{
                "id": "h1",
                "difficulty": "easy",
                "question": "חידה: מי כתב את השיר?",
                "answer": "תשובה: נעמי שמר"
            }]
        }));
        let mut card_bg = None;
        let mut img_cache = HashMap::new();
        let mut media = Vec::new();
        let pair = hida_slides(
            &song,
            &song.hidot[0],
            &mut card_bg,
            &mut img_cache,
            &mut media,
        )
        .unwrap();
        assert_eq!(pair.len(), 2);
        assert!(pair[0].transition.is_none());
        assert!(pair[1].transition.is_none());
        let q_xml = pair[0].xml();
        let a_xml = pair[1].xml();
        assert!(q_xml.contains("חידה:") && q_xml.contains("מי כתב את השיר?"));
        assert!(!q_xml.contains("חידה: חידה:"));
        assert!(a_xml.contains("תשובה:") && a_xml.contains("נעמי שמר"));
        assert!(card_bg.is_some());
    }

    #[test]
    fn title_slide_contains_only_song_title_and_artist() {
        let song = Song::from_value(serde_json::json!({
            "title": "My Song",
            "artist": "My Artist",
            "verses": []
        }));
        let theme = resolve_theme(None);
        let sizes = song_font_sizes(&song);
        let xml = title_slide(&song, &theme, &sizes, None).unwrap().xml();
        assert_eq!(xml.matches("<a:t>My Song</a:t>").count(), 1);
        assert_eq!(xml.matches("<a:t>My Artist</a:t>").count(), 1);
        assert_eq!(xml.matches("<a:t>").count(), 2);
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
        let mut media = vec![Media {
            name: "audio1.wav".into(),
            content_type: Some("audio/wav"),
            data: wav,
        }];
        let mut img_seq = 0;
        let song_slide = bookmark_song_slide(
            &song,
            &theme,
            &sizes,
            None,
            &plan,
            "audio1.wav",
            &mut media,
            &mut img_seq,
        )
        .unwrap();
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
        if bold_font().is_some() {
            assert!(archive.by_name("ppt/media/karaoke1.png").is_ok());
        }
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn scrolling_song_slide_emits_smooth_motion_paths_and_stationary_word_wipes() {
        let Some(_) = bold_font() else {
            return;
        };
        // Omit `lyrics_display` to verify legacy songs default to scrolling mode, and use contiguous
        // intra-verse word end times (`line[i].end == line[i+1].start`) matching real `word_timing.rs` output.
        let song = Song::from_value(serde_json::json!({
            "title": "שיר גלילה",
            "artist": "Test Artist",
            "verses": [
                {
                    "text": "One two\nThree four\nעוד לא תמו\nכל פלאייך",
                    "start_time": 2.5, "end_time": 11.0,
                    "lines": [
                        {"text": "One two", "start_time": 2.5, "end_time": 4.5, "words": [
                            {"text": "One", "start_time": 2.5, "end_time": 3.2},
                            {"text": "two", "start_time": 3.2, "end_time": 4.5}
                        ]},
                        {"text": "Three four", "start_time": 4.5, "end_time": 6.5, "words": [
                            {"text": "Three", "start_time": 4.5, "end_time": 5.2},
                            {"text": "four", "start_time": 5.2, "end_time": 6.5}
                        ]},
                        {"text": "עוד לא תמו", "start_time": 6.5, "end_time": 8.8, "words": [
                            {"text": "עוד", "start_time": 6.5, "end_time": 7.0},
                            {"text": "לא", "start_time": 7.0, "end_time": 7.5},
                            {"text": "תמו", "start_time": 7.5, "end_time": 8.8}
                        ]},
                        {"text": "כל פלאייך", "start_time": 8.8, "end_time": 10.4, "words": [
                            {"text": "כל", "start_time": 8.8, "end_time": 9.4},
                            {"text": "פלאייך", "start_time": 9.4, "end_time": 10.4}
                        ]}
                    ]
                }
            ]
        }));
        assert!(song.uses_scrolling_lyrics());
        let verse_only = Song::from_value(serde_json::json!({"lyrics_display": "verse"}));
        assert!(!verse_only.uses_scrolling_lyrics());

        let theme = resolve_theme(None);
        let sizes = song_font_sizes(&song);
        let plan = slide_durations(&song, 12.0).unwrap();
        let scroll_plan = scroll::build_scroll_plan(&song.verses).unwrap();
        let mut media = Vec::new();
        let mut img_seq = 0;
        let slide = bookmark_scroll_song_slide(
            &song,
            &theme,
            &sizes,
            None,
            &plan,
            &scroll_plan,
            "audio1.mp3",
            &mut media,
            &mut img_seq,
        )
        .unwrap();
        let xml = slide.xml();

        // Bookmarks + focus band + smooth ease-in-out vertical motion paths + fade-in/out + LTR & RTL wipes
        assert!(xml.contains("<p14:bmkLst>") && xml.contains("<p14:bmkTgt "));
        assert!(xml.contains(r#"name="Focus Band "#));
        assert!(xml.contains(
            r#"<p:animMotion origin="layout" path="M 0 0 L 0 -0.15278 E" pathEditMode="relative" ptsTypes="">"#
        ));
        assert!(xml.contains(
            r#"<p:animMotion origin="layout" path="M 0 -0.15278 L 0 -0.30556 E" pathEditMode="relative" ptsTypes="">"#
        ));
        assert!(xml.contains(r#"accel="50000" decel="50000""#));
        assert!(xml.contains(r#"transition="in" filter="fade""#));
        assert!(xml.contains(r#"transition="out" filter="fade""#));
        assert!(xml.contains(r#"filter="wipe(left)""#));
        assert!(xml.contains(r#"filter="wipe(right)""#));
        assert!(img_seq >= 15);
    }
}
